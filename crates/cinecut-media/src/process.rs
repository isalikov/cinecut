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

/// What the C library says, in FFmpeg's stderr, when the place a file is written to cannot take
/// it: FFmpeg prints these after its muxer ("Error writing trailer: No space left on device").
const CANNOT_STORE: [&str; 4] = [
    "No space left on device",
    "Disk quota exceeded",
    "File too large",
    "Read-only file system",
];

/// Names `file` in the failure of an FFmpeg that was writing it, when its stderr says that the
/// place cannot take the file (a full disk, a quota, a read-only volume): FFmpeg names only its
/// muxer, so the message would say that a disk is full without saying which. Other errors stay
/// as they are.
pub fn writing<T>(r: Result<T, MediaError>, file: &Path) -> Result<T, MediaError> {
    r.map_err(|e| match e {
        MediaError::Failed { what, code, stderr }
            if CANNOT_STORE.iter().any(|m| stderr.contains(m)) =>
        {
            MediaError::Failed {
                what: format!("{what} into {}", file.display()),
                code,
                stderr,
            }
        }
        e => e,
    })
}

/// Paints frame `n` of a pipe (0, 1, ... in the order the encoder gets them) into `out`, from the
/// decoded frame when there is a decoder. The old content of `out` is undefined. Called from
/// several threads at once, in any order.
pub type PaintFn<'a> = dyn Fn(u64, Option<&[u8]>, &mut [u8]) -> Result<(), String> + Sync + 'a;

/// The frames a pipe moves.
#[derive(Debug, Clone, Copy)]
pub struct Frames {
    /// How many: the decoder must give exactly this many, the encoder gets exactly this many.
    pub count: u64,
    /// Bytes of a decoded frame (unused without a decoder).
    pub bytes_in: usize,
    /// Bytes of a painted frame.
    pub bytes_out: usize,
    /// Threads that paint; no more than the cores are used. Memory: `threads + 2` buffers of
    /// each kind.
    pub threads: usize,
}

/// The last lines each process of a pipe wrote on stderr.
#[derive(Debug, Clone, Default)]
pub struct Piped {
    pub decoder_tail: String,
    pub encoder_tail: String,
}

/// Runs FFmpeg as an encoder whose stdin gets `frames.count` frames that `paint` makes from
/// nothing. The guarantees of [`run_stream`] hold: argument vectors, own process group, one
/// deadline, cancellation, no orphan and no hang after an error.
pub fn run_fed(
    program: &Path,
    encode: &[OsString],
    frames: Frames,
    limits: Limits,
    cancel: &CancelToken,
    paint: &PaintFn,
) -> Result<Piped, MediaError> {
    pipe(program, None, encode, frames, limits, cancel, paint)
}

/// Runs two FFmpeg processes: a decoder whose stdout gives raw frames, and an encoder whose stdin
/// gets each of them painted, in order. Painting runs on several threads. A painter's error (or
/// panic) stops both processes and is the error, with its frame; a process that failed on its
/// own is reported as [`check`] does, before the broken pipe it leaves behind: the process on the
/// side of the pipe that broke first (the encoder when a write failed, the decoder when its
/// output ended early or could not be read), since the other one may have failed only because
/// of the break (a full disk ends the encoder, and the decoder then dies of its broken pipe).
pub fn run_piped(
    program: &Path,
    decode: &[OsString],
    encode: &[OsString],
    frames: Frames,
    limits: Limits,
    cancel: &CancelToken,
    paint: &PaintFn,
) -> Result<Piped, MediaError> {
    if frames.bytes_in == 0 || frames.bytes_out == 0 {
        return Err(empty_frames());
    }
    let mut decoder = Decoder::start(program, decode)?;
    pipe(
        program,
        Some((&mut decoder, true)),
        encode,
        frames,
        limits,
        cancel,
        paint,
    )
}

/// [`run_piped`] with a decoder that outlives the pipe: its next `frames.count` frames are
/// painted and encoded. With `last` the decoder must end after them, as in `run_piped`; otherwise
/// it gives more for a later pipe and is left running, blocked on its full output. The deadline
/// counts this pipe's work only. An error ends the decoder too.
#[allow(
    clippy::too_many_arguments,
    reason = "run_piped with its decoder and whether it ends"
)]
pub fn run_continued(
    program: &Path,
    decoder: &mut Decoder,
    last: bool,
    encode: &[OsString],
    frames: Frames,
    limits: Limits,
    cancel: &CancelToken,
    paint: &PaintFn,
) -> Result<Piped, MediaError> {
    pipe(
        program,
        Some((decoder, last)),
        encode,
        frames,
        limits,
        cancel,
        paint,
    )
}

/// A decoder of raw frames that outlives a pipe: footage that cannot be seeked to a frame is read
/// through one decoder, part after part of a render ([`run_continued`]). Between pipes it waits,
/// blocked on its full output, and no deadline runs. Dropping it ends it: its process group is
/// killed and the process reaped, so it never outlives its owner, whatever ends the render.
pub struct Decoder {
    proc: Proc,
    out: std::process::ChildStdout,
}

impl Decoder {
    /// Starts `program` with `args`, which write raw frames to stdout.
    pub fn start(program: &Path, args: &[OsString]) -> Result<Decoder, MediaError> {
        let mut proc = spawn_proc(program, args, DECODER, Stdio::null(), Stdio::piped())?;
        match proc.child.stdout.take() {
            Some(out) => Ok(Decoder { proc, out }),
            None => {
                kill_tree(&mut proc.child);
                let _ = proc.child.wait();
                Err(MediaError::Io("missing stdout pipe".into()))
            }
        }
    }

