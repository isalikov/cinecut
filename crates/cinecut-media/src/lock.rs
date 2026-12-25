//! One speech-model run at a time on this machine: a model takes gigabytes of memory, and
//! several agents use Cinecut at once.
//!
//! The lock is an advisory lock on one file per user, the same for every Cinecut process
//! whatever its cache or working directory. The operating system drops it when the last
//! handle closes, so a killed process never leaves it behind. The speech model gets a handle
//! too (as its stdin, see `process::run_holding`): if Cinecut is killed and the model runs
//! on, the lock lasts until the model is gone as well.
//!
//! The file names the processes that hold the lock, so that a wait that takes too long can
//! say what to look at. Cinecut never stops another process itself.

use crate::error::MediaError;
use crate::process::CancelToken;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Error, ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(50);
/// How long one holder may keep others waiting. A queue may take longer: the time starts
/// again when the lock passes to another holder.
const MAX_WAIT: Duration = Duration::from_secs(15 * 60);

/// Held until dropped.
#[derive(Debug)]
pub(crate) struct ModelLock(File);

impl ModelLock {
    /// Wait for the lock at `path`, or at the place shared by all processes of the user.
    pub(crate) fn acquire(
        path: Option<&Path>,
        cancel: &CancelToken,
    ) -> Result<ModelLock, MediaError> {
        let (file, path) = match path {
            Some(p) => open(p).map(|f| (f, p.to_path_buf())),
            None => {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                open_shared(home, &std::env::temp_dir())
            }
        }
        .map_err(|e| MediaError::Io(format!("cannot open the speech model lock: {e}")))?;
        ModelLock::wait(file, &path, cancel, MAX_WAIT)
    }

    fn wait(
        file: File,
        path: &Path,
        cancel: &CancelToken,
        limit: Duration,
    ) -> Result<ModelLock, MediaError> {
        let mut holder = String::new();
        let mut since = Instant::now();
        loop {
            if cancel.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            match file.try_lock() {
                Ok(()) => {
                    let lock = ModelLock(file);
                    let _ = lock.0.set_len(0);
                    lock.note("cinecut", std::process::id());
                    return Ok(lock);
                }
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) if e.kind() == ErrorKind::Interrupted => continue,
                Err(TryLockError::Error(e)) => {
                    return Err(MediaError::Io(format!(
                        "cannot lock '{}': {e}",
                        path.display()
                    )));
                }
            }
            let now = std::fs::read_to_string(path).unwrap_or_default();
            if now != holder {
                holder = now;
                since = Instant::now();
            } else if since.elapsed() >= limit {
                return Err(MediaError::Timeout {
                    secs: limit.as_secs(),
                    stderr: blocked_by(&holder, path),
                });
            }
            thread::sleep(POLL);
        }
    }

    /// A handle for the model's stdin. The file position is at the end, so it reads nothing.
    pub(crate) fn stdin(&self) -> Result<Stdio, MediaError> {
        (&self.0)
            .seek(SeekFrom::End(0))
            .and_then(|_| self.0.try_clone())
            .map(Stdio::from)
            .map_err(|e| MediaError::Io(format!("cannot share the lock file: {e}")))
    }

    pub(crate) fn model_started(&self, pid: u32) {
        self.note("model", pid);
    }

    /// Add a holder. Only for messages: a file that cannot be written still locks.
    fn note(&self, what: &str, pid: u32) {
        let mut file = &self.0;
        let _ = file
            .seek(SeekFrom::End(0))
            .and_then(|_| file.write_all(format!("{what} {pid}\n").as_bytes()));
    }
}

impl Drop for ModelLock {
    fn drop(&mut self) {
        let _ = self.0.set_len(0);
    }
}

/// What to do about a lock that is held for too long.
fn blocked_by(holder: &str, path: &Path) -> String {
    let pid = |what: &str| {
        let mut lines = holder.lines().rev();
        lines.find_map(|l| l.strip_prefix(what)?.trim().parse::<u32>().ok())
    };
    let who = match (pid("model "), pid("cinecut ")) {
        (Some(m), Some(c)) => format!("whisper.cpp (pid {m}, started by cinecut pid {c})"),
        (Some(p), None) | (None, Some(p)) => format!("a process with pid {p}"),
        (None, None) => "an unknown process".into(),
    };
    format!(
        "{who} still holds the speech model lock '{}'; check whether it is stuck, stop it if so, and try again",
        path.display()
    )
}

