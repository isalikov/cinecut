//! Renders split by the room their painted pictures take (P12): with the limit lowered, a final
//! is rendered in more parts and has the same frames and length as one rendered whole.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, Reply};
use cinecut_media::CancelToken;
use cinecut_perception::Image;
use serde_json::json;
use std::path::Path;
use std::process::Command;

/// V1: 2 s of red footage under an effect that changes nothing. V2: 25 fps footage at 1.5x
/// under the same effect, smaller, in the lower right corner from 0.3 s for 1 s.
const FILM: &str = r#"project(fps=30, size=(320,180))
red = load("red.mp4")
red25 = load("red25.mp4")
effect keep() {
  picture
}
timeline(red | trim(0, 2s) | keep())
pip = place(red25 | trim(0, 1.5s) | speed(1.5) | keep() | transform(scale=0.4, pos=(0.75, 0.75)), at=0.3s)"#;

fn export(e: &mut Engine, out: &str) -> Reply {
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
    r
}

/// The frames of `file` as RGB at 320x180.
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
        .map(|px| Image {
            w: 320,
            h: 180,
            px: px.to_vec(),
        })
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
fn a_final_split_by_painted_size_has_the_frames_of_the_whole() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("painted-parts");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let r = e.eval(FILM, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    let whole = export(&mut e, "whole.mp4");
    assert_eq!(whole.data["parts"], json!(1), "{}", whole.data);
    // About a quarter of what the painted pictures take: about four parts.
    e.set_painted_part_limit(1_200_000);
    let split = export(&mut e, "split.mp4");
    let n = split.data["parts"].as_u64().unwrap();
    assert!(n >= 3, "{}", split.data);
    assert_eq!(split.data["frames"], whole.data["frames"]);
    assert_eq!(split.data["duration"], whole.data["duration"]);
    let (a, b) = (
        frames(&dir.join("whole.mp4")),
        frames(&dir.join("split.mp4")),
    );
    assert_eq!((a.len(), b.len()), (60, 60));
    for (k, (x, y)) in a.iter().zip(&b).enumerate() {
        assert_eq!(common::read_framecode(y), k as u32, "frame {k}");
        let d = mean_diff(x, y);
        assert!(d < 1.0, "frame {k}: {d:.2}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
