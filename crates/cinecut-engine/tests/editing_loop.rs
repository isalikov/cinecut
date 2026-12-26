//! End-to-end tests against real FFmpeg: import, perceive, edit, roll back, render, verify
//! frame-accurate content and audio, persist.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Time;
use serde_json::json;
use std::path::Path;

fn engine(dir: &Path, project: Option<&str>) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).expect("fs policy"),
        cache_dir: dir.join(".cache"),
        project: project.map(|p| dir.join(p)),
        base_dir: dir.to_path_buf(),
    })
    .expect("engine")
}

#[test]
fn frame_accurate_edit_render_and_audio() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("accurate");
    let mut e = engine(&dir, None);
    let c = CancelToken::new();
    let script = r#"
project("Accuracy", fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
r1 = red | trim(1s, 2s)
b1 = blue | trim(15f, 45f)
timeline(r1, b1)
"#;
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.contains("OK rev=1") && r.text.contains("+red") && r.text.contains("V1: 2 clips"),
        "{}",
        r.text
    );
    assert!(r.text.contains("preview: none"), "{}", r.text);

    let out = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("out.mp4".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(out.ok, "{}", out.text);
    assert_eq!(out.data["frames"], json!(60), "{}", out.text);
    assert!(out.text.contains("verified"));
    let file = dir.join("out.mp4");
    let backend = e.backend().unwrap().clone();
    // Golden frames: timeline frame k shows the expected source frame of the expected file.
    for (k, color, code) in [
        (0, "red", 30),
        (29, "red", 59),
        (30, "blue", 15),
        (59, "blue", 44),
    ] {
        let t = cinecut_model::Rate::fps(30).frames_to_time(k);
        let img = extract_frame(&backend, &file, t, 320, 180, &c).unwrap();
        assert_eq!(common::read_color(&img), color, "frame {k}");
        assert_eq!(common::read_framecode(&img), code, "frame {k}");
    }
    // Audio: first second is the 440 Hz source, second second the 880 Hz source.
    let a = common::decode_audio(&file, 0.1, 0.8);
    let b = common::decode_audio(&file, 1.1, 0.8);
    let (fa, fb) = (
        common::zero_cross_hz(&a, 48000),
        common::zero_cross_hz(&b, 48000),
    );
    assert!((fa - 440.0).abs() < 15.0, "first half {fa} Hz");
    assert!((fb - 880.0).abs() < 15.0, "second half {fb} Hz");
    assert!(
        e.tx("status", None, None)
            .text
            .contains("export: fresh (out.mp4)")
    );

    // Revise: the export becomes stale.
    let r = e.eval("b1 = blue | trim(2s, 3s)", &EvalOpts::default(), &c);
    assert!(r.ok && r.text.contains("diff: ~b1"), "{}", r.text);
    assert!(r.text.contains("export: stale (rev 1)"), "{}", r.text);
}

#[test]
fn invalid_edits_roll_back() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("rollback");
    let mut e = engine(&dir, None);
    let c = CancelToken::new();
    assert!(
        e.eval(
            "red = load(\"red.mp4\")\nr1 = red | trim(0, 2s)\ntimeline(r1)",
            &EvalOpts::default(),
            &c
        )
        .ok
    );
    let before = e.project().clone();
    // Out of the source range: rejected by the evaluator.
    let r = e.eval(
        "r2 = red | trim(1s, 9s)\ntimeline(r1, r2)",
        &EvalOpts::default(),
        &c,
    );
    assert!(
        !r.ok && r.text.contains("outside the source") && r.text.contains("rolled back: rev=1"),
        "{}",
        r.text
    );
    // A later statement fails: earlier statements in the same script are undone too.
    let r = e.eval(
        "r3 = red | trim(0, 1s)\nappend(r3)\nnope(1)",
        &EvalOpts::default(),
        &c,
    );
    assert!(
        !r.ok && r.text.contains("unknown function 'nope'"),
        "{}",
        r.text
    );
    // Strict validation: a fade longer than the clip.
    let r = e.eval("r1 = r1 | fade_in(5s)", &EvalOpts::default(), &c);
    assert!(!r.ok && r.text.contains("BAD_FADE"), "{}", r.text);
    // Paths outside the roots are refused.
    let r = e.eval("x = load(\"/etc/hosts.mp4\")", &EvalOpts::default(), &c);
    assert!(!r.ok, "{}", r.text);
    assert_eq!(*e.project(), before);
    assert_eq!(e.rev(), 1);
    // Undo/redo/checkpoints.
    assert!(e.tx("checkpoint", Some("one"), None).ok);
    assert!(
        e.eval("r1 = red | trim(0, 1s)", &EvalOpts::default(), &c)
            .ok
    );
    assert!(e.tx("undo", None, None).ok);
    assert_eq!(e.project().clips["r1"].src_out, Time::from_secs(2));
    assert!(e.tx("redo", None, None).ok);
    assert_eq!(e.project().clips["r1"].src_out, Time::from_secs(1));
    let r = e.tx("rollback", Some("one"), None);
    assert!(r.ok && r.text.contains("~r1"), "{}", r.text);
    assert_eq!(e.project().clips["r1"].src_out, Time::from_secs(2));
    // Refuses to overwrite source media.
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("red.mp4".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(
        !r.ok && r.text.contains("refusing to overwrite"),
        "{}",
        r.text
    );
}

