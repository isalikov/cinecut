//! Dissolves against real FFmpeg: golden frames before, inside and after a dissolve, a blend
//! at its midpoint, exact frame counts (the timeline shortens by the overlap), a linear audio
//! crossfade, a hard cut next to a dissolve, and range renders that start or end inside one.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Rate;
use serde_json::json;
use std::path::Path;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).expect("fs policy"),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .expect("engine")
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) -> serde_json::Value {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.data
}

/// RGB of the solid bottom half of output frame `k`.
fn bottom(e: &Engine, file: &Path, k: i64) -> cinecut_perception::Image {
    let t = Rate::fps(30).frames_to_time(k);
    extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap()
}

fn is_blend(img: &cinecut_perception::Image) -> bool {
    let [r, _, b] = img.get(img.w / 2, img.h * 3 / 4);
    (80..=180).contains(&r) && (80..=180).contains(&b)
}

fn db(file: &Path, at: f64, freq: f64) -> f64 {
    common::tone_db(&common::decode_audio(file, at, 0.2), 48000, freq)
}

#[test]
fn dissolve_blends_picture_and_sound() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("dissolve");
    let c = CancelToken::new();
    let mut e = engine(&dir);
    // r1 [0,30) and b1 overlap by 15 frames; r2 follows b1 with a hard cut.
    let script = r#"
