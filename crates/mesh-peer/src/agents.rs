use std::collections::HashSet;
use std::path::{Path, PathBuf};

use mesh_core::{
    DriverConfig, PeerConfig, SkillConfig, SkillVisibility, DEFAULT_MAX_ARTEFACT_BYTES,
    DEFAULT_TIMEOUT_SECS,
};

/// Scans configured or default local agent definition directories (`*.md`) and
/// projects them into on-demand `SkillConfig` entries.
pub fn discover_agent_skills(config: &PeerConfig) -> Vec<SkillConfig> {
    if !config.auto_discover_agents {
        return Vec::new();
    }

    let dirs = if !config.agent_dirs.is_empty() {
        config.agent_dirs.clone()
    } else {
        default_agent_dirs()
    };

    let mut seen_ids = HashSet::new();
    let mut out = Vec::new();

    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md"))
            .collect();
        files.sort();

        let is_claude_dir = dir.to_string_lossy().contains(".claude");

        for path in files {
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("agent");
            let (parsed_name, parsed_desc) = parse_agent_frontmatter(&raw);
            let agent_name = sanitize_skill_id(parsed_name.as_deref().unwrap_or(stem));
            if agent_name.is_empty() || !seen_ids.insert(agent_name.clone()) {
                continue;
            }

            let description = parsed_desc
                .filter(|d| !d.trim().is_empty())
                .unwrap_or_else(|| format!("Auto-discovered local agent '{agent_name}'"));

            let driver = if is_claude_dir {
                DriverConfig::ClaudeCode {
                    binary: None,
                    model: None,
                    agent: Some(agent_name.clone()),
                    allowed_tools: Vec::new(),
                    extra_args: Vec::new(),
                }
            } else {
                DriverConfig::Antigravity {
                    binary: None,
                    model: None,
                    mode: None,
                    effort: None,
                    agent: Some(agent_name.clone()),
                    extra_args: Vec::new(),
                }
            };

            out.push(SkillConfig {
                skill_id: agent_name,
                description,
                visibility: SkillVisibility::Internal,
                timeout_secs: DEFAULT_TIMEOUT_SECS,
                max_artefact_bytes: DEFAULT_MAX_ARTEFACT_BYTES,
                workdir: None,
                driver,
            });
        }
    }

    out
}

fn default_agent_dirs() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    vec![
        home.join(".gemini/config/agents"),
        home.join(".agents/agents"),
        home.join(".claude/agents"),
    ]
}

fn parse_agent_frontmatter(raw: &str) -> (Option<String>, Option<String>) {
    let mut lines = raw.lines();
    let Some(first) = lines.next() else {
        return (None, None);
    };
    if first.trim() != "---" {
        return (None, None);
    }

    let mut name = None;
    let mut desc = None;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if key == "name" && !val.is_empty() {
                name = Some(val);
            } else if key == "description" && !val.is_empty() {
                desc = Some(val);
            }
        }
    }
    (name, desc)
}

fn sanitize_skill_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '-' || lower == '_' {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Checks whether a directory exists and contains any `.md` agent definitions.
pub fn has_agent_definitions(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.flatten().any(|e| {
                e.path().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("md")
            })
        })
        .unwrap_or(false)
}
