use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, Utc};
use mesh_core::{child_trace_env_for_agent, format_hop_id, DriverConfig, LogStream, TraceEnvelope};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

/// Outcome of a single headless driver invocation.
#[derive(Debug, Clone)]
pub enum DriverOutcome {
    Completed {
        exit_code: i32,
        result_text: String,
    },
    InputRequired {
        question: String,
        session_id: String,
    },
    Failed {
        exit_code: Option<i32>,
        message: String,
    },
    Cancelled {
        reason: String,
    },
}

/// Parameters for spawning or resuming a driver process.
#[derive(Debug, Clone)]
pub struct DriverRunRequest {
    pub task_id: Uuid,
    pub hub_id: String,
    pub self_peer_id: String,
    pub self_agent_id: String,
    pub caller_peer_id: String,
    pub caller_agent_id: Option<String>,
    pub trace: TraceEnvelope,
    pub driver: DriverConfig,
    pub workdir: Option<PathBuf>,
    pub in_dir: PathBuf,
    pub out_dir: PathBuf,
    pub prompt_or_input: String,
    pub resume_session_id: Option<String>,
    pub deadline_at: DateTime<Utc>,
}

/// Events emitted while a driver process is running.
#[derive(Debug, Clone)]
pub struct DriverLogEvent {
    pub stream: LogStream,
    pub chunk: String,
}