project("Dissolve", fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
r1 = red | trim(0, 1s)
b1 = blue | trim(0, 1s)
r2 = red | trim(2s, 3s)
timeline(r1, dissolve(15f), b1, r2)
"#;
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text
            .contains("(75f @30fps 320x180) V1: 3 clips, 1 dissolve"),
        "{}",
        r.text
    );
    assert!(
        r.text
            .contains("V1: r1[00:00.000+30f] dissolve[15f] b1[00:00.500+30f] r2[00:01.500+30f]"),
        "{}",
        r.text
    );
    let info = e.inspect(
        &InspectReq {
            q: Some("timeline".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(
        info.text
            .contains("2. dissolve T 00:00.500-00:01.000 (15f) r1 -> b1"),
        "{}",
        info.text
    );

    let data = export(&mut e, "out.mp4", None);
    assert_eq!(
        data["frames"],
        json!(75),
        "sum 90 minus the 15-frame overlap"
    );
    let out = dir.join("out.mp4");
    for (k, color, code) in [
        (0, "red", 0),
        (14, "red", 14),
        (30, "blue", 15),
        (44, "blue", 29),
        (45, "red", 60),
        (74, "red", 89),
    ] {
        let img = bottom(&e, &out, k);
        assert_eq!(common::read_color(&img), color, "frame {k}");
        assert_eq!(common::read_framecode(&img), code, "frame {k}");
    }
    assert!(is_blend(&bottom(&e, &out, 22)), "midpoint is a blend");

    // Sound: a linear crossfade, both tones 6 dB down in the middle of the overlap.
    let reference = db(&dir.join("red.mp4"), 0.1, 440.0);
    let near = |got: f64, want: f64, what: &str| {
        assert!(
            (got - want).abs() <= 1.0,
            "{what}: {got:.2} dB, want {want:.2}"
        );
    };
    near(db(&out, 0.1, 440.0), reference, "440 Hz before");
    assert!(db(&out, 0.1, 880.0) < reference - 40.0);
    near(
        db(&out, 0.65, 440.0),
        reference - 6.02,
        "440 Hz mid-dissolve",
    );
    near(
        db(&out, 0.65, 880.0),
        reference - 6.02,
        "880 Hz mid-dissolve",
    );
    near(db(&out, 1.1, 880.0), reference, "880 Hz after");
    assert!(db(&out, 1.1, 440.0) < reference - 40.0);
    near(db(&out, 1.7, 440.0), reference, "440 Hz after the hard cut");

    // A range starting inside the dissolve continues it (progress 0.2 at its first frame).
    let data = export(&mut e, "in.mp4", Some(("0.6s", "1.2s")));
    assert_eq!(data["frames"], json!(18));
    let range = dir.join("in.mp4");
    let first = bottom(&e, &range, 0);
    let [r0, _, b0] = first.get(first.w / 2, first.h * 3 / 4);
    assert!(
        r0 > 150 && (25..=90).contains(&b0),
        "first frame of the range is 80% red: {r0} {b0}"
    );
    let img = bottom(&e, &range, 12);
    assert_eq!(
        (common::read_color(&img), common::read_framecode(&img)),
        ("blue", 15)
    );
    // A range ending inside the dissolve.
    let data = export(&mut e, "end.mp4", Some(("0.2s", "0.8s")));
    assert_eq!(data["frames"], json!(18));
    let range = dir.join("end.mp4");
    let img = bottom(&e, &range, 0);
    assert_eq!(
        (common::read_color(&img), common::read_framecode(&img)),
        ("red", 6)
    );
    assert!(is_blend(&bottom(&e, &range, 16)), "timeline frame 22");
}

/// Bottom-half RGB at a horizontal (`x`) and vertical (`y`) fraction of output frame `k`.
fn at(e: &Engine, file: &Path, k: i64, x: f64, y: f64) -> [u8; 3] {
    let img = bottom(e, file, k);
    img.get((img.w as f64 * x) as u32, (img.h as f64 * y) as u32)
}

fn named(rgb: [u8; 3]) -> &'static str {
    match rgb {
        [r, g, b] if r < 40 && g < 40 && b < 40 => "black",
        [r, g, b] if r > 215 && g > 215 && b > 215 => "white",
        [r, _, b] if r > 180 && b < 70 => "red",
        [r, _, b] if b > 180 && r < 70 => "blue",
        _ => "mixed",
    }
}

#[test]
fn dips_wipes_and_slides_draw_their_frames() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("transition-kinds");
    let c = CancelToken::new();
    let mut e = engine(&dir);
    let base = "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\nr = red | trim(0, 1s)\nb = blue | trim(0, 1s)\n";
    // r [0,30) overlaps b by 16 frames from frame 14: frame 18 is a quarter in, 22 the middle.
    // The fixtures' bottom halves are solid; a slide shows the incoming clip's bottom half at
    // the top of the frame early on.
    for (call, name, checks) in [
        (
            "dip(16f)",
            "dip_black",
            vec![
                (18, 0.5, 0.75, "mixed"),
                (21, 0.5, 0.75, "black"),
                (26, 0.5, 0.75, "mixed"),
                (29, 0.5, 0.75, "blue"),
            ],
        ),
        (
            "dip(16f, color=\"white\")",
            "dip_white",
            vec![(21, 0.5, 0.75, "white")],
        ),
        (
            "wipe(16f)",
            "wipe_left",
            vec![(22, 0.2, 0.75, "red"), (22, 0.8, 0.75, "blue")],
        ),
        (
            "wipe(16f, dir=\"right\")",
            "wipe_right",
            vec![(22, 0.2, 0.75, "blue"), (22, 0.8, 0.75, "red")],
        ),
        (
            "wipe(16f, dir=\"up\")",
            "wipe_up",
            vec![(18, 0.5, 0.6, "red"), (18, 0.5, 0.92, "blue")],
        ),
        (
            "slide(16f)",
            "slide_left",
            vec![(22, 0.2, 0.75, "red"), (22, 0.8, 0.75, "blue")],
        ),
        (
            "slide(16f, dir=\"down\")",
            "slide_down",
            vec![(18, 0.5, 0.1, "blue"), (18, 0.5, 0.92, "red")],
        ),
    ] {
        let r = e.eval(
            &format!("{base}timeline(r, {call}, b)"),
            &EvalOpts::default(),
            &c,
        );
        assert!(r.ok, "{call}: {}", r.text);
        assert!(
            r.text.contains(&format!("{name}[16f]")),
            "{call}: {}",
            r.text
        );
        let out = format!("{name}.mp4");
        let data = export(&mut e, &out, None);
        assert_eq!(data["frames"], 44, "{call}: {data}");
        let file = dir.join(&out);
        // Untouched before and after.
        assert_eq!(named(at(&e, &file, 10, 0.5, 0.75)), "red", "{call}");
        assert_eq!(named(at(&e, &file, 35, 0.5, 0.75)), "blue", "{call}");
        for (k, x, y, want) in checks {
            let got = at(&e, &file, k, x, y);
            assert_eq!(named(got), want, "{call}: frame {k} at ({x},{y}) = {got:?}");
        }
    }
    let bad = e.eval(
        &format!("{base}timeline(r, wipe(16f, dir=\"sideways\"), b)"),
        &EvalOpts::default(),
        &c,
    );
    assert!(
        !bad.ok && bad.text.contains("left, right, up, down"),
        "{}",
        bad.text
    );
}