    /// Kills it unless it was seen ended, and reaps it within the grace killed processes get (one
    /// stuck in the kernel is left to the system, as in [`pipe`]).
    fn end(&mut self) {
        if self.proc.done {
            return;
        }
        kill_tree(&mut self.proc.child);
        let until = Instant::now() + KILL_GRACE;
        while let Ok(None) = self.proc.child.try_wait() {
            if Instant::now() >= until {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.proc.done = true;
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.end();
    }
}

/// Reads and drops the next `count` frames of `bytes` each from `decoder`, which goes on to a
/// later pipe: a part whose painted picture is cached needs none of them, but the decoder has to
/// pass them. The deadline counts this work only; a cancel, the deadline or a decoder that ends
/// early ends it, and its status explains an early end as in [`run_piped`].
pub fn skip_frames(
    decoder: &mut Decoder,
    count: u64,
    bytes: usize,
    limits: Limits,
    cancel: &CancelToken,
) -> Result<(), MediaError> {
    let deadline = Instant::now() + limits.timeout;
    let total = count.saturating_mul(bytes as u64);
    let mut cause = None;
    let Decoder { proc, out } = &mut *decoder;
    thread::scope(|s| {
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        s.spawn(move || {
            let mut buf = vec![0u8; bytes.clamp(1, 1 << 20)];
            let mut left = total;
            let r = loop {
                if left == 0 {
                    break Ok(());
                }
                let want = usize::try_from(left).map_or(buf.len(), |l| l.min(buf.len()));
                match out.read(&mut buf[..want]) {
                    Ok(0) => {
                        let read = (total - left) / (bytes.max(1) as u64);
                        break Err(format!("{read} frames instead of {count}"));
                    }
                    Ok(k) => left -= k as u64,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => break Err(format!("reading frames to drop: {e}")),
                }
            };
            let _ = tx.send(r);
        });
        loop {
            match rx.recv_timeout(POLL) {
                Ok(Ok(())) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Err(e)) => {
                    cause = Some(Cause::Pipe(DECODER, e));
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if cancel.is_cancelled() {
                cause = Some(Cause::Cancelled);
                break;
            } else if Instant::now() >= deadline {
                cause = Some(Cause::Timeout);
                break;
            }
        }
        if let Some(Cause::Pipe(side, _)) = cause
            && let Some(stop) = settle(&mut [&mut *proc], side, PIPE_GRACE, cancel, deadline)
        {
            cause = Some(stop);
        }
        // Killing the decoder also ends a read that waits for it.
        if cause.is_some() {
            kill(&mut [&mut *proc]);
        }
    });
    let Some(cause) = cause else {
        return Ok(());
    };
    let own = decoder.proc.own;
    decoder.end();
    let tail = decoder
        .proc
        .tail
        .recv_timeout(STDERR_GRACE_KILLED)
        .unwrap_or_default();
    Err(match cause {
        Cause::Cancelled => MediaError::Cancelled,
        Cause::Timeout => MediaError::Timeout {
            secs: limits.timeout.as_secs(),
            stderr: tail,
        },
        // A decoder that failed by itself explains why its frames ended.
        Cause::Pipe(_, e) | Cause::Painter(_, e) => match own.filter(|s| !s.success()) {
            Some(status) => MediaError::Failed {
                what: DECODER.to_string(),
                code: status.code(),
                stderr: with_signal(&tail, status),
            },
            None => MediaError::Io(e),
        },
    })
}

fn empty_frames() -> MediaError {
    MediaError::Unsupported("a pipe of empty frames".into())
}

const DECODER: &str = "decoding frames for painting";
const ENCODER: &str = "encoding painted frames";
/// How long a process whose end broke a pipe may take to be seen ended. Its exit status explains
/// the broken pipe (an FFmpeg error, a signal) where the pipe alone says only that it broke, so
/// the wait is generous: on a loaded or slow machine a process that has closed its output can
/// take far longer than 250 ms to be seen ended (measured: three test runs at once). It costs
/// nothing in the usual case, since the wait ends as soon as the process on the side that broke
/// has failed or all have ended, and a cancel or the run's deadline still end it at once.
const PIPE_GRACE: Duration = Duration::from_secs(2);
/// How long killed processes may take to be gone.
const KILL_GRACE: Duration = Duration::from_secs(10);

/// Why a pipe stopped before its end.
enum Cause {
    Painter(u64, String),
    /// A pipe broke or a frame count was wrong: the symptom; the status of the process on that
    /// side (`DECODER` or `ENCODER`) may explain it.
    Pipe(&'static str, String),
    Timeout,
    Cancelled,
}

/// What a thread of the pipe reports to the watching thread.
enum End {
    /// The reader is done: every frame read, and end-of-file after them.
    Read,
    /// The writer is done, after this many frames.
    Written(u64),
    Painter(u64, String),
    /// A pipe broke, on the side of `DECODER` (reading) or `ENCODER` (writing).
    Pipe(&'static str, String),
}

struct Proc {
    child: Child,
    what: &'static str,
    tail: mpsc::Receiver<String>,
    /// Its status when it ended before Cinecut killed anything.
    own: Option<ExitStatus>,
    done: bool,
}

fn spawn_proc(
    program: &Path,
    args: &[OsString],
    what: &'static str,
    stdin: Stdio,
    stdout: Stdio,
) -> Result<Proc, MediaError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(stdin)
        .stdout(stdout)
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
    let Some(stderr) = child.stderr.take() else {
        kill_tree(&mut child);
        let _ = child.wait();
        return Err(MediaError::Io("missing stderr pipe".into()));
    };
    let (tx, tail) = mpsc::channel();
    thread::spawn(move || {
        let mut lines = std::collections::VecDeque::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if lines.len() == TAIL_LINES {
                lines.pop_front();
            }
            lines.push_back(line);
        }
        let _ = tx.send(lines.into_iter().collect::<Vec<_>>().join("\n"));
    });
    Ok(Proc {
        child,
        what,
        tail,
        own: None,
        done: false,
    })
}

/// The panic's message, when it has one.
fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    let text = p
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned());
    match text {
        Some(t) => format!("the painter panicked: {t}"),
        None => "the painter panicked".into(),
    }
}

/// Reads exactly `buf.len()` bytes; `Ok(false)` at end-of-file before the first byte.
fn read_frame(r: &mut impl Read, buf: &mut [u8], n: u64) -> Result<bool, String> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(format!("the decoder ended inside frame {n}")),
            Ok(k) => filled += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("reading frame {n}: {e}")),
        }
    }
    Ok(true)
}