/// Runs a configured headless driver in its own Unix process group (`setsid`),
/// streaming stdout/stderr logs, enforcing `deadline_at` and `cancel_rx` with
/// `SIGTERM` -> 2s grace -> `SIGKILL` to the entire process group.
pub async fn run_driver(
    req: DriverRunRequest,
    log_tx: mpsc::Sender<DriverLogEvent>,
    mut cancel_rx: oneshot::Receiver<String>,
) -> DriverOutcome {
    let mut cmd = build_command(&req);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(wd) = &req.workdir {
        cmd.current_dir(wd);
    } else {
        cmd.current_dir(&req.out_dir);
    }

    // Isolate the child in its own session / process group so cancellation or
    // deadline expiry kills all descendant processes cleanly.
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 && libc::setpgid(0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child: Child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return DriverOutcome::Failed {
                exit_code: None,
                message: format!("failed to spawn driver: {e}"),
            };
        }
    };

    let pid = child.id();

    // Feed prompt/input to stdin for drivers that read stdin (e.g., Command).
    if let Some(mut stdin) = child.stdin.take() {
        let input_bytes = format!("{}\n", req.prompt_or_input).into_bytes();
        tokio::spawn(async move {
            let _ = stdin.write_all(&input_bytes).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (parsed_tx, mut parsed_rx) = mpsc::channel::<ParsedLine>(64);

    let stdout_handle = tokio::spawn({
        let log_tx = log_tx.clone();
        let parsed_tx = parsed_tx.clone();
        let driver_kind = req.driver.driver_type().to_string();
        async move {
            let mut collected = String::new();
            if let Some(out) = stdout {
                let mut reader = BufReader::new(out).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let _ = log_tx
                        .send(DriverLogEvent {
                            stream: LogStream::Stdout,
                            chunk: format!("{line}\n"),
                        })
                        .await;
                    if let Some(parsed) = parse_stdout_line(&driver_kind, &line) {
                        let _ = parsed_tx.send(parsed).await;
                    }
                    if !collected.is_empty() {
                        collected.push('\n');
                    }
                    collected.push_str(&line);
                }
            }
            collected
        }
    });

    let stderr_handle = tokio::spawn({
        let log_tx = log_tx.clone();
        async move {
            let mut collected = String::new();
            if let Some(err) = stderr {
                let mut reader = BufReader::new(err).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let _ = log_tx
                        .send(DriverLogEvent {
                            stream: LogStream::Stderr,
                            chunk: format!("{line}\n"),
                        })
                        .await;
                    if !collected.is_empty() {
                        collected.push('\n');
                    }
                    collected.push_str(&line);
                }
            }
            collected
        }
    });

    drop(parsed_tx);

    let now = Utc::now();
    let remaining = (req.deadline_at - now)
        .to_std()
        .unwrap_or(Duration::from_millis(1));
    let deadline_sleep = tokio::time::sleep(remaining);
    tokio::pin!(deadline_sleep);

    let mut session_id: Option<String> = req.resume_session_id.clone();
    let mut input_question: Option<String> = None;
    let mut final_result: Option<String> = None;

    let exit_status = tokio::select! {
        status = child.wait() => {
            status
        }
        cancel_res = &mut cancel_rx => {
            let reason = cancel_res.unwrap_or_else(|_| "Task cancelled".to_string());
            kill_process_group(pid, &mut child).await;
            let _ = stdout_handle.await;
            let _ = stderr_handle.await;
            return DriverOutcome::Cancelled { reason };
        }
        _ = &mut deadline_sleep => {
            kill_process_group(pid, &mut child).await;
            let _ = stdout_handle.await;
            let _ = stderr_handle.await;
            return DriverOutcome::Failed {
                exit_code: None,
                message: "task deadline_at expired".to_string(),
            };
        }
    };

    while let Some(parsed) = parsed_rx.recv().await {
        match parsed {
            ParsedLine::SessionId(sid) => session_id = Some(sid),
            ParsedLine::InputRequired {
                question,
                session_id: sid,
            } => {
                input_question = Some(question);
                if let Some(s) = sid {
                    session_id = Some(s);
                }
            }
            ParsedLine::ResultText(text) => final_result = Some(text),
        }
    }

    let stdout_text = stdout_handle.await.unwrap_or_default();
    let stderr_text = stderr_handle.await.unwrap_or_default();

    let status = match exit_status {
        Ok(s) => s,
        Err(e) => {
            return DriverOutcome::Failed {
                exit_code: None,
                message: format!("error waiting on driver: {e}"),
            };
        }
    };

    let code = status.code().unwrap_or(-1);

    if let Some(question) = input_question {
        let sid = session_id.unwrap_or_else(|| req.task_id.to_string());
        return DriverOutcome::InputRequired {
            question,
            session_id: sid,
        };
    }

    if status.success() {
        let result_text = final_result.unwrap_or(stdout_text);
        DriverOutcome::Completed {
            exit_code: code,
            result_text,
        }
    } else {
        let msg = if stderr_text.trim().is_empty() {
            format!("driver exited with status {code}")
        } else {
            format!("driver exited with status {code}: {}", stderr_text.trim())
        };
        DriverOutcome::Failed {
            exit_code: Some(code),
            message: msg,
        }
    }
}

