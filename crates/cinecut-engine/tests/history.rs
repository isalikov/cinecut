//! Undo history and checkpoints are kept next to the project file: a new engine on the same
//! file (a restarted MCP server, another CLI run) can undo, redo and roll back; the stored
//! history stays under its size cap without leftover files; when the project file was changed
//! outside Cinecut only the checkpoints come back. No media needed.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::history::sidecar;
use cinecut_engine::{Config, Engine, EvalOpts};
use cinecut_media::CancelToken;
use std::path::{Path, PathBuf};

fn workdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cinecut-history-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn engine(dir: &Path, project: Option<&str>) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: project.map(|p| dir.join(p)),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

/// Change the project (a named value) and return its content id.
fn edit(e: &mut Engine, secs: u32) -> String {
    let r = e.eval(
        &format!("x = {secs}s"),
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    e.project().content_id()
}

fn tx(e: &mut Engine, action: &str, name: Option<&str>) -> String {
    let r = e.tx(action, name, None);
    assert!(r.ok, "{action}: {}", r.text);
    r.text
}

/// Sizes of the stored state files.
fn states(dir: &Path) -> Vec<u64> {
    std::fs::read_dir(sidecar(&dir.join("edit.cinecut")).join("states"))
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .collect()
}

#[test]
fn history_survives_a_restart() {
    let dir = workdir("restart");
    let mut e = engine(&dir, Some("edit.cinecut"));
    let s1 = edit(&mut e, 1);
    let s2 = edit(&mut e, 2);
    tx(&mut e, "checkpoint", Some("two"));
    let s3 = edit(&mut e, 3);
    let s4 = edit(&mut e, 4);
    tx(&mut e, "undo", None);
    assert_eq!(e.project().content_id(), s3);
    let status = tx(&mut e, "status", None);
    assert!(status.contains("undo=3 redo=1"), "{status}");
    assert!(status.contains("edit.cinecut.history"), "{status}");
    drop(e);

    let mut e = engine(&dir, Some("edit.cinecut"));
    assert_eq!(
        e.project().content_id(),
        s3,
        "the project file holds the current state"
    );
    let status = tx(&mut e, "status", None);
    assert!(
        status.contains("undo=3 redo=1") && status.contains("two@"),
        "{status}"
    );
    tx(&mut e, "redo", None);
    assert_eq!(e.project().content_id(), s4);
    for want in [&s3, &s2, &s1] {
        tx(&mut e, "undo", None);
        assert_eq!(e.project().content_id(), *want);
    }
    tx(&mut e, "rollback", Some("two"));
    assert_eq!(e.project().content_id(), s2);
    // Each state is stored once: the empty project and x = 1 (undo), x = 2 (the checkpoint,
    // also current). The rollback was a new change, so the redo states x = 3, 4 were removed.
    assert_eq!(states(&dir).len(), 3, "{:?}", states(&dir));

    // An unsaved project keeps its history in memory only.
    let mut m = engine(&dir, None);
    edit(&mut m, 9);
    assert!(tx(&mut m, "status", None).contains("history: in memory only"));
}

#[test]
fn stored_history_stays_under_its_cap() {
    let dir = workdir("cap");
    let mut e = engine(&dir, Some("edit.cinecut"));
    let first = edit(&mut e, 1);
    let one = states(&dir).iter().sum::<u64>();
    e.set_history_cap(one * 3 + one / 2);
    let mut ids = vec![first];
    for s in 2..=10 {
        ids.push(edit(&mut e, s));
    }
    let sizes = states(&dir);
    assert!(
        sizes.len() == 3 && sizes.iter().sum::<u64>() <= one * 3 + one / 2,
        "{sizes:?} (one state is {one} bytes)"
    );
    // The newest states are the ones kept, and nothing else is left in the directory.
    let mut e = engine(&dir, Some("edit.cinecut"));
    e.set_history_cap(one * 3 + one / 2);
    assert!(tx(&mut e, "status", None).contains("undo=3 redo=0"));
    for want in ids[6..9].iter().rev() {
        tx(&mut e, "undo", None);
        assert_eq!(e.project().content_id(), *want);
    }
    assert!(!e.tx("undo", None, None).ok);
}

#[test]
fn a_changed_project_file_keeps_only_checkpoints() {
    let dir = workdir("changed");
    let mut e = engine(&dir, Some("edit.cinecut"));
    let s1 = edit(&mut e, 1);
    tx(&mut e, "checkpoint", Some("one"));
    edit(&mut e, 2);
    drop(e);
    // Edited outside Cinecut.
    let file = dir.join("edit.cinecut");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        text.replace("\"name\": \"edit\"", "\"name\": \"renamed\""),
    )
    .unwrap();
    let mut e = engine(&dir, None);
    let r = e.tx("open", None, Some("edit.cinecut"));
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text
            .contains("history restored: undo 0 redo 0 checkpoints 1")
            && r.text.contains("undo/redo dropped"),
        "{}",
        r.text
    );
    assert_eq!(e.project().name, "renamed");
    tx(&mut e, "rollback", Some("one"));
    assert_eq!(e.project().content_id(), s1);
}
