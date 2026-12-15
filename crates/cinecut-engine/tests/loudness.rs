//! Loudness targets against real FFmpeg: the export lands on the target (measured by FFmpeg's
//! `ebur128`, independently of Cinecut's analyzer), range renders get the same gain, peaks
//! are limited to -1 dBFS, and an unreachable target is reported by lint.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq};
use cinecut_media::CancelToken;
use serde_json::json;
use std::path::Path;
use std::process::Command;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).expect("fs policy"),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .expect("engine")
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) -> (String, serde_json::Value) {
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
    (r.text, r.data)
}

fn lint(e: &mut Engine) -> String {
    e.inspect(
        &InspectReq {
            q: Some("lint".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    )
    .text
}

#[test]
fn export_lands_on_the_loudness_target() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("loudness");
    let c = CancelToken::new();
    let mut e = engine(&dir);
    let script = r#"
project("Loud", fps=30, size=(320,180), loudness=-14)
red = load("red.mp4")
blue = load("blue.mp4")
timeline(red | trim(0, 2s), blue | trim(0, 2s))
"#;
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    let (text, data) = export(&mut e, "out.mp4", None);
    let out = dir.join("out.mp4");
    let (lufs, peak) = common::ebur128(&out);
    assert!((lufs + 14.0).abs() <= 0.5, "ebur128 {lufs} LUFS\n{text}");
    assert!(peak < -1.0, "a quiet source needs no limiting: {peak} dBFS");
    let reported = data["loudness"].as_f64().unwrap();
    assert!(
        (reported - lufs).abs() <= 0.3,
        "{reported} vs ebur128 {lufs}"
    );
    assert!(text.contains("loudness -14.0 LUFS"), "{text}");
    let gain = data["gain_db"].as_f64().unwrap();
    assert!(
        gain > 5.0 && gain < 10.0,
        "a -18 dBFS sine needs about +7.5 dB: {gain}"
    );

    // A range render gets the whole timeline's gain, not its own.
    let (_, data) = export(&mut e, "range.mp4", Some(("1s", "3s")));
    assert_eq!(data["gain_db"].as_f64().unwrap(), gain);
    let full = common::tone_db(&common::decode_audio(&out, 1.2, 0.2), 48000, 440.0);
    let part = common::tone_db(
        &common::decode_audio(&dir.join("range.mp4"), 0.2, 0.2),
        48000,
        440.0,
    );
    assert!(
        (full - part).abs() <= 0.5,
        "same level: {full:.2} vs {part:.2} dB"
    );
    assert!(!lint(&mut e).contains("LOUDNESS_OFF_TARGET"));
}

fn lavfi_audio(dir: &Path, name: &str, source: &str) {
    let st = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            source,
        ])
        .args(["-c:a", "aac", "-b:a", "192k"])
        .arg(dir.join(name))
        .status()
        .unwrap();
    assert!(st.success());
}

/// White noise loses energy above AAC's lowpass, which K-weighting favours, so the encoded
/// export measures lower than the mix; the corrective pass brings it onto the target.
#[test]
fn a_codec_shortfall_is_corrected_once() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("loudness-codec");
    lavfi_audio(
        &dir,
        "noise.m4a",
        "anoisesrc=color=white:amplitude=0.3:seed=7:sample_rate=48000:d=3",
    );
    let c = CancelToken::new();
    let mut e = engine(&dir);
    let script = r#"
project(fps=30, size=(320,180), loudness=-16)
red = load("red.mp4")
noise = load("noise.m4a")
timeline(red | trim(0, 3s) | mute)
bed = music(noise, volume=0db)
"#;
    assert!(e.eval(script, &EvalOpts::default(), &c).ok);
    let (text, _) = export(&mut e, "noise.mp4", None);
    let (lufs, peak) = common::ebur128(&dir.join("noise.mp4"));
    assert!((lufs + 16.0).abs() <= 0.5, "{lufs} LUFS\n{text}");
    assert!(peak < -1.0, "no limiting at -16 LUFS: {peak}");
    assert!(!lint(&mut e).contains("LOUDNESS_OFF_TARGET"));
}

/// A 20 Hz tone is mostly removed by K-weighting: even a square wave peaking at -1 dBFS
/// measures about -10 LUFS, so -5 LUFS is out of reach whatever the limiter does.
#[test]
fn peaks_are_limited_and_unreachable_targets_reported() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("loudness-limit");
    lavfi_audio(&dir, "rumble.m4a", "sine=f=20:sample_rate=48000:d=3");
    let c = CancelToken::new();
    let mut e = engine(&dir);
    let script = r#"
project(fps=30, size=(320,180), loudness=-5)
red = load("red.mp4")
rumble = load("rumble.m4a")
timeline(red | trim(0, 3s) | mute)
bed = music(rumble, volume=0db)
"#;
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(
        !lint(&mut e).contains("LOUDNESS_OFF_TARGET"),
        "nothing measured yet"
    );
    export(&mut e, "loud.mp4", None);
    let (lufs, peak) = common::ebur128(&dir.join("loud.mp4"));
    assert!(
        peak <= -0.5,
        "limited to -1 dBFS (AAC may overshoot slightly): {peak}"
    );
    assert!(lufs < -7.0, "the target is out of reach: {lufs}");
    let l = lint(&mut e);
    assert!(l.contains("WARN LOUDNESS_OFF_TARGET timeline"), "{l}");

    // The warning belongs to the measured state only; a reachable target lands on target.
    let r = e.eval("project(loudness=-23)", &EvalOpts::default(), &c);
    assert!(
        r.ok && !r.text.contains("LOUDNESS_OFF_TARGET"),
        "{}",
        r.text
    );
    export(&mut e, "ok.mp4", None);
    let (lufs, _) = common::ebur128(&dir.join("ok.mp4"));
    assert!((lufs + 23.0).abs() <= 0.5, "{lufs}");
    assert!(!lint(&mut e).contains("LOUDNESS_OFF_TARGET"));
}
