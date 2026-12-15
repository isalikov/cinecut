//! CLI behaviour: exit codes, JSON output, stdin, working-directory-relative paths.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

#[path = "../../cinecut-engine/tests/common/mod.rs"]
mod common;

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn cinecut(dir: &std::path::Path, args: &[&str], stdin: Option<&str>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cinecut"))
        .args(args)
        .current_dir(dir)
        .env("CINECUT_CACHE", dir.join(".cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(s) = stdin {
        child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    } else {
        drop(child.stdin.take());
    }
    child.wait_with_output().unwrap()
}

#[test]
fn usage_and_spec_exit_codes() {
    let dir = std::env::temp_dir();
    assert_eq!(cinecut(&dir, &["spec"], None).status.code(), Some(0));
    assert_eq!(
        cinecut(&dir, &["spec", "time"], None).status.code(),
        Some(0)
    );
    assert_eq!(
        cinecut(&dir, &["spec", "nope"], None).status.code(),
        Some(2)
    );
    assert_eq!(cinecut(&dir, &["frobnicate"], None).status.code(), Some(2));
    assert_eq!(
        cinecut(&dir, &["eval", "--bogus"], None).status.code(),
        Some(2)
    );
    let out = cinecut(&dir, &["--version"], None);
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("cinecut 0.1"));
}

#[test]
fn eval_from_stdin_with_json_and_invalid_exit_3() {
    let dir = std::env::temp_dir().join(format!("cinecut-cli-eval-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ok = cinecut(
        &dir,
        &["eval", "-", "--json"],
        Some("project(\"X\", fps=25)\nt0 = 2s"),
    );
    assert_eq!(
        ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(v["ok"], true);
    assert!(v["text"].as_str().unwrap().contains("+$t0"));
    let bad = cinecut(&dir, &["eval", "-"], Some("x = trim("));
    assert_eq!(bad.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&bad.stdout).contains("line 1:"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn init_eval_export_with_relative_paths() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("cli-rel");
    std::fs::create_dir_all(dir.join("proj")).unwrap();
    for f in ["red.mp4", "blue.mp4"] {
        std::fs::rename(dir.join(f), dir.join("proj").join(f)).unwrap();
    }
    let init = cinecut(
        &dir,
        &[
            "init",
            "proj/edit.cinecut",
            "--fps",
            "30",
            "--size",
            "320x180",
        ],
        None,
    );
    assert_eq!(
        init.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let script = "red = load(\"red.mp4\")\nc = red | trim(0, 1s)\ntimeline(c, gap(250ms))";
    let ev = cinecut(
        &dir,
        &["eval", "-", "--project", "proj/edit.cinecut"],
        Some(script),
    );
    assert_eq!(
        ev.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&ev.stdout),
        String::from_utf8_lossy(&ev.stderr)
    );
    // --out is relative to the working directory, not to the project directory.
    let ex = cinecut(
        &dir,
        &["export", "proj/edit.cinecut", "--out", "out.mp4"],
        None,
    );
    assert_eq!(
        ex.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&ex.stdout),
        String::from_utf8_lossy(&ex.stderr)
    );
    assert!(dir.join("out.mp4").is_file());
    // Outside the root: refused.
    let esc = cinecut(
        &dir,
        &[
            "export",
            "proj/edit.cinecut",
            "--out",
            "/tmp/cinecut-escape.mp4",
        ],
        None,
    );
    assert_eq!(esc.status.code(), Some(1));
    assert!(!std::path::Path::new("/tmp/cinecut-escape.mp4").exists());
    let lint = cinecut(&dir, &["lint", "proj/edit.cinecut"], None);
    assert_eq!(lint.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&lint.stdout).contains("GAP"));
}
