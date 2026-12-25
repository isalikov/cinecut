//! Long timelines render in parts: with the input limit lowered, a timeline whose cuts, a
//! dissolve, a title and a music bed cross the part boundaries renders in several FFmpeg runs
//! that are joined and verified as one file, with the same picture at every frame and the same
//! sound as the one-part render, and the sound complete to the end; previews and loudness
//! targets go the same way.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, WatchReq};
use cinecut_media::CancelToken;
use cinecut_perception::Image;
use serde_json::json;
use std::path::Path;
use std::process::Command;

const SCRIPT: &str = r#"project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
tone = load("tone660.m4a")
a = red | trim(0, 1s)
b = blue | trim(1s, 2s)
c = red | trim(2s, 3s)
d = blue | trim(0, 1s)
e = red | trim(1s, 2.5s)
timeline(a, b, dissolve(0.5s), c, d, e)
bed = music(tone, at=0.5s, volume=-12db, fade_in=0.5s, fade_out=0.5s)
card = title("JOIN", at=1.5s, dur=2s, pos=(0.85, 0.9), size=0.08)"#;

fn engine(dir: &Path) -> Engine {
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .unwrap();
    let r = e.eval(SCRIPT, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    e
}

fn export(e: &mut Engine, out: &str) -> String {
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
    r.text
}

/// Every frame of a 320x180 file, decoded to RGB.
fn frames(file: &Path) -> Vec<Image> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args([
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "320x180", "pipe:1",
        ])
        .output()
        .unwrap();
    out.stdout
        .as_chunks::<{ 320 * 180 * 3 }>()
        .0
        .iter()
        .map(|c| Image::from_rgb(320, 180, c.to_vec()).unwrap())
        .collect()
}

fn mean_diff(a: &Image, b: &Image) -> f64 {
    let sum: u64 =
        a.px.iter()
            .zip(&b.px)
            .map(|(x, y)| x.abs_diff(*y) as u64)
            .sum();
    sum as f64 / a.px.len() as f64
}

#[test]
fn long_timelines_render_in_parts_like_in_one() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("parts");
    let mut one = engine(&dir);
    let text = export(&mut one, "one.mp4");
    assert!(!text.contains(" parts"), "{text}");
    let mut split = engine(&dir);
    // 5 segments, the bed and the title: 7 inputs; 4 per run splits it at cuts.
    split.set_render_input_limit(4);
    let text = export(&mut split, "split.mp4");
    let n: usize = text
        .split(" parts, joined and verified")
        .next()
        .and_then(|s| s.rsplit(' ').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    assert!(n >= 2, "rendered in parts: {text}");

    let (fa, fb) = (frames(&dir.join("one.mp4")), frames(&dir.join("split.mp4")));
    assert_eq!(fa.len(), fb.len());
    assert_eq!(
        fa.len(),
        30 * 5 + 30 / 2 - 15,
        "5.5 s of clips minus the 0.5 s dissolve"
    );
    for (k, (x, y)) in fa.iter().zip(&fb).enumerate() {
        let d = mean_diff(x, y);
        assert!(d < 4.0, "frame {k}: mean difference {d:.2}");
        let (cx, cy) = (common::read_color(x), common::read_color(y));
        if cx != "other" {
            assert_eq!(
                (cx, common::read_framecode(x)),
                (cy, common::read_framecode(y)),
                "frame {k}"
            );
        }
    }
    // The sound: the same PCM was encoded once in both, so the decoded samples agree.
    let (sa, sb) = (
        common::decode_audio(&dir.join("one.mp4"), 0.0, 10.0),
        common::decode_audio(&dir.join("split.mp4"), 0.0, 10.0),
    );
    assert!(
        sa.len().abs_diff(sb.len()) <= 2048,
        "{} vs {}",
        sa.len(),
        sb.len()
    );
    let max = sa
        .iter()
        .zip(&sb)
        .map(|(x, y)| (x - y).abs())
        .fold(0f32, f32::max);
    assert!(max < 1e-3, "largest sample difference {max}");
    // The last clip is heard to the end (in one FFmpeg run with the picture, FFmpeg 6.1 lost
    // the sound after 4.58 s of this timeline and padded it with silence).
    for f in ["one.mp4", "split.mp4"] {
        let db = common::tone_db(
            &common::decode_audio(&dir.join(f), 4.6, 0.35),
            48_000,
            440.0,
        );
        assert!(db > -19.0, "{f}: 440 Hz at the end {db:.1} dB");
    }
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".parts") || n.contains(".part."))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // A timeline preview renders in parts too; a loudness target gets one gain for all parts.
    let w = split.watch(
        &WatchReq {
            target: "timeline".into(),
            mode: Some("frames".into()),
            times: Some(vec![json!("2s")]),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(w.ok, "{}", w.text);
    for e in [&mut one, &mut split] {
        let r = e.eval(
            "project(loudness=-20)",
            &EvalOpts::default(),
            &CancelToken::new(),
        );
        assert!(r.ok, "{}", r.text);
    }
    let gain = |t: &str| {
        t.split("gain ")
            .nth(1)
            .map(|g| g.split(" dB").next().unwrap_or("").to_string())
    };
    let (t1, t2) = (
        export(&mut one, "one_loud.mp4"),
        export(&mut split, "split_loud.mp4"),
    );
    assert_eq!(gain(&t1), gain(&t2), "{t1}\n{t2}");
    assert!(gain(&t1).is_some(), "{t1}");
}