fn build_command(req: &DriverRunRequest) -> Command {
    let mut cmd = match &req.driver {
        DriverConfig::Command { program, args, env } => {
            let mut c = Command::new(program);
            c.args(args);
            for (k, v) in env {
                c.env(k, v);
            }
            if let Some(sid) = &req.resume_session_id {
                c.env("AGENT_MESH_SESSION_ID", sid);
                c.env("AGENT_MESH_RESUME", "1");
                c.env("AGENT_MESH_INPUT", &req.prompt_or_input);
            } else {
                c.env("AGENT_MESH_PROMPT", &req.prompt_or_input);
            }
            c
        }
        DriverConfig::ClaudeCode {
            binary,
            model,
            agent,
            allowed_tools,
            extra_args,
        } => {
            let bin = binary.as_deref().unwrap_or("claude");
            let mut c = Command::new(bin);
            c.arg("-p").arg(&req.prompt_or_input);
            if let Some(sid) = &req.resume_session_id {
                c.arg("--resume").arg(sid);
            }
            c.arg("--output-format").arg("stream-json").arg("--verbose");
            if let Some(m) = model {
                c.arg("--model").arg(m);
            }
            if let Some(a) = agent {
                c.arg("--agent").arg(a);
            }
            if !allowed_tools.is_empty() {
                c.arg("--allowedTools").arg(allowed_tools.join(","));
            }
            c.args(extra_args);
            c
        }
        DriverConfig::Codex {
            binary,
            model,
            extra_args,
        } => {
            let bin = binary.as_deref().unwrap_or("codex");
            let mut c = Command::new(bin);
            c.arg("exec");
            if let Some(sid) = &req.resume_session_id {
                c.arg("resume").arg(sid);
            }
            c.arg("--json");
            if let Some(m) = model {
                c.arg("--model").arg(m);
            }
            c.args(extra_args);
            c.arg(&req.prompt_or_input);
            c
        }
        DriverConfig::Antigravity {
            binary,
            model,
            mode,
            effort,
            agent,
            extra_args,
        } => {
            let bin = binary.as_deref().unwrap_or("agy");
            let mut c = Command::new(bin);
            c.arg("-p").arg(&req.prompt_or_input);
            if let Some(sid) = &req.resume_session_id {
                c.arg("--resume").arg(sid);
            }
            c.arg("--output-format").arg("stream-json");
            if let Some(m) = model {
                c.arg("--model").arg(m);
            }
            if let Some(mode) = mode {
                c.arg("--mode").arg(mode);
            }
            if let Some(eff) = effort {
                c.arg("--effort").arg(eff);
            }
            if let Some(a) = agent {
                c.arg("--agent").arg(a);
            }
            c.args(extra_args);
            c
        }
    };

    // Propagate trace env with both verified caller and self agent-qualified hop appended.
    let mut trace_for_child = req.trace.clone();
    let caller_hop = format_hop_id(
        &req.hub_id,
        &req.caller_peer_id,
        req.caller_agent_id.as_deref(),
    );
    if !trace_for_child.call_chain.iter().any(|h| h == &caller_hop) {
        trace_for_child.call_chain.push(caller_hop);
    }
    for (k, v) in child_trace_env_for_agent(
        &trace_for_child,
        &req.hub_id,
        &req.self_peer_id,
        Some(&req.self_agent_id),
    ) {
        cmd.env(k, v);
    }

    cmd.env("AGENT_MESH_TASK_ID", req.task_id.to_string());
    cmd.env("AGENT_MESH_IN_DIR", &req.in_dir);
    cmd.env("AGENT_MESH_OUT_DIR", &req.out_dir);
    cmd
}

async fn kill_process_group(pid: Option<u32>, child: &mut Child) {
    #[cfg(unix)]
    if let Some(raw_pid) = pid {
        let pgid = raw_pid as libc::pid_t;
        unsafe {
            libc::killpg(pgid, libc::SIGTERM);
        }
        match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
            Ok(_) => return,
            Err(_) => {
                unsafe {
                    libc::killpg(pgid, libc::SIGKILL);
                }
                let _ = child.wait().await;
                return;
            }
        }
    }

    let _ = child.kill().await;
    let _ = child.wait().await;
}

enum ParsedLine {
    SessionId(String),
    InputRequired {
        question: String,
        session_id: Option<String>,
    },
    ResultText(String),
}

