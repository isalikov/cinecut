//! Gradual transition detection against real FFmpeg output: a 0.5 s dissolve made with
//! `xfade` and 0.5 s fades from and to black are found at their frames and split the shots
//! at their middle; the hard-cut fixture (moving test pattern, black, bars, zooming fractal)
//! yields none.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, InspectReq};
use cinecut_media::CancelToken;
use std::path::Path;
use std::process::Command;

fn make(dir: &Path, name: &str, args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
        ])
        .arg(dir.join(name))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn analysis(e: &mut Engine, file: &str) -> String {
    let r = e.eval(
        &format!("x = load(\"{file}\")"),
        &cinecut_engine::EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let r = e.inspect(
        &InspectReq {
            q: Some("asset".into()),
            id: Some("x".into()),
            analyze: true,
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let _ = e.eval("del(\"x\")", &Default::default(), &CancelToken::new());
    r.text
}

#[test]
fn dissolves_and_fades_are_found_where_they_are() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("gradual");
    make(
        &dir,
        "dissolve.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=30:d=3",
            "-f",
            "lavfi",
            "-i",
            "smptebars=s=320x180:r=30:d=3",
            "-filter_complex",
            "[0][1]xfade=transition=fade:duration=0.5:offset=2",
        ],
    );
    make(
        &dir,
        "fades.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=30:d=4",
            "-vf",
            "fade=t=in:st=0.5:d=0.5,fade=t=out:st=3:d=0.5",
        ],
    );
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();

    let text = analysis(&mut e, "dissolve.mp4");
    assert!(
        text.contains("gradual: dissolve 00:02.000-00:02.533"),
        "{text}"
    );
    assert!(text.contains("shots (2):"), "split at the middle: {text}");

    let text = analysis(&mut e, "fades.mp4");
    assert!(
        text.contains("gradual: fade in 00:00.500-00:01.033, fade out 00:03.000-00:03.533"),
        "{text}"
    );

    let text = analysis(&mut e, "shots.mp4");
    assert!(!text.contains("gradual:"), "hard cuts only: {text}");
    assert!(text.contains("shots (4):"), "{text}");
}

#[test]
fn blurry_shots_are_measured_and_flagged() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("blur");
    // A sharp test pattern for 2 s, then a hard cut to strongly blurred colour bars.
    make(
        &dir,
        "blur.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=640x360:r=30:d=2",
            "-f",
            "lavfi",
            "-i",
            "smptebars=s=640x360:r=30:d=2",
            "-filter_complex",
            "[1]gblur=sigma=8[b];[0][b]concat=n=2:v=1:a=0",
        ],
    );
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let r = e.eval(
        "b = load(\"blur.mp4\")",
        &Default::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let r = e.inspect(
        &InspectReq {
            q: Some("asset".into()),
            id: Some("b".into()),
            analyze: true,
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok && r.text.contains("shots (2):"), "{}", r.text);
    let sharp: Vec<f32> = r
        .text
        .lines()
        .filter_map(|l| l.split("sharpness ").nth(1))
        .map(|v| v.trim().parse().unwrap())
        .collect();
    assert_eq!(sharp.len(), 2, "{}", r.text);
    assert!(sharp[0] > 100.0 && sharp[1] < 30.0, "{sharp:?}");
    // A clip from the blurred shot is flagged; one from the sharp shot is not.
    let r = e.eval(
        "timeline(b | trim(2.5s, 3.5s))",
        &Default::default(),
        &CancelToken::new(),
    );
    assert!(r.text.contains("WARN BLURRY_SHOT clip_1"), "{}", r.text);
    let r = e.eval(
        "timeline(b | trim(0.5s, 1.5s))",
        &Default::default(),
        &CancelToken::new(),
    );
    assert!(!r.text.contains("BLURRY_SHOT"), "{}", r.text);
}

#[test]
fn hardware_decode_gives_the_same_analysis_or_falls_back() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("hwaccel");
    let out = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg("testsrc2=s=320x180:r=30:d=2")
        .args([
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            "log-level=error",
        ])
        .arg(dir.join("deep.mp4"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let b = e.backend().unwrap();
    let c = CancelToken::new();
    let file = dir.join("deep.mp4");
    let rate = cinecut_model::Rate::fps(30);
    let d = cinecut_model::Time::from_secs(2);
    let run = |hw| {
        cinecut_media::decode::analyze_video(b, &file, cinecut_model::Time::ZERO, d, rate, hw, &c)
            .unwrap()
    };
    let sw = run(None);
    assert_eq!(sw.frames, 60);
    // An unusable hardware decoder falls back to software with the same result.
    assert_eq!(run(Some("no-such-hwaccel")), sw);
    // 10-bit HEVC is decoded in hardware where VideoToolbox exists (or falls back).
    let hw = b.caps.analysis_hwaccel("hevc", Some("yuv420p10le"));
    if hw.is_some() {
        assert_eq!(run(hw), sw);
    }
}
