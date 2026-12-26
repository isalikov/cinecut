//! Clip speed against real FFmpeg: a 2x clip shows every second source frame and a 0.5x clip
//! every source frame twice (read back through the frame code), their sound keeps its pitch
//! and level, a range that starts inside a sped clip — or inside a clip converted from 25 to
//! 30 fps — shows exactly the frames of the full render, music and overlays play at their
//! speed, and an out-of-range speed is rejected.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Rate;
use serde_json::json;
use std::path::Path;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("speed.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> String {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) {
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
}

/// (color, frame code) of output frame k.
fn code(e: &Engine, file: &Path, k: i64) -> (&'static str, u32) {
    let t = Rate::fps(30).frames_to_time(k);
    let img = extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap();
    (common::read_color(&img), common::read_framecode(&img))
}

/// Levels (dBFS) of 440 Hz (red), 880 Hz (blue) and 660 Hz (tone660) in `[from, from+dur)`.
fn tones(file: &Path, from: f64, dur: f64) -> [f64; 3] {
    let s = common::decode_audio(file, from, dur);
    [440.0, 880.0, 660.0].map(|f| common::tone_db(&s, 48_000, f))
}

fn full(db: f64) -> bool {
    (db + 18.1).abs() < 1.5
}

#[test]
fn speed_maps_frames_exactly_and_keeps_pitch() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("speed");
    let mut e = engine(&dir);

    // 1. Red source 1..3 s at 2x and blue 1..1.5 s at 0.5x: 30 frames each.
    let text = eval(
        &mut e,
        r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
fast = red | trim(1s, 3s) | speed(2)
slow = blue | trim(1s, 1.5s) | speed(0.5)
timeline(fast, slow)
"#,
    );
    assert!(
        text.contains("V1: fast[00:00.000+30f 2x] slow[00:01.000+30f 0.5x]"),
        "{text}"
    );
    assert!(text.contains("lint: clean"), "{text}");
    export(&mut e, "speed.mp4", None);
    let out = dir.join("speed.mp4");
    for (k, want) in [
        (0, ("red", 30)),
        (1, ("red", 32)),
        (29, ("red", 88)),
        (30, ("blue", 30)),
        (31, ("blue", 30)),
        (32, ("blue", 31)),
        (59, ("blue", 44)),
    ] {
        assert_eq!(code(&e, &out, k), want, "output frame {k}");
    }
    let [a, b, _] = tones(&out, 0.2, 0.6);
    assert!(
        full(a) && b < -50.0,
        "2x part: 440 Hz {a:.1}, 880 Hz {b:.1}"
    );
    let [a, b, _] = tones(&out, 1.2, 0.6);
    assert!(
        full(b) && a < -50.0,
        "0.5x part: 440 Hz {a:.1}, 880 Hz {b:.1}"
    );

    // A range starting on an odd frame inside the 0.5x clip shows the full render's frames.
    export(&mut e, "range.mp4", Some(("35f", "45f")));
    let range = dir.join("range.mp4");
    for k in 0..10 {
        assert_eq!(
            code(&e, &range, k),
            code(&e, &out, 35 + k),
            "range frame {k} = timeline frame {}",
            35 + k
        );
    }

    // 2. A 25 fps source in the 30 fps timeline: a range starting inside it matches too.
    eval(
        &mut e,
        "r25 = load(\"red25.mp4\")\ntimeline(r25 | trim(1s, 3s))",
    );
    export(&mut e, "r25.mp4", None);
    export(&mut e, "r25_range.mp4", Some(("3f", "11f")));
    let (whole, part) = (dir.join("r25.mp4"), dir.join("r25_range.mp4"));
    for k in 0..8 {
        assert_eq!(
            code(&e, &part, k),
            code(&e, &whole, 3 + k),
            "25 fps range frame {k}"
        );
    }

    // 3. Music and an overlay at speed: tone660 0..1.5 s at 1.5x lasts 1 s on A2; blue 0..1 s
    //    at 2x covers frames 0..15 on V2, showing every second source frame with its sound.
    let text = eval(
        &mut e,
        r#"
timeline(fast, slow)
tone = load("tone660.m4a")
bed = music(tone | trim(0, 1.5s) | speed(1.5), volume=0db)
pip = place(blue | trim(0, 1s) | speed(2), at=0s)
"#,
    );
    assert!(
        text.contains("A2: bed[00:00.000+1s +0.0dB, 1.5x]"),
        "{text}"
    );
    assert!(
        text.contains("V2: pip[00:00.000+15f full frame, 2x]"),
        "{text}"
    );
    export(&mut e, "mix.mp4", None);
    let mix = dir.join("mix.mp4");
    for (k, want) in [
        (0, ("blue", 0)),
        (7, ("blue", 14)),
        (14, ("blue", 28)),
        (15, ("red", 60)),
    ] {
        assert_eq!(code(&e, &mix, k), want, "mix frame {k}");
    }
    let [a, b, c] = tones(&mix, 0.1, 0.35);
    assert!(
        full(a) && full(b) && full(c),
        "V1, V2 and A2 at their pitch: 440 {a:.1}, 880 {b:.1}, 660 {c:.1}"
    );
    let [_, _, c] = tones(&mix, 1.2, 0.6);
    assert!(c < -50.0, "the 1 s bed has ended: 660 Hz {c:.1}");
    // A range starting inside the sped overlay decodes it from its start.
    export(&mut e, "mix_range.mp4", Some(("5f", "15f")));
    assert_eq!(code(&e, &dir.join("mix_range.mp4"), 0), ("blue", 10));

    // 4. Speeds outside 0.1..10 are rejected.
    let r = e.eval(
        "append(red | trim(0, 1s) | speed(20))",
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(
        !r.ok && r.text.contains("BAD_SPEED") && r.text.contains("rolled back"),
        "{}",
        r.text
    );
}
