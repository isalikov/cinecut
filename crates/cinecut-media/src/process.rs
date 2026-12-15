//! Safe subprocess execution: argument vectors only (never a shell), stdin closed, bounded
//! output, a deadline, cooperative cancellation, and a stderr tail for diagnostics.

use crate::error::MediaError;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Shared cancellation flag. Cloning shares the flag.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> CancelToken {
        CancelToken::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub timeout: Duration,
    /// Maximum bytes accepted on stdout by `run` (streaming callers bound themselves).
    pub max_stdout: usize,
}

impl Limits {
    pub fn secs(s: u64) -> Limits {
        Limits {
            timeout: Duration::from_secs(s),
            max_stdout: 256 * 1024 * 1024,
        }
    }
}

pub struct Finished {
    pub status: ExitStatus,
    /// Last lines of stderr (bounded).
    pub stderr_tail: String,
    /// Stderr lines selected (and mapped) by the caller's filter.
    pub kept: Vec<String>,
}

const TAIL_LINES: usize = 30;
const MAX_KEPT_LINES: usize = 5_000_000;

/// Run a program, streaming stdout to `on_chunk` in pieces of exactly `chunk` bytes (the last
/// piece may be shorter). `on_chunk` returns `false` to stop early, which terminates the
/// process. Stderr lines for which `keep` returns `Some` are collected (mapped).
pub fn run_stream(
    program: &Path,
    args: &[OsString],
    limits: Limits,
    cancel: &CancelToken,
    chunk: usize,
    keep: fn(&str) -> Option<String>,
    on_chunk: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<Finished, MediaError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| MediaError::Spawn {
        program: program.display().to_string(),
        reason: e.to_string(),
    })?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| MediaError::Io("no stdout pipe".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| MediaError::Io("no stderr pipe".into()))?;
    let child = Arc::new(Mutex::new(child));

    let err_thread = thread::spawn(move || {
        let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        let mut kept = Vec::new();
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if kept.len() < MAX_KEPT_LINES {
                if let Some(k) = keep(&line) {
                    kept.push(k);
                }
            }
            if tail.len() == TAIL_LINES {
                tail.pop_front();
            }
            tail.push_back(line);
        }
        (tail.into_iter().collect::<Vec<_>>().join("\n"), kept)
    });

    // Watchdog: 0 = running, 1 = done, 2 = timed out, 3 = cancelled.
    let state = Arc::new(AtomicU8::new(0));
    let wd_state = Arc::clone(&state);
    let wd_child = Arc::clone(&child);
    let wd_cancel = cancel.clone();
    let deadline = Instant::now() + limits.timeout;
    let watchdog = thread::spawn(move || {
        loop {
            if wd_state.load(Ordering::SeqCst) == 1 {
                return;
            }
            let reason = if wd_cancel.is_cancelled() {
                3
            } else if Instant::now() >= deadline {
                2
            } else {
                0
            };
            if reason != 0 {
                wd_state.store(reason, Ordering::SeqCst);
                if let Ok(mut c) = wd_child.lock() {
                    let _ = c.kill();
                }
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    });

    let mut buf = vec![0u8; chunk.max(1)];
    let mut filled = 0usize;
    let mut stopped_early = false;
    loop {
        match stdout.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                if filled == buf.len() {
                    filled = 0;
                    if !on_chunk(&buf) {
                        stopped_early = true;
                        break;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return finish_err(&child, &state, watchdog, MediaError::Io(e.to_string())),
        }
    }
    if !stopped_early && filled > 0 {
        let _ = on_chunk(&buf[..filled]);
    }
    if stopped_early {
        if let Ok(mut c) = child.lock() {
            let _ = c.kill();
        }
    }
    drop(stdout);
    let status = {
        let mut c = child
            .lock()
            .map_err(|_| MediaError::Io("process lock poisoned".into()))?;
        c.wait().map_err(|e| MediaError::Io(e.to_string()))?
    };
    let reason = state.swap(1, Ordering::SeqCst);
    let _ = watchdog.join();
    let (stderr_tail, kept) = err_thread.join().unwrap_or_default();
    match reason {
        2 => Err(MediaError::Timeout {
            secs: limits.timeout.as_secs(),
            stderr: stderr_tail,
        }),
        3 => Err(MediaError::Cancelled),
        _ => Ok(Finished {
            status: if stopped_early { exit_ok() } else { status },
            stderr_tail,
            kept,
        }),
    }
}

fn finish_err(
    child: &Arc<Mutex<Child>>,
    state: &Arc<AtomicU8>,
    watchdog: thread::JoinHandle<()>,
    e: MediaError,
) -> Result<Finished, MediaError> {
    if let Ok(mut c) = child.lock() {
        let _ = c.kill();
        let _ = c.wait();
    }
    state.store(1, Ordering::SeqCst);
    let _ = watchdog.join();
    Err(e)
}

#[cfg(unix)]
fn exit_ok() -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    ExitStatus::from_raw(0)
}

#[cfg(windows)]
fn exit_ok() -> ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    ExitStatus::from_raw(0)
}