fn parse_stdout_line(_driver_kind: &str, line: &str) -> Option<ParsedLine> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("AGENT_MESH_INPUT_REQUIRED:") {
        return Some(ParsedLine::InputRequired {
            question: rest.trim().to_string(),
            session_id: None,
        });
    }
    if let Some(rest) = trimmed.strip_prefix("AGENT_MESH_SESSION_ID:") {
        return Some(ParsedLine::SessionId(rest.trim().to_string()));
    }

    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if val.get("type").and_then(|v| v.as_str()) == Some("input_required") {
                if let Some(q) = val.get("question").and_then(|v| v.as_str()) {
                    let sid = val
                        .get("session_id")
                        .or_else(|| val.get("conversation_id"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    return Some(ParsedLine::InputRequired {
                        question: q.to_string(),
                        session_id: sid,
                    });
                }
            }
            if val.get("type").and_then(|v| v.as_str()) == Some("result") {
                if let Some(res) = val.get("result").and_then(|v| v.as_str()) {
                    return Some(ParsedLine::ResultText(res.to_string()));
                }
            }
            if val.get("event").and_then(|v| v.as_str()) == Some("result") {
                if let Some(res_obj) = val.get("result") {
                    if let Some(resp) = res_obj.get("response").and_then(|v| v.as_str()) {
                        return Some(ParsedLine::ResultText(resp.to_string()));
                    }
                }
            }
            if let Some(sid) = val
                .get("session_id")
                .or_else(|| val.get("thread_id"))
                .or_else(|| val.get("conversation_id"))
                .and_then(|v| v.as_str())
            {
                return Some(ParsedLine::SessionId(sid.to_string()));
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn antigravity_command_args_and_conversation_id() {
        let req = DriverRunRequest {
            task_id: Uuid::new_v4(),
            hub_id: "dev".to_string(),
            self_peer_id: "worker-a".to_string(),
            self_agent_id: "antigravity".to_string(),
            caller_peer_id: "laptop".to_string(),
            caller_agent_id: None,
            trace: TraceEnvelope {
                trace_id: Uuid::new_v4().to_string(),
                call_chain: vec![],
                max_depth: 3,
                deadline_at: Utc::now() + chrono::Duration::minutes(5),
                sponsor: None,
            },
            driver: DriverConfig::Antigravity {
                binary: None,
                model: Some("gemini-4-neon-high".to_string()),
                mode: Some("auto".to_string()),
                effort: Some("high".to_string()),
                agent: None,
                extra_args: vec!["--sandbox".to_string()],
            },
            workdir: None,
            in_dir: PathBuf::from("/tmp/in"),
            out_dir: PathBuf::from("/tmp/out"),
            prompt_or_input: "hello".to_string(),
            resume_session_id: None,
            deadline_at: Utc::now() + chrono::Duration::minutes(5),
        };

        let cmd = build_command(&req);
        let std_cmd = cmd.as_std();
        assert_eq!(std_cmd.get_program(), OsStr::new("agy"));
        let args: Vec<&str> = std_cmd.get_args().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(
            args,
            vec![
                "-p",
                "hello",
                "--output-format",
                "stream-json",
                "--model",
                "gemini-4-neon-high",
                "--mode",
                "auto",
                "--effort",
                "high",
                "--sandbox",
            ]
        );

        let mut resume_req = req;
        resume_req.resume_session_id = Some("conv-123".to_string());
        resume_req.prompt_or_input = "follow up".to_string();
        let resume_cmd = build_command(&resume_req);
        let resume_args: Vec<&str> = resume_cmd
            .as_std()
            .get_args()
            .map(|a| a.to_str().unwrap())
            .collect();
        assert_eq!(
            resume_args,
            vec![
                "-p",
                "follow up",
                "--resume",
                "conv-123",
                "--output-format",
                "stream-json",
                "--model",
                "gemini-4-neon-high",
                "--mode",
                "auto",
                "--effort",
                "high",
                "--sandbox",
            ]
        );

        match parse_stdout_line("antigravity", r#"{"conversation_id":"conv-999"}"#) {
            Some(ParsedLine::SessionId(sid)) => assert_eq!(sid, "conv-999"),
            _ => panic!("expected SessionId from conversation_id"),
        }

        match parse_stdout_line(
            "antigravity",
            r#"{"event":"result","result":{"conversation_id":"conv-999","status":"SUCCESS","response":"PONG\n"}}"#,
        ) {
            Some(ParsedLine::ResultText(resp)) => assert_eq!(resp, "PONG\n"),
            _ => panic!("expected ResultText from agy event=result"),
        }
    }
}
