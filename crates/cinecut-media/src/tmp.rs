//! Temporary working directories, removed on drop.
//!
//! A directory beside an output holds a file its process keeps locked while it lives; the next
//! one beside the same output removes those whose lock it can take (their owner died, say killed
//! in a render), and those without a lock file (where the file system has no locks) a day after
//! their last change.

use crate::error::MediaError;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The lock file of a directory beside an output.
const LOCK: &str = "lock";
/// A directory beside an output without a lock file is left this long after its last change.
const UNLOCKED_FOR: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) struct TempDir {
    path: PathBuf,
    /// Held while the directory is in use (`beside`).
    lock: Option<File>,
}

impl TempDir {
    pub(crate) fn new(prefix: &str) -> Result<TempDir, MediaError> {
        let dir = std::env::temp_dir().join(format!(
            "cinecut-{prefix}-{}-{}",
            std::process::id(),
            stamp()
        ));
        std::fs::create_dir_all(&dir)
            .map_err(|e| MediaError::Io(format!("cannot create '{}': {e}", dir.display())))?;
        Ok(TempDir {
            path: dir,
            lock: None,
        })
    }

    /// A hidden directory next to `out` (on its file system, where the final file will go),
    /// `.<file name>.<pid>-<stamp>.<what>`, locked while it lives where the file system has
    /// locks. Directories of that pattern left beside `out` by processes that died are removed
    /// first. Only a directory that cannot be created is an error.
    pub(crate) fn beside(out: &Path, what: &str) -> Result<TempDir, MediaError> {
        Self::beside_locked_by(out, what, |f| f.try_lock().map_err(std::io::Error::from))
    }

