use std::io::{BufRead, Write};

use anyhow::{bail, Result};

/// Zero-dependency interactive prompt helper generic over `R: BufRead, W: Write`.
pub struct Prompter<R, W> {
    reader: R,
    writer: W,
    non_interactive: bool,
}

impl<R: BufRead, W: Write> Prompter<R, W> {
    pub fn new(reader: R, writer: W, non_interactive: bool) -> Self {
        Self {
            reader,
            writer,
            non_interactive,
        }
    }

    pub fn is_non_interactive(&self) -> bool {
        self.non_interactive
    }

    pub fn println(&mut self, msg: &str) -> Result<()> {
        writeln!(self.writer, "{msg}")?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn print_blank(&mut self) -> Result<()> {
        writeln!(self.writer)?;
        self.writer.flush()?;
        Ok(())
    }

    /// Prompts for a string, returning `default` on empty input (or immediately in `--yes` mode).
    pub fn ask_string(&mut self, label: &str, default: Option<&str>) -> Result<String> {
        if self.non_interactive {
            let Some(def) = default else {
                bail!("missing required value for '{label}' in non-interactive mode");
            };
            writeln!(self.writer, "{label} [{def}]: {def}")?;
            self.writer.flush()?;
            return Ok(def.to_string());
        }

        loop {
            match default {
                Some(def) if !def.is_empty() => write!(self.writer, "{label} [{def}]: ")?,
                _ => write!(self.writer, "{label}: ")?,
            }
            self.writer.flush()?;

            let mut line = String::new();
            let bytes = self.reader.read_line(&mut line)?;
            if bytes == 0 {
                if let Some(def) = default {
                    writeln!(self.writer, "{def}")?;
                    return Ok(def.to_string());
                }
                bail!("unexpected end of input while reading '{label}'");
            }

            let trimmed = line.trim();
            if trimmed.is_empty() {
                if let Some(def) = default {
                    return Ok(def.to_string());
                }
                writeln!(self.writer, "  ! Value cannot be empty.")?;
                continue;
            }
            return Ok(trimmed.to_string());
        }
    }

    /// Prompts for a string and validates it with `validator`, re-prompting on failure.
    pub fn ask_validated<F>(
        &mut self,
        label: &str,
        default: Option<&str>,
        validator: F,
    ) -> Result<String>
    where
        F: Fn(&str) -> std::result::Result<(), String>,
    {
        if self.non_interactive {
            let val = self.ask_string(label, default)?;
            if let Err(msg) = validator(&val) {
                bail!("invalid default value for '{label}': {msg}");
            }
            return Ok(val);
        }

        loop {
            let val = self.ask_string(label, default)?;
            match validator(&val) {
                Ok(()) => return Ok(val),
                Err(msg) => {
                    writeln!(self.writer, "  ! {msg}")?;
                }
            }
        }
    }

    /// Prompts for a yes/no confirmation (`[Y/n]` or `[y/N]`).
    pub fn ask_yes_no(&mut self, label: &str, default: bool) -> Result<bool> {
        let suffix = if default { "[Y/n]" } else { "[y/N]" };
        if self.non_interactive {
            let ans = if default { "y" } else { "n" };
            writeln!(self.writer, "{label} {suffix}: {ans}")?;
            self.writer.flush()?;
            return Ok(default);
        }

        loop {
            write!(self.writer, "{label} {suffix}: ")?;
            self.writer.flush()?;

            let mut line = String::new();
            let bytes = self.reader.read_line(&mut line)?;
            if bytes == 0 {
                writeln!(self.writer)?;
                return Ok(default);
            }

            match line.trim().to_ascii_lowercase().as_str() {
                "" => return Ok(default),
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => {
                    writeln!(self.writer, "  ! Please answer 'y' or 'n'.")?;
                }
            }
        }
    }

    /// Prompts for a numbered choice from `options`, returning the 0-based index.
    pub fn ask_choice(
        &mut self,
        label: &str,
        options: &[&str],
        default_idx: usize,
    ) -> Result<usize> {
        if options.is_empty() {
            bail!("ask_choice called with empty options");
        }
        let clamped_default = default_idx.min(options.len() - 1);
        let default_num = clamped_default + 1;

        writeln!(self.writer, "{label}")?;
        for (idx, opt) in options.iter().enumerate() {
            let marker = if idx == clamped_default {
                " (default)"
            } else {
                ""
            };
            writeln!(self.writer, "  [{}] {}{}", idx + 1, opt, marker)?;
        }

        if self.non_interactive {
            writeln!(self.writer, "Choice [{default_num}]: {default_num}")?;
            self.writer.flush()?;
            return Ok(clamped_default);
        }

        loop {
            write!(self.writer, "Choice [{default_num}]: ")?;
            self.writer.flush()?;

            let mut line = String::new();
            let bytes = self.reader.read_line(&mut line)?;
            if bytes == 0 {
                writeln!(self.writer)?;
                return Ok(clamped_default);
            }

            let trimmed = line.trim();
            if trimmed.is_empty() {
                return Ok(clamped_default);
            }
            if let Ok(num) = trimmed.parse::<usize>() {
                if (1..=options.len()).contains(&num) {
                    return Ok(num - 1);
                }
            }
            writeln!(
                self.writer,
                "  ! Enter a number between 1 and {}.",
                options.len()
            )?;
        }
    }
}
