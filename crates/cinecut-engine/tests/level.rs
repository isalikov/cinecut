//! Clip loudness targets against real FFmpeg: `| loudness(-30)` and `| loudness(-24)` bring
//! two clips of different levels to their targets (measured with FFmpeg's ebur128 on the
//! rendered file), and a target that would push peaks over −1 dBFS is held back.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq};
use cinecut_media::CancelToken;
use serde_json::json;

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

fn near(got: f64, want: f64, what: &str) {
    assert!(
        (got - want).abs() <= 0.6,
        "{what}: {got:.2} LUFS, want {want}"
    );
}

#[test]
fn clips_reach_their_loudness_targets() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("level");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    // red is a 440 Hz tone, blue the same at 880 Hz; blue is 9 dB quieter here.
    let r = e.eval(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\na = red | trim(0, 3s) | loudness(-30)\nb = blue | trim(0, 3s) | volume(-9db) | loudness(-24)\ntimeline(a, b)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "a.mp4", Some(("0s", "3s")));
    export(&mut e, "b.mp4", Some(("3s", "6s")));
    near(common::ebur128(&dir.join("a.mp4")).0, -30.0, "a");
    near(
        common::ebur128(&dir.join("b.mp4")).0,
        -24.0,
        "b (its own -9 dB is overridden)",
    );
    // Clicks: peaks near full scale, little loudness. A target far above them stops where
    // the peak reaches -1 dBFS.
    let o = std::process::Command::new("ffmpeg")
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
        .arg("aevalsrc='0.7*sin(2*PI*1500*t)*lt(mod(t\\,0.5)\\,0.01)':s=48000:d=4")
        .args(["-c:a", "pcm_s16le"])
        .arg(dir.join("clicks.wav"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = e.eval(
        "clicks = load(\"clicks.wav\")\nk = clicks | trim(0, 3s) | loudness(-10)\nbed = music(k, at=0s)\ntimeline(red | trim(0, 3s) | mute)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "clicks.mp4", Some(("0s", "3s")));
    let (_, peak) = common::ebur128(&dir.join("clicks.mp4"));
    let (i, _) = common::ebur128(&dir.join("clicks.mp4"));
    // Uncapped it would reach -10 LUFS with the peak at about +5 dBFS. The cap is on the
    // source's peak (-3.1 dBFS here, so +2.1 dB); the mono clicks are spread over two channels
    // at -3 dB each, so the stereo file peaks at -4 dBFS with the loudness unchanged.
    assert!(
        (-5.0..=-0.4).contains(&peak) && i < -15.0,
        "held back by the peak: {i:.1} LUFS, peak {peak:.1}"
    );
    let bad = e.eval("a = a | loudness(-80)", &EvalOpts::default(), &c);
    assert!(!bad.ok && bad.text.contains("BAD_LEVEL"), "{}", bad.text);
}
