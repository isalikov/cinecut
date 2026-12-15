//! Audio tracks A2..A9 against real FFmpeg: two beds on A2 and A3 overlap with a crossfade
//! (fade out on one, fade in on the other); the mix has each tone at its level, both at −6 dB
//! half way through the crossfade, and a range starting there continues both fades; OTIO and
//! FCPXML keep the tracks apart.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq};
use cinecut_media::CancelToken;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

fn export(e: &mut Engine, kind: &str, out: &str, range: Option<(&str, &str)>) {
    let r = e.export(
        &ExportReq {
            kind: Some(kind.into()),
            out: Some(out.into()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
}

/// Level (dBFS) of `freq` in `[from, from + dur)` s of a file's sound.
fn level(file: &Path, from: f64, dur: f64, freq: f64) -> f64 {
    common::tone_db(&common::decode_audio(file, from, dur), 48_000, freq)
}

#[test]
fn beds_on_separate_tracks_overlap_and_crossfade() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("audio-tracks");
    let o = Command::new("ffmpeg")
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
        .arg("sine=f=330:sample_rate=48000:d=6")
        .args(["-c:a", "aac", "-b:a", "128k"])
        .arg(dir.join("tone330.m4a"))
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
    let r = e.eval(
        r#"project(fps=30, size=(320,180))
red = load("red.mp4")
high = load("tone660.m4a")
low = load("tone330.m4a")
timeline(red | mute, gap(1s))
one = music(high | trim(0, 3s), at=0s, volume=0db, fade_out=1s)
two = music(low | trim(0, 3s), at=2s, volume=0db, fade_in=1s, track="A3")"#,
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.contains("A2: one[") && r.text.contains("A3: two["),
        "{}",
        r.text
    );
    export(&mut e, "final", "mix.mp4", None);
    let out = dir.join("mix.mp4");
    let near = |got: f64, want: f64, tol: f64, what: &str| {
        assert!(
            (got - want).abs() <= tol,
            "{what}: {got:.1} dB, want {want:.1}"
        );
    };
    // The sines are at -18.1 dBFS; each bed alone, then both half way through the crossfade.
    near(level(&out, 1.0, 0.3, 660.0), -18.1, 0.6, "660 Hz alone");
    assert!(level(&out, 1.0, 0.3, 330.0) < -50.0);
    near(
        level(&out, 2.4, 0.2, 660.0),
        -24.1,
        1.0,
        "660 Hz half way out",
    );
    near(
        level(&out, 2.4, 0.2, 330.0),
        -24.1,
        1.0,
        "330 Hz half way in",
    );
    near(level(&out, 3.5, 0.3, 330.0), -18.1, 0.6, "330 Hz alone");
    assert!(level(&out, 3.5, 0.3, 660.0) < -50.0);
    // A range starting in the middle of the crossfade continues both fades.
    export(&mut e, "final", "range.mp4", Some(("2.5s", "4s")));
    let range = dir.join("range.mp4");
    near(level(&range, 0.0, 0.05, 660.0), -24.1, 1.0, "range: 660 Hz");
    near(level(&range, 0.0, 0.05, 330.0), -24.1, 1.0, "range: 330 Hz");

    export(&mut e, "otio", "mix.otio", None);
    let otio: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("mix.otio")).unwrap()).unwrap();
    let audio: Vec<&str> = otio["tracks"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == "Audio")
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(audio, vec!["A2", "A3"]);
    export(&mut e, "fcpxml", "mix.fcpxml", None);
    let x = std::fs::read_to_string(dir.join("mix.fcpxml")).unwrap();
    assert!(
        x.contains("lane=\"-1\" name=\"one\"") && x.contains("lane=\"-2\" name=\"two\""),
        "{x}"
    );
}
