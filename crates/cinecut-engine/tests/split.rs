//! Splitting against real FFmpeg: cutting a sped clip with fades and a volume ramp, and an
//! overlay with keyed scale, changes nothing in the render — the frame codes, the picture in
//! picture and the sound levels match the unsplit render at every checked point (the two
//! time-stretched halves of the sound meet with a phase jump: within 1 dB at the cut).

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
use cinecut_perception::Image;
use std::path::Path;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("split.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> String {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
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

fn frame(e: &Engine, file: &Path, k: i64) -> Image {
    let t = Rate::fps(30).frames_to_time(k);
    extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap()
}

fn level(file: &Path, from: f64) -> f64 {
    common::tone_db(&common::decode_audio(file, from, 0.04), 48_000, 440.0)
}

#[test]
fn split_changes_nothing_in_the_render() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("split");
    let mut e = engine(&dir);
    // 3 s of red at 1.5x = 60 frames, faded at both ends, a -20 -> 0 dB ramp over 2 s; a
    // growing picture in picture from 0.2 s.
    eval(
        &mut e,
        r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
c = red | trim(0.5s, 3.5s) | speed(1.5) | fade_in(0.3s) | fade_out(0.3s) | volume(keys=[(0s, -20db), (2s, 0db)])
timeline(c)
pip = place(blue | trim(0, 1.5s) | transform(scale=[(0s, 0.3), (1s, 0.6)], pos=(0.7, 0.7)) | mute, at=0.2s)
"#,
    );
    export(&mut e, "whole.mp4");
    let text = eval(&mut e, "split(c, at=0.9s)\nsplit(pip, at=0.4s)");
    assert!(
        text.contains("V1: c_a[00:00.000+27f 1.5x] c_b[00:00.900+33f 1.5x]"),
        "{text}"
    );
    assert!(text.contains("V2: pip_a[00:00.200+12f"), "{text}");
    assert!(text.contains("lint: clean"), "{text}");
    export(&mut e, "split.mp4");
    let (whole, split) = (dir.join("whole.mp4"), dir.join("split.mp4"));
    for k in [0, 5, 13, 18, 26, 27, 28, 40, 55, 59] {
        let (a, b) = (frame(&e, &whole, k), frame(&e, &split, k));
        assert_eq!(
            (common::read_framecode(&a), common::read_color(&a)),
            (common::read_framecode(&b), common::read_color(&b)),
            "frame {k}"
        );
        for (x, y) in [(224, 126), (160, 150), (300, 170)] {
            let (pa, pb) = (a.get(x, y), b.get(x, y));
            let same = pa.iter().zip(pb).all(|(p, q)| p.abs_diff(q) <= 8);
            assert!(same, "frame {k} at ({x}, {y}): {pa:?} vs {pb:?}");
        }
    }
    for t in [0.1, 0.5, 0.82, 0.9, 1.0, 1.5, 1.8] {
        let (a, b) = (level(&whole, t), level(&split, t));
        assert!((a - b).abs() < 0.2, "{t} s: {a:.2} vs {b:.2} dB");
    }
    // Atempo stretches each half on its own, so the window across the cut differs slightly.
    let (a, b) = (level(&whole, 0.88), level(&split, 0.88));
    assert!((a - b).abs() < 1.0, "across the cut: {a:.2} vs {b:.2} dB");
}
