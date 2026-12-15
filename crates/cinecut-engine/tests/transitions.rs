//! Dissolves against real FFmpeg: golden frames before, inside and after a dissolve, a blend
//! at its midpoint, exact frame counts (the timeline shortens by the overlap), a linear audio
//! crossfade, a hard cut next to a dissolve, and range renders that start or end inside one.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_core::Rate;
use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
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
