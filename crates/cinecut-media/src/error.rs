use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum MediaError {
    /// A required executable was not found.
    Missing(String),
    Spawn {
        program: String,
        reason: String,
    },
    Timeout {
        secs: u64,
        stderr: String,
    },
    Cancelled,
    Failed {
        what: String,
        code: Option<i32>,
        stderr: String,
    },
    Parse(String),
    Io(String),
    TooLarge(String),
    Unsupported(String),
    /// A painter failed (or panicked) on a frame of a clip (the clip frame; for a bare pipe,
    /// which knows no clip, the frame of the pipe).
    Painter {
        clip: String,
        frame: i64,
        message: String,
    },
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MediaError::Missing(m) => write!(f, "{m}"),
            MediaError::Spawn { program, reason } => write!(f, "cannot start {program}: {reason}"),
            MediaError::Timeout { secs, stderr } => {
                write!(f, "timed out after {secs}s")?;
                if !stderr.is_empty() {
                    write!(f, ": {}", last_line(stderr))?;
                }
                Ok(())
            }
            MediaError::Cancelled => write!(f, "cancelled"),
            MediaError::Failed { what, code, stderr } => {
                write!(f, "{what} failed")?;
                if let Some(c) = code {
                    write!(f, " (exit {c})")?;
                }
                if !stderr.trim().is_empty() {
                    write!(f, ": {}", last_lines(stderr, 3))?;
                }
                Ok(())
            }
            MediaError::Parse(m) => write!(f, "cannot parse backend output: {m}"),
            MediaError::Io(m) => write!(f, "I/O error: {m}"),
            MediaError::TooLarge(m) => write!(f, "too large: {m}"),
            MediaError::Unsupported(m) => write!(f, "unsupported: {m}"),
            MediaError::Painter {
                clip,
                frame,
                message,
            } => {
                if clip.is_empty() {
                    write!(f, "painting frame {frame}: {message}")
                } else {
                    write!(f, "painting frame {frame} of clip '{clip}': {message}")
                }
            }
        }
    }
}

impl std::error::Error for MediaError {}

fn last_line(s: &str) -> &str {
    s.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
}

fn last_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join(" | ")
}