/// `~/.cache/cinecut/whisper.lock`, deliberately not moved by `XDG_CACHE_HOME`, `TMPDIR` or
/// `--cache`, which differ between processes. A private directory under `temp` is used only
/// when there is no home directory or nothing can be created or opened in it.
fn open_shared(home: Option<PathBuf>, temp: &Path) -> std::io::Result<(File, PathBuf)> {
    if let Some(home) = home.filter(|h| h.is_absolute()) {
        let path = home.join(".cache").join("cinecut").join("whisper.lock");
        match open(&path) {
            Ok(f) => return Ok((f, path)),
            Err(e) if unusable(&e) => {}
            Err(e) => return Err(e),
        }
    }
    let path = private_dir(temp)?.join("whisper.lock");
    Ok((open(&path)?, path))
}

/// The place itself cannot be used, unlike a passing failure such as too many open files,
/// where another place would mean two models at once.
fn unusable(e: &Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::NotFound
            | ErrorKind::PermissionDenied
            | ErrorKind::ReadOnlyFilesystem
            | ErrorKind::NotADirectory
            | ErrorKind::AlreadyExists
    )
}

/// `<temp>/cinecut-<user id>`, which only this user can enter. The temporary directory may be
/// shared: anything another user planted there, a symlink included, is refused.
#[cfg(unix)]
fn private_dir(temp: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let user = user_id(temp)?;
    let dir = temp.join(format!("cinecut-{user}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = std::fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != user || meta.mode() & 0o077 != 0 {
        return Err(Error::other(format!(
            "'{}' is not a private directory of this user; remove it",
            dir.display()
        )));
    }
    Ok(dir)
}

#[cfg(not(unix))]
fn private_dir(temp: &Path) -> std::io::Result<PathBuf> {
    Ok(temp.join("cinecut"))
}

/// The user id of this process, read from a file it creates.
#[cfg(unix)]
fn user_id(temp: &Path) -> std::io::Result<u32> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let path = temp.join(format!(
        ".cinecut-user-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // `create_new` never follows or opens something that is already there.
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let user = file.metadata().map(|m| m.uid());
    let _ = std::fs::remove_file(&path);
    user
}

fn open(path: &Path) -> std::io::Result<File> {
    let created = match path.parent() {
        Some(dir) => std::fs::create_dir_all(dir),
        None => Ok(()),
    };
    created
        .and_then(|()| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
        })
        // A sandbox may only read the home directory: an existing file can still be locked.
        .or_else(|e| File::open(path).map_err(|_| e))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::process::{self, Limits};
    use crate::tmp::TempDir;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    fn lock(path: &Path) -> Result<ModelLock, MediaError> {
        ModelLock::acquire(Some(path), &CancelToken::new())
    }

    fn is_free(path: &Path) -> bool {
        open(path).expect("lock file").try_lock().is_ok()
    }

    fn wait_until(what: &str, ok: impl Fn() -> bool) {
        let t0 = Instant::now();
        while !ok() {
            assert!(t0.elapsed() < Duration::from_secs(20), "waited for: {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn threads_take_turns() {
        let dir = TempDir::new("lock-threads").unwrap();
        let path = dir.path().join("a/b/whisper.lock");
        let inside = AtomicUsize::new(0);
        thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let _held = lock(&path).unwrap();
                    assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0, "two at once");
                    thread::sleep(Duration::from_millis(60));
                    inside.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        // Not at once: a process started meanwhile by another test shares the lock file until
        // it runs its program (or, when that fails, until it is gone).
        wait_until("the lock to be free after its last holder", || {
            is_free(&path)
        });
    }

    #[test]
    fn cancel_ends_the_wait() {
        let dir = TempDir::new("lock-cancel").unwrap();
        let path = dir.path().join("whisper.lock");
        let held = lock(&path).unwrap();
        let tok = CancelToken::new();
        thread::scope(|s| {
            let waiter = s.spawn(|| ModelLock::acquire(Some(&path), &tok));
            thread::sleep(Duration::from_millis(200));
            assert!(!waiter.is_finished(), "it waits while the lock is held");
            tok.cancel();
            let r = waiter.join().unwrap();
            assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
        });
        drop(held);
        wait_until("the lock to be free after its holder", || is_free(&path));
    }

    /// Not a test by itself: the other process of the tests below.
    #[test]
    fn helper_process() {
        let Some(path) = std::env::var_os("CINECUT_TEST_LOCK").map(PathBuf::from) else {
            return;
        };
        let held = lock(&path).unwrap();
        let marker = path.with_extension("held");
        if std::env::var_os("CINECUT_TEST_LOCK_MODEL").is_some() {
            // The "model" itself says that it runs, then waits for the test (30 s at most).
            let script = r#": > "$0"; n=0; while [ ! -e "$1" ] && [ $n -lt 300 ]; do sleep 0.1; n=$((n+1)); done"#;
            let args = [
                "-c".into(),
                script.into(),
                marker.into(),
                path.with_extension("finish").into(),
            ];
            let sh = Path::new("/bin/sh");
            let none = CancelToken::new();
            let _ = process::run_holding(sh, &args, Limits::secs(60), &none, &held);
        } else {
            std::fs::write(marker, b"").unwrap();
        }
        thread::sleep(Duration::from_secs(30));
    }

    fn other_process(path: &Path, with_model: bool) -> Child {
        let mut cmd = Command::new(std::env::current_exe().expect("test program"));
        cmd.args(["--exact", "lock::tests::helper_process"])
            .env("CINECUT_TEST_LOCK", path)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if with_model {
            cmd.env("CINECUT_TEST_LOCK_MODEL", "1");
        }
        let child = cmd.spawn().expect("other process");
        wait_until("the other process to take the lock", || {
            path.with_extension("held").exists()
        });
        child
    }

    #[test]
    fn a_killed_process_releases_the_lock() {
        let dir = TempDir::new("lock-kill").unwrap();
        let path = dir.path().join("whisper.lock");
        let mut child = other_process(&path, false);
        assert!(!is_free(&path), "held by another process");
        child.kill().unwrap();
        child.wait().unwrap();
        let t0 = Instant::now();
        lock(&path).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_model_that_outlives_its_killed_parent_keeps_the_lock() {
        let dir = TempDir::new("lock-orphan").unwrap();
        let path = dir.path().join("whisper.lock");
        let mut child = other_process(&path, true);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!is_free(&path), "the model still runs");
        let holders = std::fs::read_to_string(&path).unwrap();
        assert!(
            holders.starts_with(&format!("cinecut {}\nmodel ", child.id())),
            "{holders}"
        );
        // A waiter gives up with a message that names the model.
        let r = ModelLock::wait(open(&path).unwrap(), &path, &CancelToken::new(), POLL * 4);
        let model = holders.trim().rsplit(' ').next().unwrap();
        let message = r.unwrap_err().to_string();
        assert!(
            message.contains(&format!(
                "whisper.cpp (pid {model}, started by cinecut pid {})",
                child.id()
            )),
            "{message}"
        );
        assert!(message.contains("stop it if so"), "{message}");
        std::fs::write(path.with_extension("finish"), b"").unwrap();
        wait_until("the model to finish", || is_free(&path));
    }

    #[test]
    fn the_file_names_the_holder_only_while_held() {
        let dir = TempDir::new("lock-note").unwrap();
        let path = dir.path().join("whisper.lock");
        std::fs::write(&path, "cinecut 1\nmodel 2\n").unwrap(); // left by a killed process
        let held = lock(&path).unwrap();
        let me = format!("cinecut {}\n", std::process::id());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), me);
        // The model reads nothing from it.
        let (sh, args) = (Path::new("/bin/sh"), ["-c".into(), "cat".into()]);
        let none = CancelToken::new();
        let (out, _) = process::run_holding(sh, &args, Limits::secs(10), &none, &held).unwrap();
        assert!(out.is_empty(), "{out:?}");
        drop(held);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        assert!(blocked_by("", &path).starts_with("an unknown process"));
    }

    #[test]
    fn one_place_for_every_process_of_the_user() {
        let dir = TempDir::new("lock-place").unwrap();
        let (home, temp) = (dir.path().join("home"), dir.path().join("temp"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        let (_, path) = open_shared(Some(home.clone()), &temp).unwrap();
        assert_eq!(path, home.join(".cache/cinecut/whisper.lock"));
        assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 0);

        // No usable home: a private directory under the temporary one.
        std::fs::write(dir.path().join("file"), b"").unwrap();
        for home in [None, Some("relative".into()), Some(dir.path().join("file"))] {
            let (_, path) = open_shared(home, &temp).unwrap();
            assert_eq!(path.parent().unwrap().parent().unwrap(), temp);
        }
        assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 1, "no leftovers");
        let too_many_open_files = Error::from_raw_os_error(24);
        assert!(!unusable(&too_many_open_files));
    }

    #[test]
    fn a_planted_fallback_is_refused() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let dir = TempDir::new("lock-planted").unwrap();
        let private = private_dir(dir.path()).unwrap();
        let mode = std::fs::metadata(&private).unwrap().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert_eq!(private_dir(dir.path()).unwrap(), private, "used again");

        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_dir(dir.path()).is_err(), "open to others");

        std::fs::remove_dir(&private).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&elsewhere, &private).unwrap();
        assert!(private_dir(dir.path()).is_err(), "a symlink");
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }
}