/// Run to completion and collect stdout (bounded by `limits.max_stdout`).
pub fn run(
    program: &Path,
    args: &[OsString],
    limits: Limits,
    cancel: &CancelToken,
) -> Result<(Vec<u8>, Finished), MediaError> {
    let mut out = Vec::new();
    let mut too_large = false;
    let max = limits.max_stdout;
    let fin = run_stream(
        program,
        args,
        limits,
        cancel,
        64 * 1024,
        |_| None,
        &mut |b| {
            if out.len() + b.len() > max {
                too_large = true;
                return false;
            }
            out.extend_from_slice(b);
            true
        },
    )?;
    if too_large {
        return Err(MediaError::TooLarge(format!("output exceeded {max} bytes")));
    }
    Ok((out, fin))
}

/// Fail with the stderr tail when the process exited unsuccessfully.
pub fn check(fin: &Finished, what: &str) -> Result<(), MediaError> {
    if fin.status.success() {
        Ok(())
    } else {
        Err(MediaError::Failed {
            what: what.to_string(),
            code: fin.status.code(),
            stderr: fin.stderr_tail.clone(),
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> (std::path::PathBuf, Vec<OsString>) {
        ("/bin/sh".into(), vec!["-c".into(), script.into()])
    }

    #[test]
    fn collects_output_and_status() {
        let (p, a) = sh("printf hello; echo oops >&2; exit 3");
        let (out, fin) = run(&p, &a, Limits::secs(5), &CancelToken::new()).unwrap();
        assert_eq!(out, b"hello");
        assert_eq!(fin.status.code(), Some(3));
        assert!(fin.stderr_tail.contains("oops"));
        assert!(check(&fin, "x").is_err());
    }

    #[test]
    fn times_out_and_cancels() {
        let (p, a) = sh("sleep 5");
        let t0 = Instant::now();
        let r = run(
            &p,
            &a,
            Limits {
                timeout: Duration::from_millis(200),
                max_stdout: 10,
            },
            &CancelToken::new(),
        );
        assert!(
            matches!(r, Err(MediaError::Timeout { .. })),
            "{:?}",
            r.err()
        );
        assert!(t0.elapsed() < Duration::from_secs(3));
        let tok = CancelToken::new();
        tok.cancel();
        let r = run(&p, &a, Limits::secs(10), &tok);
        assert!(matches!(r, Err(MediaError::Cancelled)));
    }

    #[test]
    fn chunks_and_early_stop() {
        let (p, a) = sh("printf abcdefghij");
        let mut seen = Vec::new();
        run_stream(
            &p,
            &a,
            Limits::secs(5),
            &CancelToken::new(),
            4,
            |_| None,
            &mut |c| {
                seen.push(c.to_vec());
                true
            },
        )
        .unwrap();
        assert_eq!(
            seen,
            vec![b"abcd".to_vec(), b"efgh".to_vec(), b"ij".to_vec()]
        );
        let (p, a) = sh("yes");
        let mut n = 0;
        let fin = run_stream(
            &p,
            &a,
            Limits::secs(5),
            &CancelToken::new(),
            1024,
            |_| None,
            &mut |_| {
                n += 1;
                n < 3
            },
        )
        .unwrap();
        assert!(fin.status.success());
        assert_eq!(n, 3);
        let (p, a) = sh("yes");
        assert!(matches!(
            run(
                &p,
                &a,
                Limits {
                    timeout: Duration::from_secs(5),
                    max_stdout: 4096
                },
                &CancelToken::new()
            ),
            Err(MediaError::TooLarge(_))
        ));
    }

    #[test]
    fn keeps_selected_stderr_lines() {
        let (p, a) = sh("echo 'pts_time:1.5' >&2; echo noise >&2; echo 'pts_time:2' >&2");
        let fin = run_stream(
            &p,
            &a,
            Limits::secs(5),
            &CancelToken::new(),
            16,
            |l| l.strip_prefix("pts_time:").map(String::from),
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(fin.kept, vec!["1.5", "2"]);
    }
}
