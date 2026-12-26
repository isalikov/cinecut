//! Eased keyframes against real FFmpeg: volume levels at known times on `ease`, `hold`,
//! `ease_out` curves (also after a split inside an eased key), and an overlay moving with
//! `ease_in`.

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
use std::path::Path;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn export(e: &mut Engine, out: &str) {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
}

/// Level (dBFS) of the 440 Hz tone in 60 ms around `at` s.
fn level(file: &Path, at: f64) -> f64 {
    common::tone_db(&common::decode_audio(file, at - 0.03, 0.06), 48_000, 440.0)
}

fn near(got: f64, want: f64, what: &str) {
    assert!(
        (got - want).abs() <= 0.7,
        "{what}: {got:.2} dB, want {want:.2}"
    );
}

#[test]
fn eased_volume_keys_measure_on_their_curves() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("easing-volume");
    let c = CancelToken::new();
    let mut e = engine(&dir);
    // The tone is at -18.1 dBFS; keys add their gain.
    let r = e.eval(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\na = red | trim(0, 4s) | volume(keys=[(0s, -40db, \"ease\"), (2s, 0db, \"hold\"), (3s, -10db)])\ntimeline(a)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "eased.mp4");
    let f = dir.join("eased.mp4");
    // smoothstep(1/4) = 0.15625: -40 + 40 * 0.15625 = -33.75 dB (linear would be -30).
    near(level(&f, 0.5), -18.1 - 33.75, "ease at a quarter");
    near(level(&f, 1.0), -18.1 - 20.0, "ease at half");
    near(level(&f, 1.5), -18.1 - 6.25, "ease at three quarters");
    near(level(&f, 2.5), -18.1, "hold keeps 0 dB until the next key");
    near(level(&f, 3.5), -18.1 - 10.0, "after the last key");
    // A split inside the eased key keeps the curve on both sides.
    let r = e.eval("split(a, at=0.7s)", &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    export(&mut e, "split.mp4");
    let f = dir.join("split.mp4");
    near(level(&f, 0.5), -18.1 - 33.75, "split: before the cut");
    near(level(&f, 1.0), -18.1 - 20.0, "split: after the cut");
    near(level(&f, 1.5), -18.1 - 6.25, "split: later");
}

#[test]
fn overlays_move_on_eased_keys() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("easing-overlay");
    let c = CancelToken::new();
    let mut e = engine(&dir);
    let r = e.eval(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\ntimeline(red | trim(0, 3s))\npip = place(blue | trim(0, 3s) | transform(scale=0.3, pos=[(0s, (0.25, 0.75)), (2s, (0.75, 0.75))], ease=\"ease_in\"), at=0s, track=\"V2\")",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "moving.mp4");
    let f = dir.join("moving.mp4");
    // Centre of the blue pixels on a row through the overlay's solid half.
    let centre = |k: i64| -> f64 {
        let t = Rate::fps(30).frames_to_time(k);
        let img =
            extract_frame(e.backend().unwrap(), &f, t, 320, 180, &CancelToken::new()).unwrap();
        let xs: Vec<u32> = (0..img.w)
            .filter(|&x| {
                let [r, _, b] = img.get(x, 150);
                b > 180 && r < 80
            })
            .collect();
        assert!(!xs.is_empty(), "no overlay on frame {k}");
        (xs[0] + xs[xs.len() - 1]) as f64 / 2.0 / img.w as f64
    };
    // ease_in: at half the time the overlay has gone a quarter of the way (linear: half).
    let mid = centre(30);
    assert!((mid - 0.375).abs() < 0.02, "frame 30: centre {mid:.3}");
    assert!((centre(0) - 0.25).abs() < 0.02);
    assert!((centre(75) - 0.75).abs() < 0.02);
}