#[test]
fn perception_sheets_shots_audio_and_timeline() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("perception");
    let mut e = engine(&dir, None);
    let c = CancelToken::new();
    assert!(
        e.eval(
            "reel = load(\"shots.mp4\")\npal = load(\"pal43.mp4\")",
            &EvalOpts::default(),
            &c
        )
        .ok
    );

    let r = e.watch(
        &WatchReq {
            target: "reel".into(),
            n: Some(8),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert_eq!(r.images.len(), 1);
    assert_eq!(&r.images[0].data[..2], &[0xFF, 0xD8], "JPEG");
    assert!(r.text.contains("#1 reel 00:00.500"), "{}", r.text);
    assert_eq!(r.data["frames"].as_array().unwrap().len(), 8);

    let r = e.watch(
        &WatchReq {
            target: "reel".into(),
            mode: Some("shots".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let frames = r.data["frames"].as_array().unwrap();
    let starts: Vec<&str> = frames
        .iter()
        .map(|f| f["shot_start"].as_str().unwrap())
        .collect();
    assert_eq!(
        starts,
        vec!["00:00.000", "00:02.000", "00:03.000", "00:05.000"],
        "{}",
        r.text
    );

    let info = e.inspect(
        &InspectReq {
            q: Some("asset".into()),
            id: Some("reel".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(
        info.text.contains("black: 00:02.000-00:03.000"),
        "{}",
        info.text
    );
    assert!(
        info.text.contains("frozen: 00:03.000-00:05.000"),
        "{}",
        info.text
    );

    let r = e.watch(
        &WatchReq {
            target: "reel".into(),
            mode: Some("audio".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.contains("silence (< -45 dBFS, >= 0.4s): 00:02.0"),
        "{}",
        r.text
    );

    let r = e.watch(
        &WatchReq {
            target: "pal".into(),
            mode: Some("frames".into()),
            times: Some(vec![json!("1.2s"), json!(2)]),
            size: Some(640),
            format: Some("png".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert_eq!(r.images.len(), 2);
    assert_eq!((r.images[0].width, r.images[0].height), (640, 480));
    assert_eq!(&r.images[0].data[1..4], b"PNG");
    assert!(r.text.contains("#1 pal 00:01.200"), "{}", r.text);

    // Semantic selection from the shot index, an analysis-aware lint, and the rendered timeline.
    let script = "project(fps=30, size=(320,180))\nbars = reel | shot(3)\nopen = reel | shot(1)\ntimeline(open, bars, pal | trim(0, 1s))";
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("FROZEN_FRAMES bars"), "{}", r.text);
    assert_eq!(e.project().clips["bars"].src_in, Time::from_secs(3));
    let r = e.watch(
        &WatchReq {
            target: "timeline".into(),
            mode: Some("shots".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("rendered a preview"), "{}", r.text);
    assert!(
        r.text.contains("| open@00:01.000") && r.text.contains("| bars@00:04.000"),
        "{}",
        r.text
    );
    assert!(e.tx("status", None, None).text.contains("preview: fresh"));
    let r = e.watch(
        &WatchReq {
            target: "timeline".into(),
            mode: Some("audio".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    // The pal43 clip has no audio: the rendered mix is silent from 4 s to 5 s.
    assert!(r.text.contains("00:04.000-00:05.000"), "{}", r.text);

    // Annotations persist and are searchable.
    assert!(e.eval("best = annotate(reel, 3s, 5s, \"color bars, static\", tags=[\"slate\"], evidence=[4s])", &EvalOpts::default(), &c).ok);
    let r = e.inspect(
        &InspectReq {
            q: Some("annotations".into()),
            tag: Some("slate".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(
        r.text
            .contains("best reel 00:03.000-00:05.000 \"color bars, static\""),
        "{}",
        r.text
    );
}

#[test]
fn project_persists_and_reopens() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("persist");
    let c = CancelToken::new();
    {
        let mut e = engine(&dir, Some("edit.cinecut"));
        assert!(e.eval("red = load(\"red.mp4\")\nr1 = red | trim(0.5s, 1.5s) | fade_out(0.2s)\ntimeline(r1, gap(500ms), red | trim(3s, 4s) | mute)", &EvalOpts::default(), &c).ok);
    }
    let text = std::fs::read_to_string(dir.join("edit.cinecut")).unwrap();
    assert!(text.contains("\"format\": \"cinecut-project\""));
    let mut e = engine(&dir, Some("edit.cinecut"));
    assert_eq!(e.project().main_track().items.len(), 3);
    let r = e.export(
        &ExportReq {
            kind: Some("preview".into()),
            out: Some("preview.mp4".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert_eq!(r.data["frames"], json!(75));
    assert_eq!(r.data["width"], json!(640));
    // Range render of the middle of the timeline.
    let r = e.export(
        &ExportReq {
            kind: Some("preview".into()),
            out: Some("range.mp4".into()),
            from: Some(json!("0.5s")),
            to: Some(json!("2s")),
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert_eq!(r.data["frames"], json!(45));
}