// Why the pipe cannot hang:
// - A fixed number of buffers of each kind goes round, and every channel can hold all of them,
//   so a `send` waits only where a buffer or a frame is missing.
// - The reader hands out frames in order and a painter takes its output buffer before a frame,
//   so the frame the writer waits for is queued or being painted: the reorder buffer can never
//   hold every output buffer while that frame waits for one.
// - A painter's error or panic goes to the writer in its frame's place: the writer ends, which
//   drops the free output buffers, which ends the painters waiting for one, which ends the
//   reader. (Reporting it elsewhere left the writer waiting for the missing frame and the
//   painters for buffers the writer held, past the deadline: measured for P12.1.)
// - The caller's thread only watches. On an error, the deadline or a cancel it kills both
//   process groups, which turns every blocked read into end-of-file and every blocked write
//   into a broken pipe; stderr is drained by threads of its own.
// - A decoder that goes on to a later pipe (`last` false) is not awaited after a success: it
//   stays blocked on its full output, and its owner ends it.
fn pipe(
    program: &Path,
    decoder: Option<(&mut Decoder, bool)>,
    encode: &[OsString],
    frames: Frames,
    limits: Limits,
    cancel: &CancelToken,
    paint: &PaintFn,
) -> Result<Piped, MediaError> {
    let (decoder, last) = match decoder {
        Some((d, last)) => (Some(d), last),
        None => (None, true),
    };
    // A failure before the frames flow ends the decoder, as any failure of the pipe does.
    let fail = |decoder: Option<&mut Decoder>, e: MediaError| {
        if let Some(d) = decoder {
            d.end();
        }
        Err(e)
    };
    if frames.bytes_out == 0 || (decoder.is_some() && frames.bytes_in == 0) {
        return fail(decoder, empty_frames());
    }
    let start = Instant::now();
    let deadline = start + limits.timeout;
    let mut enc = match spawn_proc(program, encode, ENCODER, Stdio::piped(), Stdio::null()) {
        Ok(p) => p,
        Err(e) => return fail(decoder, e),
    };
    let Some(mut enc_in) = enc.child.stdin.take() else {
        kill_tree(&mut enc.child);
        let _ = enc.child.wait();
        return fail(decoder, MediaError::Io("missing stdin/stdout pipe".into()));
    };
    // The decoder's process and its output, borrowed apart: the reader thread reads the one, the
    // watching thread may kill the other.
    let (dec_proc, decoded) = match decoder {
        Some(Decoder { proc, out }) => (Some(proc), Some(out)),
        None => (None, None),
    };
    let mut procs: Vec<&mut Proc> = dec_proc.into_iter().collect();
    procs.push(&mut enc);
    let decoding = decoded.is_some();

    let cores = thread::available_parallelism().map_or(2, |n| n.get());
    let workers = frames.threads.clamp(1, cores);
    let buffers = workers + 2;
    let mut cause = None;
    let mut killed = None;
    thread::scope(|s| {
        let (in_free_tx, in_free_rx) = mpsc::sync_channel::<Vec<u8>>(buffers);
        let (out_free_tx, out_free_rx) = mpsc::sync_channel::<Vec<u8>>(buffers);
        let (work_tx, work_rx) = mpsc::sync_channel::<(u64, Vec<u8>)>(buffers);
        let (done_tx, done_rx) = mpsc::sync_channel::<(u64, Result<Vec<u8>, String>)>(buffers);
        let (end_tx, end_rx) = mpsc::channel::<End>();
        let bytes_in = if decoded.is_some() {
            frames.bytes_in
        } else {
            0
        };
        for _ in 0..buffers {
            let _ = in_free_tx.send(vec![0; bytes_in]);
            let _ = out_free_tx.send(vec![0; frames.bytes_out]);
        }
        let work_rx = Arc::new(std::sync::Mutex::new(work_rx));
        let out_free_rx = Arc::new(std::sync::Mutex::new(out_free_rx));

        // Reader: whole frames in order, exactly `count`, then end-of-file, unless the decoder
        // goes on to a later pipe.
        let end = end_tx.clone();
        let mut decoded = decoded;
        s.spawn(move || {
            let mut n = 0u64;
            let r = loop {
                if n == frames.count {
                    let Some(r) = decoded.as_mut().filter(|_| last) else {
                        break Ok(());
                    };
                    let mut more = [0u8; 1];
                    break match read_frame(r, &mut more, n) {
                        Ok(false) => Ok(()),
                        Ok(true) | Err(_) => Err(format!(
                            "the decoder gave more than {} frames",
                            frames.count
                        )),
                    };
                }
                let Ok(mut buf) = in_free_rx.recv() else {
                    break Ok(());
                };
                if let Some(r) = decoded.as_mut() {
                    match read_frame(r, &mut buf, n) {
                        Ok(true) => {}
                        Ok(false) => break Ok(()),
                        Err(e) => break Err(e),
                    }
                }
                if work_tx.send((n, buf)).is_err() {
                    break Ok(());
                }
                n += 1;
            };
            let _ = end.send(r.map_or_else(|e| End::Pipe(DECODER, e), |()| End::Read));
        });

        for _ in 0..workers {
            let (work_rx, out_free_rx) = (work_rx.clone(), out_free_rx.clone());
            let (done_tx, in_free_tx) = (done_tx.clone(), in_free_tx.clone());
            let with_input = bytes_in > 0;
            s.spawn(move || {
                loop {
                    // The output buffer first: a painter never holds a frame while it waits.
                    let Ok(rx) = out_free_rx.lock() else { return };
                    let Ok(mut out) = rx.recv() else { return };
                    drop(rx);
                    let Ok(rx) = work_rx.lock() else { return };
                    let Ok((n, buf)) = rx.recv() else { return };
                    drop(rx);
                    let input = with_input.then_some(&buf[..]);
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        paint(n, input, &mut out)
                    }))
                    .unwrap_or_else(|p| Err(panic_text(&*p)));
                    if let Err(e) = r {
                        let _ = done_tx.send((n, Err(e)));
                        return;
                    }
                    let _ = in_free_tx.send(buf);
                    if done_tx.send((n, Ok(out))).is_err() {
                        return;
                    }
                }
            });
        }
        // Only the threads hold channel ends now, so a thread that ends is noticed.
        drop((work_rx, out_free_rx, done_tx, in_free_tx));

        // Writer: in order.
        s.spawn(move || {
            let mut waiting = std::collections::BTreeMap::new();
            let mut next = 0u64;
            let r = 'run: loop {
                let Ok((n, r)) = done_rx.recv() else {
                    break End::Written(next);
                };
                let buf = match r {
                    Ok(b) => b,
                    Err(e) => break End::Painter(n, e),
                };
                waiting.insert(n, buf);
                while let Some(buf) = waiting.remove(&next) {
                    if let Err(e) = std::io::Write::write_all(&mut enc_in, &buf) {
                        break 'run End::Pipe(ENCODER, format!("writing frame {next}: {e}"));
                    }
                    next += 1;
                    let _ = out_free_tx.send(buf);
                }
            };
            drop(enc_in); // end-of-file for the encoder
            let _ = end_tx.send(r);
        });

        // Both ends, or the first error.
        let (mut read, mut written) = (false, None);
        while !(read && written.is_some()) {
            match end_rx.recv_timeout(POLL) {
                Ok(End::Read) => read = true,
                Ok(End::Written(n)) => written = Some(n),
                Ok(End::Painter(n, e)) => {
                    cause = Some(Cause::Painter(n, e));
                    break;
                }
                Ok(End::Pipe(side, e)) => {
                    cause = Some(Cause::Pipe(side, e));
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if cancel.is_cancelled() {
                cause = Some(Cause::Cancelled);
                break;
            } else if Instant::now() >= deadline {
                cause = Some(Cause::Timeout);
                break;
            }
        }
        let written = written.unwrap_or(0);
        if cause.is_none() && written != frames.count {
            // The frames ended early: the decoder's side (or, without one, the encoder's).
            let side = if decoding { DECODER } else { ENCODER };
            cause = Some(Cause::Pipe(
                side,
                format!("{written} frames instead of {}", frames.count),
            ));
        }
        // A process that ended by itself explains a broken pipe: give it a moment to be seen
        // ended before the others are killed.
        if let Some(Cause::Pipe(side, _)) = cause
            && let Some(stop) = settle(&mut procs, side, PIPE_GRACE, cancel, deadline)
        {
            cause = Some(stop);
        }
        if cause.is_some() {
            kill(&mut procs);
            killed = Some(Instant::now());
        }
    });

    // Every thread has ended; the processes end on their own or were killed. A decoder that goes
    // on to a later pipe is not awaited unless the pipe failed.
    let awaited = |p: &Proc, killed: Option<Instant>| killed.is_some() || last || p.what != DECODER;
    loop {
        let mut running = false;
        for p in procs.iter_mut().filter(|p| !p.done && awaited(p, killed)) {
            match p.child.try_wait() {
                Ok(Some(s)) => {
                    p.done = true;
                    if killed.is_none() {
                        p.own = Some(s);
                    }
                }
                Ok(None) => running = true,
                Err(e) => {
                    kill_tree(&mut p.child);
                    let _ = p.child.wait();
                    p.done = true;
                    cause.get_or_insert(Cause::Pipe(p.what, e.to_string()));
                }
            }
        }
        if !running {
            break;
        }
        match killed {
            Some(at) if at.elapsed() > KILL_GRACE => break,
            Some(_) => {}
            None if cancel.is_cancelled() || Instant::now() >= deadline => {
                cause = Some(if cancel.is_cancelled() {
                    Cause::Cancelled
                } else {
                    Cause::Timeout
                });
                kill(&mut procs);
                killed = Some(Instant::now());
            }
            None => {}
        }
        thread::sleep(Duration::from_millis(5));
    }

    let grace = if killed.is_some() {
        STDERR_GRACE_KILLED
    } else {
        STDERR_GRACE
    };
    // A decoder that goes on has no tail yet: its stderr is read until it ends.
    let tails: Vec<String> = procs
        .iter()
        .map(|p| {
            if awaited(p, killed) {
                p.tail.recv_timeout(grace).unwrap_or_default()
            } else {
                String::new()
            }
        })
        .collect();
    // The first process that failed, in the order started, the one doing `first` before the other.
    let failure = |first: Option<&str>| {
        let mut order: Vec<(&Proc, &String)> = procs.iter().map(|p| &**p).zip(&tails).collect();
        order.sort_by_key(|(p, _)| Some(p.what) != first);
        order.into_iter().find_map(|(p, tail)| {
            let s = p.own.filter(|s| !s.success())?;
            Some(MediaError::Failed {
                what: p.what.to_string(),
                code: s.code(),
                stderr: with_signal(tail, s),
            })
        })
    };
    let tail_of = |what: &str| {
        procs
            .iter()
            .zip(&tails)
            .find(|(p, _)| p.what == what)
            .map(|(_, t)| t.clone())
            .unwrap_or_default()
    };
    match cause {
        Some(Cause::Painter(n, message)) => Err(MediaError::Painter {
            clip: String::new(),
            frame: i64::try_from(n).unwrap_or(i64::MAX),
            message,
        }),
        Some(Cause::Cancelled) => Err(MediaError::Cancelled),
        Some(Cause::Timeout) => Err(MediaError::Timeout {
            secs: limits.timeout.as_secs(),
            stderr: tails
                .iter()
                .rev()
                .find(|t| !t.is_empty())
                .cloned()
                .unwrap_or_default(),
        }),
        // A process that failed by itself explains the broken pipe it left behind: the one on
        // that side of it first.
        Some(Cause::Pipe(side, e)) => Err(failure(Some(side)).unwrap_or(MediaError::Io(e))),
        None => match failure(None) {
            Some(f) => Err(f),
            None => Ok(Piped {
                decoder_tail: tail_of(DECODER),
                encoder_tail: tail_of(ENCODER),
            }),
        },
    }
}