    /// `beside`, locking the lock file with `lock`.
    fn beside_locked_by(
        out: &Path,
        what: &str,
        lock: impl FnOnce(&File) -> std::io::Result<()>,
    ) -> Result<TempDir, MediaError> {
        let name = out
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "render".into());
        let parent = match out.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        sweep(parent, &name, what);
        let dir = out.with_file_name(format!(".{name}.{}-{}.{what}", std::process::id(), stamp()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| MediaError::Io(format!("cannot create '{}': {e}", dir.display())))?;
        let lock = take_lock(&dir, lock);
        Ok(TempDir { path: dir, lock })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Released first: Windows removes no folder with an open file in it.
        drop(self.lock.take());
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The lock file of `dir`: created as `lock.new`, locked by `lock` and then renamed, so that no
/// one ever sees it unlocked while its owner lives. `None` where any of that fails (a file system
/// without locks: network shares, some external or virtual drives), and nothing of it is left:
/// the clean-up is a courtesy and never fails a render.
fn take_lock(dir: &Path, lock: impl FnOnce(&File) -> std::io::Result<()>) -> Option<File> {
    let fresh = dir.join(format!("{LOCK}.new"));
    let file = match File::create_new(&fresh) {
        Ok(f) => f,
        Err(_) => {
            let _ = std::fs::remove_file(&fresh);
            return None;
        }
    };
    match lock(&file).and_then(|()| std::fs::rename(&fresh, dir.join(LOCK))) {
        Ok(()) => Some(file),
        Err(_) => {
            // Closed first: Windows removes no open file.
            drop(file);
            let _ = std::fs::remove_file(&fresh);
            None
        }
    }
}

fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Whether `entry` is named `.<name>.<pid>-<stamp>.<what>` (digits only in pid and stamp).
fn left_by_a_render(entry: &str, name: &str, what: &str) -> bool {
    let middle = entry
        .strip_prefix('.')
        .and_then(|e| e.strip_prefix(name))
        .and_then(|e| e.strip_prefix('.'))
        .and_then(|e| e.strip_suffix(what))
        .and_then(|e| e.strip_suffix('.'));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    middle
        .and_then(|m| m.split_once('-'))
        .is_some_and(|(pid, stamp)| digits(pid) && digits(stamp))
}

/// Remove the directories beside an output named `name` that renders (`what`) left behind:
/// those whose lock can be taken, and those without a lock file whose last change is older than
/// `UNLOCKED_FOR`. A render still using one without a lock changes its date with every file it
/// creates there (each part, each painted picture), so only an idle day counts. Links, files and
/// every other name are left alone; failures are ignored.
fn sweep(parent: &Path, name: &str, what: &str) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(file_name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !left_by_a_render(&file_name, name, what) {
            continue;
        }
        let dir = entry.path();
        // Not followed: a link (or junction) is not a directory here.
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        let lock = dir.join(LOCK);
        let gone = match std::fs::symlink_metadata(&lock) {
            Ok(m) if m.file_type().is_file() => match File::open(&lock) {
                // Released before the removal (Windows).
                Ok(f) => match f.try_lock() {
                    Ok(()) => true,
                    Err(TryLockError::WouldBlock | TryLockError::Error(_)) => false,
                },
                Err(_) => false,
            },
            Ok(_) => false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => meta
                .modified()
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_some_and(|age| age > UNLOCKED_FOR),
            Err(_) => false,
        };
        if gone {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    /// A fresh folder for one test, with `out.mp4` as the output named there.
    fn place(tag: &str) -> (TempDir, PathBuf) {
        let dir = TempDir::new(&format!("tmp-{tag}")).unwrap();
        let out = dir.path().join("out.mp4");
        (dir, out)
    }

    /// A folder as a render leaves it: `lock` unlocked (its owner is gone), and a file.
    fn left(parent: &Path, name: &str, with_lock: bool) -> PathBuf {
        let d = parent.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("part0.mp4"), b"data").unwrap();
        if with_lock {
            std::fs::write(d.join(LOCK), b"").unwrap();
        }
        d
    }

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let t0 = Instant::now();
        while !ok() {
            assert!(t0.elapsed() < Duration::from_secs(30), "waited for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn names_of_folders_renders_leave() {
        let ok = |e: &str| left_by_a_render(e, "out.mp4", "parts");
        assert!(ok(".out.mp4.123-456.parts"));
        assert!(ok(".out.mp4.1-2.parts"));
        for other in [
            "out.mp4.123-456.parts",
            ".out.mp4.123-456.parts.bak",
            ".out.mp4.123-456.looks",
            ".other.mp4.123-456.parts",
            ".x.out.mp4.123-456.parts",
            ".out.mp4.-456.parts",
            ".out.mp4.123-.parts",
            ".out.mp4.12a-456.parts",
            ".out.mp4.123_456.parts",
            ".out.mp4.123-456-7.parts",
            ".out.mp4..parts",
            ".out.mp4.parts",
        ] {
            assert!(!ok(other), "{other}");
        }
        // Dots in the output's name.
        assert!(left_by_a_render(".a.b.mp4.9-9.parts", "a.b.mp4", "parts"));
    }

    #[test]
    fn a_folder_of_a_dead_render_goes_and_others_stay() {
        let (dir, out) = place("sweep");
        let p = dir.path();
        let dead = left(p, ".out.mp4.123-456.parts", true);
        let other_output = left(p, ".other.mp4.123-456.parts", true);
        let other_kind = left(p, ".out.mp4.123-456.looks", true);
        let fresh_unlocked = left(p, ".out.mp4.123-457.parts", false);
        let similar = [
            left(p, "out.mp4.123-458.parts", true),
            left(p, ".out.mp4.123-459.parts.bak", true),
            left(p, ".out.mp4.12a-460.parts", true),
        ];
        std::fs::write(p.join(".out.mp4.123-461.parts"), b"a file of the user").unwrap();
        let mine = TempDir::beside(&out, "parts").unwrap();
        assert!(!dead.exists(), "the folder of a dead render goes");
        for kept in [&other_output, &other_kind, &fresh_unlocked]
            .into_iter()
            .chain(&similar)
        {
            assert!(kept.join("part0.mp4").exists(), "{} stays", kept.display());
        }
        assert!(p.join(".out.mp4.123-461.parts").is_file());
        assert!(mine.path().join(LOCK).is_file());
        assert!(!mine.path().join("lock.new").exists());
        let path = mine.path().to_path_buf();
        drop(mine);
        assert!(!path.exists(), "removed on drop");
    }

    #[test]
    fn a_folder_in_use_stays() {
        let (dir, out) = place("live");
        // Another render of the same output in this process: its lock is held by another open
        // file.
        let first = TempDir::beside(&out, "parts").unwrap();
        let second = TempDir::beside(&out, "parts").unwrap();
        assert!(first.path().join(LOCK).is_file(), "a live folder stays");
        assert_ne!(first.path(), second.path());
        drop(second);
        assert!(first.path().exists());
        drop(first);
        let rest: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert!(rest.is_empty(), "{rest:?}");
    }

    #[test]
    fn a_folder_that_cannot_be_locked_is_used_without_a_lock() {
        let (_dir, out) = place("no-locks");
        let no_locks = |_: &File| {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no locks on this file system",
            ))
        };
        let made = TempDir::beside_locked_by(&out, "parts", no_locks).unwrap();
        assert!(made.path().is_dir());
        assert!(made.lock.is_none());
        assert!(!made.path().join(LOCK).exists());
        assert!(!made.path().join("lock.new").exists());
        // The next render beside the same output leaves it: it is not a day old.
        drop(TempDir::beside(&out, "parts").unwrap());
        assert!(made.path().is_dir());
        let path = made.path().to_path_buf();
        drop(made);
        assert!(!path.exists(), "removed on drop");
    }

    #[cfg(unix)]
    #[test]
    fn an_old_folder_without_a_lock_goes_and_links_stay() {
        let (dir, out) = place("old");
        let p = dir.path();
        let old = left(p, ".out.mp4.1-2.parts", false);
        let day_ago = SystemTime::now() - UNLOCKED_FOR - Duration::from_secs(60);
        File::open(&old).unwrap().set_modified(day_ago).unwrap();
        // A link with the pattern's name, to a folder whose lock is free: left alone, and so
        // is what it points to.
        let target = left(p, "target", true);
        std::os::unix::fs::symlink(&target, p.join(".out.mp4.1-3.parts")).unwrap();
        // A folder whose lock file is a link: left alone.
        let linked = left(p, ".out.mp4.1-4.parts", false);
        std::os::unix::fs::symlink(target.join(LOCK), linked.join(LOCK)).unwrap();
        let _mine = TempDir::beside(&out, "parts").unwrap();
        assert!(!old.exists(), "a day without a lock file");
        assert!(p.join(".out.mp4.1-3.parts").is_symlink());
        assert!(target.join("part0.mp4").exists());
        assert!(linked.join("part0.mp4").exists());
    }

    /// Run by `a_folder_of_a_killed_process_goes`: makes a folder beside the output named in
    /// `CINECUT_TEST_BESIDE`, says so, and waits (30 s at most).
    #[test]
    fn helper_beside() {
        let Some(out) = std::env::var_os("CINECUT_TEST_BESIDE") else {
            return;
        };
        let out = PathBuf::from(out);
        let dir = TempDir::beside(&out, "parts").unwrap();
        let note = out.with_extension("note");
        std::fs::write(&note, dir.path().as_os_str().as_encoded_bytes()).unwrap();
        std::fs::rename(&note, out.with_extension("held")).unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn a_folder_of_a_killed_process_goes() {
        let (_dir, out) = place("killed");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tmp::tests::helper_beside"])
            .env("CINECUT_TEST_BESIDE", &out)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let held = out.with_extension("held");
        wait_until("the other process's folder", || held.exists());
        let theirs = PathBuf::from(std::fs::read_to_string(&held).unwrap());
        assert!(theirs.join(LOCK).is_file());
        drop(TempDir::beside(&out, "parts").unwrap());
        assert!(theirs.exists(), "the folder of a live process stays");
        child.kill().unwrap();
        child.wait().unwrap();
        // Swept again until it goes: a process started meanwhile by another test may share
        // its lock file for a moment.
        wait_until("the folder of a killed process to go", || {
            drop(TempDir::beside(&out, "parts").unwrap());
            !theirs.exists()
        });
    }
}
