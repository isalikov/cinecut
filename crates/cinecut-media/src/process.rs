//! Safe subprocess execution: argument vectors only (never a shell), nothing on stdin, bounded
//! output, a deadline, cooperative cancellation, and a stderr tail for diagnostics.
//!
//! On Unix every child starts its own process group, and timeouts, cancellation and early
//! stops kill the whole group, so wrappers that fork (shell scripts, version-manager shims
//! around `ffmpeg`) cannot leave orphans behind. Output pipes are read on helper threads and
//! the caller waits with a deadline, so a pipe held open by a stray grandchild can never make
//! a timeout or cancellation hang.

use crate::error::MediaError;
use crate::lock::ModelLock;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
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
/// Chunks buffered between the stdout reader thread and the caller (bounds memory).
const CHANNEL_DEPTH: usize = 4;
/// How long to wait for the stderr reader after the process ended normally / was killed.
const STDERR_GRACE: Duration = Duration::from_secs(10);
const STDERR_GRACE_KILLED: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(20);

enum Chunk {
    Data(Vec<u8>),
    Eof,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// Stdout reached EOF; the process finishes on its own.
    Natural,
    /// The caller asked to stop reading.
    Early,
    Timeout,
    Cancelled,
}

/// Kill the child and, on Unix, every process in its process group.
fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        // The child leads its own group (see `process_group(0)`), so its pid is the group id.
        // The POSIX shell builtin avoids depending on a `kill` binary and on unsafe FFI.
        let pgid = child.id().to_string();
        let _ = Command::new("/bin/sh")
            .args(["-c", "kill -s KILL -- \"-$1\" 2>/dev/null", "sh", &pgid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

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
    stream(program, args, None, limits, cancel, chunk, keep, on_chunk)
}

#[allow(clippy::too_many_arguments, reason = "`run_stream` plus the lock")]
fn stream(
    program: &Path,
    args: &[OsString],
    held: Option<&ModelLock>,
    limits: Limits,
    cancel: &CancelToken,
    chunk: usize,
    keep: fn(&str) -> Option<String>,
    on_chunk: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<Finished, MediaError> {
    let stdin = held.map_or_else(|| Ok(Stdio::null()), ModelLock::stdin)?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| MediaError::Spawn {
        program: program.display().to_string(),
        reason: e.to_string(),
    })?;
    if let Some(lock) = held {
        lock.model_started(child.id());
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (Some(mut stdout), Some(stderr)) = (stdout, stderr) else {
        kill_tree(&mut child);
        let _ = child.wait();
        return Err(MediaError::Io("missing stdout/stderr pipe".into()));
    };

    let (err_tx, err_rx) = mpsc::channel::<(String, Vec<String>)>();
    thread::spawn(move || {
        let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        let mut kept = Vec::new();
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if kept.len() < MAX_KEPT_LINES
                && let Some(k) = keep(&line)
            {
                kept.push(k);
            }
            if tail.len() == TAIL_LINES {
                tail.pop_front();
            }
            tail.push_back(line);
        }
        let _ = err_tx.send((tail.into_iter().collect::<Vec<_>>().join("\n"), kept));
    });

    let chunk = chunk.max(1);
    let (tx, rx) = mpsc::sync_channel::<Chunk>(CHANNEL_DEPTH);
    thread::spawn(move || {
        loop {
            let mut buf = vec![0u8; chunk];
            let mut filled = 0usize;
            while filled < chunk {
                match stdout.read(&mut buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let _ = tx.send(Chunk::Failed(e.to_string()));
                        return;
                    }
                }
            }
            if filled == 0 {
                let _ = tx.send(Chunk::Eof);
                return;
            }
            let last = filled < chunk;
            buf.truncate(filled);
            if tx.send(Chunk::Data(buf)).is_err() {
                return; // the caller stopped listening
            }
            if last {
                let _ = tx.send(Chunk::Eof);
                return;
            }
        }
    });

    let deadline = Instant::now() + limits.timeout;
    let mut stop = Stop::Natural;
    let mut io_error = None;
    loop {
        if cancel.is_cancelled() {
            stop = Stop::Cancelled;
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            stop = Stop::Timeout;
            break;
        }
        match rx.recv_timeout((deadline - now).min(POLL)) {
            Ok(Chunk::Data(b)) => {
                if !on_chunk(&b) {
                    stop = Stop::Early;
                    break;
                }
            }
            Ok(Chunk::Eof) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Chunk::Failed(e)) => {
                io_error = Some(e);
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    drop(rx);
    if stop != Stop::Natural || io_error.is_some() {
        kill_tree(&mut child);
    }

    // Wait for the process itself, still honouring the deadline and cancellation.
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => {
                kill_tree(&mut child);
                let _ = child.wait();
                return Err(MediaError::Io(e.to_string()));
            }
        }
        if stop == Stop::Natural {
            if cancel.is_cancelled() {
                stop = Stop::Cancelled;
                kill_tree(&mut child);
            } else if Instant::now() >= deadline {
                stop = Stop::Timeout;
                kill_tree(&mut child);
            }
        }
        thread::sleep(Duration::from_millis(5));
    };

    let grace = if stop == Stop::Natural && io_error.is_none() {
        STDERR_GRACE
    } else {
        STDERR_GRACE_KILLED
    };
    let (stderr_tail, kept) = err_rx.recv_timeout(grace).unwrap_or_default();
    if let Some(e) = io_error {
        return Err(MediaError::Io(e));
    }
    match stop {
        Stop::Timeout => Err(MediaError::Timeout {
            secs: limits.timeout.as_secs(),
            stderr: stderr_tail,
        }),
        Stop::Cancelled => Err(MediaError::Cancelled),
        Stop::Early => Ok(Finished {
            status: exit_ok(),
            stderr_tail,
            kept,
        }),
        Stop::Natural => Ok(Finished {
            status,
            stderr_tail,
            kept,
        }),
    }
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
    collect(program, args, None, limits, cancel)
}