/// Records the status of processes that end within `grace`, until the one doing `side` (where the
/// pipe broke) has failed, its status explaining the break, or all have ended. The other one's
/// failure does not end the wait: it may have failed only because of the break (a decoder whose
/// reader stopped dies of its broken pipe). A cancel or the run's `deadline` ends the wait at
/// once, and is then the cause to report.
fn settle(
    procs: &mut [&mut Proc],
    side: &str,
    grace: Duration,
    cancel: &CancelToken,
    deadline: Instant,
) -> Option<Cause> {
    let until = Instant::now() + grace;
    loop {
        for p in procs.iter_mut().filter(|p| p.own.is_none()) {
            if let Ok(Some(s)) = p.child.try_wait() {
                p.own = Some(s);
                p.done = true;
            }
        }
        let explained = procs
            .iter()
            .any(|p| p.what == side && p.own.is_some_and(|s| !s.success()));
        if explained || procs.iter().all(|p| p.own.is_some()) {
            return None;
        }
        if cancel.is_cancelled() {
            return Some(Cause::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Some(Cause::Timeout);
        }
        if now >= until {
            return None;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn kill(procs: &mut [&mut Proc]) {
    for p in procs.iter_mut().filter(|p| !p.done) {
        kill_tree(&mut p.child);
    }
}

/// The stderr tail, with the signal that ended the process when there was one.
fn with_signal(tail: &str, status: ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return format!("{tail}\nended by signal {sig}");
        }
    }
    let _ = status;
    tail.to_string()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> (std::path::PathBuf, Vec<OsString>) {
        ("/bin/sh".into(), vec!["-c".into(), script.into()])
    }

    /// `text` made this test program's own (its process id appended), for markers that
    /// `running` looks for: test programs run side by side must not see each other's processes,
    /// nor each other's pgrep looking for the same marker.
    fn own(text: &str) -> String {
        format!("{text}{:07}", std::process::id())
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
        let which = Command::new("pgrep")
            .args(["-fl", marker])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        panic!("a process matching '{marker}' survived the kill:\n{which}");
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
        let (p, a) = sh(&format!("{}; :", own("sleep 29.31")));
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
        assert_gone(&own("sleep 29.31"));

        let (p, a) = sh(&format!("{}; :", own("sleep 29.32")));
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
        assert_gone(&own("sleep 29.32"));
    }

    #[test]
    fn early_stop_kills_a_forking_writer() {
        // The grandchild `yes` writes forever; stopping after 2 chunks must not hang.
        let (p, a) = sh(&format!("yes {}; :", own("cinecut-early-stop-marker-")));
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
        assert_gone(&own("cinecut-early-stop-marker-"));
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

    /// Frames of 8 bytes: frame k is the byte k repeated. A "decoder" printing `n` of them.
    fn frames_script(n: usize) -> String {
        let mut s = String::from("printf '");
        for k in 0..n {
            for _ in 0..8 {
                s.push_str(&format!("\\{:03o}", k % 256));
            }
        }
        s.push('\'');
        s
    }

    fn frames(count: u64) -> Frames {
        Frames {
            count,
            bytes_in: 8,
            bytes_out: 8,
            threads: 3,
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("cinecut-pipe-{name}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    /// Adds one to every byte, slowly enough that frames finish out of order.
    fn plus_one(n: u64, input: Option<&[u8]>, out: &mut [u8]) -> Result<(), String> {
        if n.is_multiple_of(3) {
            thread::sleep(Duration::from_millis(3));
        }
        let input = input.ok_or("no input")?;
        for (o, i) in out.iter_mut().zip(input) {
            *o = i.wrapping_add(1);
        }
        Ok(())
    }

    #[test]
    fn frames_go_through_in_order() {
        let dir = scratch("order");
        let file = dir.join("out.raw");
        let (p, dec) = sh(&frames_script(40));
        let (_, enc) = sh(&format!("cat > '{}'", file.display()));
        let piped = run_piped(
            &p,
            &dec,
            &enc,
            frames(40),
            Limits::secs(10),
            &CancelToken::new(),
            &plus_one,
        )
        .unwrap();
        assert!(piped.decoder_tail.is_empty());
        let got = std::fs::read(&file).unwrap();
        let want: Vec<u8> = (0..40u8).flat_map(|k| [k + 1; 8]).collect();
        assert_eq!(got, want);
        // Without a decoder the painter makes the frames.
        let made = |n: u64, input: Option<&[u8]>, out: &mut [u8]| {
            assert!(input.is_none());
            out.fill(n as u8);
            Ok(())
        };
        run_fed(
            &p,
            &enc,
            frames(7),
            Limits::secs(10),
            &CancelToken::new(),
            &made,
        )
        .unwrap();
        let got = std::fs::read(&file).unwrap();
        assert_eq!(got, (0..7u8).flat_map(|k| [k; 8]).collect::<Vec<_>>());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One decoder read by several pipes in turn, with frames dropped between them: each pipe
    /// gets the frames after the previous one's, the last one checks that nothing follows.
    #[test]
    fn a_decoder_goes_on_from_pipe_to_pipe() {
        let dir = scratch("continued");
        let none = CancelToken::new();
        let (p, dec) = sh(&frames_script(40));
        let file = |k: usize| dir.join(format!("out{k}.raw"));
        let enc = |k: usize| sh(&format!("cat > '{}'", file(k).display())).1;
        let mut d = Decoder::start(&p, &dec).unwrap();
        let limits = Limits::secs(10);
        let piped = run_continued(
            &p,
            &mut d,
            false,
            &enc(0),
            frames(10),
            limits,
            &none,
            &plus_one,
        );
        assert!(piped.unwrap().decoder_tail.is_empty());
        skip_frames(&mut d, 5, 8, limits, &none).unwrap();
        run_continued(
            &p,
            &mut d,
            false,
            &enc(1),
            frames(15),
            limits,
            &none,
            &plus_one,
        )
        .unwrap();
        run_continued(
            &p,
            &mut d,
            true,
            &enc(2),
            frames(10),
            limits,
            &none,
            &plus_one,
        )
        .unwrap();
        let plus = |r: std::ops::Range<u8>| r.flat_map(|k| [k + 1; 8]).collect::<Vec<_>>();
        assert_eq!(std::fs::read(file(0)).unwrap(), plus(0..10));
        assert_eq!(std::fs::read(file(1)).unwrap(), plus(15..30));
        assert_eq!(std::fs::read(file(2)).unwrap(), plus(30..40));
        // The last pipe of a decoder with more frames: as in `run_piped`.
        let mut d = Decoder::start(&p, &dec).unwrap();
        run_continued(
            &p,
            &mut d,
            false,
            &enc(0),
            frames(30),
            limits,
            &none,
            &plus_one,
        )
        .unwrap();
        let r = run_continued(
            &p,
            &mut d,
            true,
            &enc(1),
            frames(5),
            limits,
            &none,
            &plus_one,
        );
        assert_eq!(
            r.err(),
            Some(MediaError::Io("the decoder gave more than 5 frames".into()))
        );
        // Fewer frames than dropped: the count is the error.
        let mut d = Decoder::start(&p, &dec).unwrap();
        let r = skip_frames(&mut d, 41, 8, limits, &none);
        assert_eq!(
            r.err(),
            Some(MediaError::Io("40 frames instead of 41".into()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Between pipes a decoder waits on its full output, under no deadline, until its owner ends
    /// it; one killed meanwhile is the next pipe's error, and so is a failure of that pipe for the
    /// decoder too.
    #[test]
    fn a_waiting_decoder_lives_as_long_as_its_owner_only() {
        let none = CancelToken::new();
        let marker = own("cinecut-pipe-waiting-marker-");
        let (p, dec) = sh(&format!("yes {marker}; :"));
        let (_, enc) = sh("cat > /dev/null; :");
        let ok = |_: u64, _: Option<&[u8]>, _: &mut [u8]| Ok(());
        let short = Limits {
            timeout: Duration::from_millis(500),
            max_stdout: 0,
        };
        let mut d = Decoder::start(&p, &dec).unwrap();
        run_continued(&p, &mut d, false, &enc, frames(5), short, &none, &ok).unwrap();
        thread::sleep(Duration::from_millis(800));
        assert_eq!(running(&marker), Some(true));
        skip_frames(&mut d, 20_000, 8, short, &none).unwrap();
        thread::sleep(Duration::from_millis(800));
        run_continued(&p, &mut d, false, &enc, frames(5), short, &none, &ok).unwrap();
        assert_eq!(running(&marker), Some(true));
        drop(d);
        assert_gone(&marker);
        // Killed while it waits: what its status says, once the frames it had written are read.
        for drops in [false, true] {
            let mut d = Decoder::start(&p, &dec).unwrap();
            run_continued(&p, &mut d, false, &enc, frames(5), short, &none, &ok).unwrap();
            let _ = Command::new("pkill").args(["-9", "-f", &marker]).status();
            let r = if drops {
                skip_frames(&mut d, 1_000_000, 8, Limits::secs(10), &none)
            } else {
                let many = frames(1_000_000);
                run_continued(&p, &mut d, true, &enc, many, Limits::secs(10), &none, &ok).map(drop)
            };
            match &r {
                Err(MediaError::Failed {
                    what,
                    code: None,
                    stderr,
                }) if what == DECODER => assert!(stderr.contains("signal 9"), "{stderr}"),
                other => panic!("{other:?}"),
            }
            assert_gone(&marker);
        }
        // A painter's error or a cancel in a pipe whose decoder would go on ends the decoder.
        let fail = |n: u64, _: Option<&[u8]>, _: &mut [u8]| match n {
            3 => Err("no such layer".to_string()),
            _ => Ok(()),
        };
        let mut d = Decoder::start(&p, &dec).unwrap();
        let r = run_continued(&p, &mut d, false, &enc, frames(10), short, &none, &fail);
        assert!(
            matches!(r, Err(MediaError::Painter { frame: 3, .. })),
            "{r:?}"
        );
        assert_gone(&marker);
        let cancelled = CancelToken::new();
        cancelled.cancel();
        let mut d = Decoder::start(&p, &dec).unwrap();
        let r = run_continued(&p, &mut d, false, &enc, frames(10), short, &cancelled, &ok);
        assert_eq!(r.err(), Some(MediaError::Cancelled));
        assert_gone(&marker);
        let mut d = Decoder::start(&p, &dec).unwrap();
        let r = skip_frames(&mut d, 1_000_000_000, 8, short, &cancelled);
        assert_eq!(r.err(), Some(MediaError::Cancelled));
        assert_gone(&marker);
        // Dropping frames is bound by its own deadline.
        let mut d = Decoder::start(&p, &dec).unwrap();
        let t0 = Instant::now();
        let r = skip_frames(&mut d, u64::MAX / 16, 8, short, &none);
        assert!(matches!(r, Err(MediaError::Timeout { .. })), "{r:?}");
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "took {:?}",
            t0.elapsed()
        );
        assert_gone(&marker);
    }

    #[test]
    fn a_painter_error_or_panic_is_the_error_with_its_frame() {
        // An endless decoder and an encoder that would wait for ever: the error must end both.
        let (p, dec) = sh(&format!("yes {}; :", own("cinecut-pipe-painter-marker-")));
        let (_, enc) = sh("cat > /dev/null; :");
        let fail = |n: u64, _: Option<&[u8]>, _: &mut [u8]| {
            if n == 25 {
                Err("no such layer".to_string())
            } else {
                Ok(())
            }
        };
        let t0 = Instant::now();
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(1_000_000),
            Limits::secs(20),
            &CancelToken::new(),
            &fail,
        );
        assert_eq!(
            r.err(),
            Some(MediaError::Painter {
                clip: String::new(),
                frame: 25,
                message: "no such layer".into()
            })
        );
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "took {:?}",
            t0.elapsed()
        );
        assert_gone(&own("cinecut-pipe-painter-marker-"));
        let panics = |n: u64, _: Option<&[u8]>, _: &mut [u8]| {
            assert!(n != 9, "frame nine");
            Ok(())
        };
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(1_000_000),
            Limits::secs(20),
            &CancelToken::new(),
            &panics,
        );
        match r {
            Err(MediaError::Painter {
                frame: 9, message, ..
            }) => {
                assert!(message.contains("frame nine"), "{message}")
            }
            other => panic!("{other:?}"),
        }
        assert_gone(&own("cinecut-pipe-painter-marker-"));
        let r = run_fed(
            &p,
            &enc,
            frames(100),
            Limits::secs(20),
            &CancelToken::new(),
            &fail,
        );
        assert!(
            matches!(r, Err(MediaError::Painter { frame: 25, .. })),
            "{r:?}"
        );
    }

    #[test]
    fn a_process_that_fails_explains_the_broken_pipe() {
        let ok = |_: u64, _: Option<&[u8]>, _: &mut [u8]| Ok(());
        // The decoder dies inside a frame.
        let (p, dec) = sh(&format!("{}; printf abc; exit 3", frames_script(5)));
        let (_, enc) = sh("cat > /dev/null");
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(10),
            Limits::secs(10),
            &CancelToken::new(),
            &ok,
        );
        assert!(
            matches!(&r, Err(MediaError::Failed { what, code: Some(3), .. }) if what == DECODER),
            "{r:?}"
        );
        // Killed by a signal, its own process included.
        let (_, dec) = sh(&format!("{}; printf abc; kill -9 $$", frames_script(5)));
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(10),
            Limits::secs(10),
            &CancelToken::new(),
            &ok,
        );
        match &r {
            Err(MediaError::Failed {
                what,
                code: None,
                stderr,
            }) if what == DECODER => {
                assert!(stderr.contains("signal 9"), "{stderr}");
            }
            other => panic!("{other:?}"),
        }
        // The encoder fails: its status, not "broken pipe".
        let (_, dec) = sh(&format!("yes {}; :", own("cinecut-pipe-encoder-marker-")));
        let (_, enc) = sh("head -c 20 > /dev/null; echo 'cannot write' >&2; exit 2");
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(1_000_000),
            Limits::secs(10),
            &CancelToken::new(),
            &ok,
        );
        match &r {
            Err(MediaError::Failed {
                what,
                code: Some(2),
                stderr,
            }) if what == ENCODER => {
                assert!(stderr.contains("cannot write"), "{stderr}");
            }
            other => panic!("{other:?}"),
        }
        assert_gone(&own("cinecut-pipe-encoder-marker-"));
        // An encoder that stops reading but says nothing wrong: the pipe is the error.
        let (_, enc) = sh("head -c 20 > /dev/null");
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(1_000_000),
            Limits::secs(10),
            &CancelToken::new(),
            &ok,
        );
        assert!(
            matches!(&r, Err(MediaError::Io(e)) if e.starts_with("writing frame")),
            "{r:?}"
        );
        assert_gone(&own("cinecut-pipe-encoder-marker-"));
    }

    #[test]
    fn the_number_of_frames_is_checked() {
        let ok = |_: u64, _: Option<&[u8]>, _: &mut [u8]| Ok(());
        let (p, dec) = sh(&frames_script(3));
        let (_, enc) = sh("cat > /dev/null");
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(5),
            Limits::secs(10),
            &CancelToken::new(),
            &ok,
        );
        assert_eq!(
            r.err(),
            Some(MediaError::Io("3 frames instead of 5".into()))
        );
        let (_, dec) = sh(&frames_script(6));
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(5),
            Limits::secs(10),
            &CancelToken::new(),
            &ok,
        );
        assert_eq!(
            r.err(),
            Some(MediaError::Io("the decoder gave more than 5 frames".into()))
        );
    }

    #[test]
    fn a_failure_to_store_names_the_file_written() {
        let failed = |stderr: &str| MediaError::Failed {
            what: ENCODER.into(),
            code: Some(228),
            stderr: stderr.into(),
        };
        let file = Path::new("/disk/.out.mp4.1-2.parts/paint0-0.mkv");
        let full = "[out#0/matroska @ 0x6000] Error writing trailer: No space left on device";
        assert_eq!(
            writing::<()>(Err(failed(full)), file),
            Err(MediaError::Failed {
                what: format!("{ENCODER} into /disk/.out.mp4.1-2.parts/paint0-0.mkv"),
                code: Some(228),
                stderr: full.into(),
            })
        );
        let other = "Invalid data found when processing input";
        assert_eq!(writing::<()>(Err(failed(other)), file), Err(failed(other)));
        assert_eq!(
            writing::<()>(Err(MediaError::Cancelled), file),
            Err(MediaError::Cancelled)
        );
        assert_eq!(writing(Ok(7), file), Ok(7));
    }

    #[test]
    fn the_side_whose_pipe_broke_explains_it() {
        let ok = |_: u64, _: Option<&[u8]>, _: &mut [u8]| Ok(());
        let none = CancelToken::new();
        // The encoder closes its input (a full disk, say) and fails a moment later; the decoder,
        // whose reader stopped, has failed of its broken pipe before: the encoder is reported.
        let marker = own("cinecut-pipe-blame-");
        let (p, dec) = sh(&format!("yes {marker} || exit 1"));
        let (_, enc) = sh("head -c 20 > /dev/null; exec 0<&-; sleep 0.3; \
             echo 'No space left on device' >&2; exit 2");
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(1_000_000),
            Limits::secs(10),
            &none,
            &ok,
        );
        match &r {
            Err(MediaError::Failed {
                what,
                code: Some(2),
                stderr,
            }) if what == ENCODER => {
                assert!(stderr.contains("No space left on device"), "{stderr}");
            }
            other => panic!("{other:?}"),
        }
        assert_gone(&marker);
        // The mirror: the decoder's output ends inside a frame and the decoder fails a moment
        // later; the encoder, whose input ended, has failed before: the decoder is reported.
        let (_, dec) = sh(&format!(
            "{}; printf abc; exec 1>&-; sleep 0.3; echo 'cannot read the source' >&2; exit 2",
            frames_script(3)
        ));
        let (_, enc) = sh("cat > /dev/null; echo 'its input ended' >&2; exit 1");
        let r = run_piped(&p, &dec, &enc, frames(10), Limits::secs(10), &none, &ok);
        match &r {
            Err(MediaError::Failed {
                what,
                code: Some(2),
                stderr,
            }) if what == DECODER => {
                assert!(stderr.contains("cannot read the source"), "{stderr}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_broken_pipe_waits_for_its_cause_only_until_a_cancel_or_the_deadline() {
        let ok = |_: u64, _: Option<&[u8]>, _: &mut [u8]| Ok(());
        // The decoder closes its output after 2 of 10 frames and neither process ends: the
        // wait for one to explain the broken pipe is ended by a cancel, then by the deadline.
        let (dec_marker, enc_marker) = (own("sleep 27."), own("sleep 26."));
        let dec_script = format!("{}; exec 1>&-; {dec_marker}; :", frames_script(2));
        let (p, dec) = sh(&dec_script);
        let (_, enc) = sh(&format!("cat > /dev/null; {enc_marker}; :"));
        let tok = CancelToken::new();
        let canceller = {
            let tok = tok.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                tok.cancel();
            })
        };
        let t0 = Instant::now();
        let r = run_piped(&p, &dec, &enc, frames(10), Limits::secs(30), &tok, &ok);
        canceller.join().unwrap();
        assert_eq!(r.err(), Some(MediaError::Cancelled));
        assert!(t0.elapsed() < PIPE_GRACE, "took {:?}", t0.elapsed());
        assert_gone(&dec_marker);
        assert_gone(&enc_marker);
        let limits = Limits {
            timeout: Duration::from_millis(600),
            max_stdout: 0,
        };
        let t0 = Instant::now();
        let r = run_piped(&p, &dec, &enc, frames(10), limits, &CancelToken::new(), &ok);
        assert!(matches!(r, Err(MediaError::Timeout { .. })), "{r:?}");
        assert!(t0.elapsed() < PIPE_GRACE, "took {:?}", t0.elapsed());
        assert_gone(&dec_marker);
        assert_gone(&enc_marker);
    }

    #[test]
    fn cancel_and_deadline_end_everything() {
        let slow = |_: u64, _: Option<&[u8]>, _: &mut [u8]| {
            thread::sleep(Duration::from_millis(2));
            Ok(())
        };
        let (p, dec) = sh(&format!("yes {}; :", own("cinecut-pipe-cancel-marker-")));
        let (_, enc) = sh("cat > /dev/null; :");
        let tok = CancelToken::new();
        let canceller = {
            let tok = tok.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                tok.cancel();
            })
        };
        let t0 = Instant::now();
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(1_000_000),
            Limits::secs(30),
            &tok,
            &slow,
        );
        canceller.join().unwrap();
        assert_eq!(r.err(), Some(MediaError::Cancelled));
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "took {:?}",
            t0.elapsed()
        );
        assert_gone(&own("cinecut-pipe-cancel-marker-"));

        let (_, dec) = sh(&format!("yes {}; :", own("cinecut-pipe-deadline-marker-")));
        let t0 = Instant::now();
        let limits = Limits {
            timeout: Duration::from_millis(300),
            max_stdout: 0,
        };
        let r = run_piped(
            &p,
            &dec,
            &enc,
            frames(1_000_000),
            limits,
            &CancelToken::new(),
            &slow,
        );
        assert!(matches!(r, Err(MediaError::Timeout { .. })), "{r:?}");
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "took {:?}",
            t0.elapsed()
        );
        assert_gone(&own("cinecut-pipe-deadline-marker-"));
        // A decoder that gave every frame but never ends is still bound by the deadline.
        let (_, dec) = sh(&format!("{}; {}; :", frames_script(2), own("sleep 29.33")));
        let ok = |_: u64, _: Option<&[u8]>, _: &mut [u8]| Ok(());
        let t0 = Instant::now();
        let r = run_piped(&p, &dec, &enc, frames(2), limits, &CancelToken::new(), &ok);
        assert!(matches!(r, Err(MediaError::Timeout { .. })), "{r:?}");
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "took {:?}",
            t0.elapsed()
        );
        assert_gone(&own("sleep 29.33"));
    }

    #[test]
    fn bad_programs_and_sizes_are_errors() {
        let ok = |_: u64, _: Option<&[u8]>, _: &mut [u8]| Ok(());
        let (p, dec) = sh(&format!("yes {}; :", own("cinecut-pipe-spawn-marker-")));
        // The same program runs both: a missing one fails before anything starts.
        let r = run_piped(
            Path::new("/nonexistent/cinecut-no-such"),
            &dec,
            &dec,
            frames(3),
            Limits::secs(5),
            &CancelToken::new(),
            &ok,
        );
        assert!(matches!(r, Err(MediaError::Spawn { .. })), "{r:?}");
        let r = run_fed(
            &p,
            &[],
            Frames {
                bytes_out: 0,
                ..frames(3)
            },
            Limits::secs(5),
            &CancelToken::new(),
            &ok,
        );
        assert!(matches!(r, Err(MediaError::Unsupported(_))), "{r:?}");
        assert_gone(&own("cinecut-pipe-spawn-marker-"));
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
