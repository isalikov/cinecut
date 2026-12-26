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
    let mut child = Command::new(env!("CARGO_BIN_EXE_cinecut-core"))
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
    // Global options may come before the command.
    let root = dir.to_string_lossy().into_owned();
    assert_eq!(
        cinecut(&dir, &["--root", &root, "spec", "time"], None)
            .status
            .code(),
        Some(0)
    );
    let out = cinecut(&dir, &["--version"], None);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("cinecut-core {}", env!("CARGO_PKG_VERSION"))
    );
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

/// `inspect … transcript --verify` with a stub whisper.cpp.
#[cfg(unix)]
#[test]
fn verify_checks_a_line_of_speech() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("cli-verify");
    let (whisper, model) = common::whisper_stub(&dir);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_cinecut-core"))
            .args(args)
            .current_dir(&dir)
            .env("HOME", &dir)
            .env("CINECUT_CONFIG", "/dev/null")
            .env("CINECUT_CACHE", dir.join(".cache"))
            .env("CINECUT_WHISPER", &whisper)
            .env("CINECUT_WHISPER_MODEL", &model)
            .output()
            .unwrap()
    };
    std::fs::write(dir.join("a.cine"), "red = load(\"red.mp4\")").unwrap();
    let ev = run(&["eval", "a.cine", "--project", "p.cinecut"]);
    assert_eq!(ev.status.code(), Some(0));
    let line = ["--id", "red", "--from", "1s", "--to", "2.4s", "--verify"];
    let ok = run(&[&["inspect", "p.cinecut", "transcript", "--json"], &line[..]].concat());
    assert_eq!(ok.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(v["data"]["reading"], "we [? run 3 | walk 3] home");
    let no_range = run(&[
        &["inspect", "p.cinecut", "transcript"],
        &line[..2],
        &line[6..],
    ]
    .concat());
    assert_eq!(no_range.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&no_range.stdout).contains("needs both from= and to="));
    let wrong = run(&["lint", "p.cinecut", "--verify"]);
    assert_eq!(wrong.status.code(), Some(1));
    let help = run(&["--help"]);
    assert!(String::from_utf8_lossy(&help.stdout).contains("--verify"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `doctor` warns (but still succeeds) when FFmpeg is older than the supported minimum.
/// A wrapper script reports version 5.1.4 and forwards everything else to the real FFmpeg.
#[cfg(unix)]
#[test]
fn doctor_warns_below_minimum_ffmpeg() {
    use std::os::unix::fs::PermissionsExt;
    if !common::ffmpeg_available() {
        return;
    }
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("ffmpeg"))
        .find(|p| p.is_file())
        .unwrap();
    let dir = std::env::temp_dir().join(format!("cinecut-cli-doctor-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let run = |ffmpeg: Option<&std::path::Path>, json: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cinecut-core"));
        cmd.arg("doctor")
            .current_dir(&dir)
            .env("CINECUT_CACHE", dir.join(".cache"));
        if json {
            cmd.arg("--json");
        }
        match ffmpeg {
            Some(p) => cmd.env("CINECUT_FFMPEG", p),
            None => cmd.env_remove("CINECUT_FFMPEG"),
        };
        cmd.output().unwrap()
    };

    let current = run(None, true);
    assert_eq!(current.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&current.stdout).unwrap();
    // Cinecut's own version comes first, in the text and in the data.
    let version = env!("CARGO_PKG_VERSION");
    assert!(
        (v["text"].as_str().unwrap()).starts_with(&format!("cinecut-core {version}\n")),
        "{v}"
    );
    assert_eq!(v["data"]["version"], version, "{v}");
    assert!(!v["text"].as_str().unwrap().contains("WARN"), "{v}");
    assert_ne!(v["data"]["ffmpeg_version_ok"], false, "{v}");
    assert_eq!(v["data"]["ffmpeg_min"], "6.0");

    let fake = dir.join("ffmpeg-5.1");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"-version\" ]; then\n    \
             echo 'ffmpeg version 5.1.4 Copyright (c) 2000-2023 the FFmpeg developers'\n    \
             exit 0\n  fi\ndone\nexec '{}' \"$@\"\n",
            real.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = run(Some(&fake), false);
    let text = String::from_utf8_lossy(&old.stdout);
    assert_eq!(old.status.code(), Some(0), "{text}");
    assert!(
        text.contains("WARN ffmpeg 5.1.4 is older than the minimum supported 6.0"),
        "{text}"
    );
    assert!(text.contains("render: OK"), "{text}");
    let old_json = run(Some(&fake), true);
    let v: serde_json::Value = serde_json::from_slice(&old_json.stdout).unwrap();
    assert_eq!(v["data"]["ffmpeg_version_ok"], false);
    let _ = std::fs::remove_dir_all(&dir);
}