/// `run`, giving the process a handle of the lock file as its stdin (it reads end-of-file at
/// once): the lock lasts until the process has ended, even if Cinecut is killed first.
pub(crate) fn run_holding(
    program: &Path,
    args: &[OsString],
    limits: Limits,
    cancel: &CancelToken,
    held: &ModelLock,
) -> Result<(Vec<u8>, Finished), MediaError> {
    collect(program, args, Some(held), limits, cancel)
}

fn collect(
    program: &Path,
    args: &[OsString],
    held: Option<&ModelLock>,
    limits: Limits,
    cancel: &CancelToken,
) -> Result<(Vec<u8>, Finished), MediaError> {
    let mut out = Vec::new();
    let mut too_large = false;
    let max = limits.max_stdout;
    let fin = stream(
        program,
        args,
        held,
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

    /// True while a process whose command line contains `marker` is alive.
    fn running(marker: &str) -> Option<bool> {
        let out = Command::new("pgrep").args(["-f", marker]).output().ok()?;
        Some(out.status.success())
    }

    fn assert_gone(marker: &str) {
        for _ in 0..50 {
            match running(marker) {
                None | Some(false) => return,
                Some(true) => thread::sleep(Duration::from_millis(20)),
            }
        }
        panic!("a process matching '{marker}' survived the kill");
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
        assert!(t0.elapsed() < Duration::from_secs(2));
        let tok = CancelToken::new();
        tok.cancel();
        let r = run(&p, &a, Limits::secs(10), &tok);
        assert!(matches!(r, Err(MediaError::Cancelled)));
    }

    /// A forking wrapper (`; :` stops shells from exec-ing the last command, as dash always
    /// does) keeps a grandchild that holds the pipes. Timeout and cancel must still return
    /// promptly and leave no orphan behind.
    #[test]
    fn kills_forking_wrappers_without_hanging() {
        let (p, a) = sh("sleep 29.31; :");
        let t0 = Instant::now();
        let r = run(
            &p,
            &a,
            Limits {
                timeout: Duration::from_millis(300),
                max_stdout: 1024,
            },
            &CancelToken::new(),
        );
        assert!(
            matches!(r, Err(MediaError::Timeout { .. })),
            "{:?}",
            r.err()
        );
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "took {:?}",
            t0.elapsed()
        );
        assert_gone("sleep 29.31");

        let (p, a) = sh("sleep 29.32; :");
        let tok = CancelToken::new();
        let canceller = {
            let tok = tok.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                tok.cancel();
            })
        };
        let t0 = Instant::now();
        let r = run(&p, &a, Limits::secs(30), &tok);
        canceller.join().unwrap();
        assert!(matches!(r, Err(MediaError::Cancelled)), "{:?}", r.err());
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "took {:?}",
            t0.elapsed()
        );
        assert_gone("sleep 29.32");
    }

    #[test]
    fn early_stop_kills_a_forking_writer() {
        // The grandchild `yes` writes forever; stopping after 2 chunks must not hang.
        let (p, a) = sh("yes cinecut-early-stop-marker; :");
        let t0 = Instant::now();
        let mut n = 0;
        let fin = run_stream(
            &p,
            &a,
            Limits::secs(10),
            &CancelToken::new(),
            4096,
            |_| None,
            &mut |_| {
                n += 1;
                n < 2
            },
        )
        .unwrap();
        assert!(fin.status.success());
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "took {:?}",
            t0.elapsed()
        );
        assert_gone("yes cinecut-early-stop-marker");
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

    #[test]
    fn missing_program_is_a_spawn_error() {
        let r = run(
            Path::new("/nonexistent/cinecut-no-such-binary"),
            &[],
            Limits::secs(1),
            &CancelToken::new(),
        );
        assert!(matches!(r, Err(MediaError::Spawn { .. })));
    }
}
