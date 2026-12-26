//! Beats against real FFmpeg: a 120 BPM click track (AAC) is analyzed to its tempo and beats,
//! and `beat()` of a bed placed at 1 s lands on the timeline where the click is.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, InspectReq};
use cinecut_media::CancelToken;
use cinecut_model::Time;
use std::process::Command;

#[test]
fn click_tracks_have_their_beats_on_the_timeline() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("beats");
    // A 1.5 kHz click (15 ms) every 0.5 s from 0, over a quiet pad, as AAC.
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("aevalsrc='0.8*sin(2*PI*1500*t)*lt(mod(t\\,0.5)\\,0.015)+0.05*sin(2*PI*220*t)':s=48000:d=10")
        .args(["-c:a", "aac", "-b:a", "192k"])
        .arg(dir.join("click.m4a"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    let r = e.eval(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nclick = load(\"click.m4a\")\ntimeline(red, red)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    // Not analyzed yet: beat() says how to get the analysis.
    let r = e.eval(
        "bed = music(click, at=1s)\nx = beat(bed, 1)",
        &EvalOpts::default(),
        &c,
    );
    assert!(!r.ok && r.text.contains("analyze=true"), "{}", r.text);
    let r = e.inspect(
        &InspectReq {
            q: Some("asset".into()),
            id: Some("click".into()),
            analyze: true,
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let bpm: f64 = r
        .text
        .split("beats: ")
        .nth(1)
        .and_then(|s| s.split(" BPM").next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("{}", r.text));
    assert!((bpm - 120.0).abs() < 1.5, "{}", r.text);
    let r = e.eval(
        "bed = music(click, at=1s)\nmarker(beat(bed, 3), \"third\")",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let at = e.project().markers[0].at;
    assert!(
        at.saturating_sub(Time::from_secs(2)).0.abs() <= Time::from_millis(20).0,
        "the third click of a bed at 1 s is at 2 s: {at}"
    );
}
