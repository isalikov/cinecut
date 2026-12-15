//! The A2 music track against real FFmpeg: the bed is mixed under V1 at the right time and
//! level (tones measured separately with Goertzel), fades keep their shape (also in range
//! renders), V1 audio is not attenuated by the mix, and the track persists.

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

fn engine(dir: &Path, project: Option<&str>) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).expect("fs policy"),
        cache_dir: dir.join(".cache"),
        project: project.map(|p| dir.join(p)),
        base_dir: dir.to_path_buf(),
    })
    .expect("engine")
}

fn export(e: &mut Engine, kind: &str, out: &str, range: Option<(&str, &str)>) -> serde_json::Value {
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
    r.data
}

/// Levels in dB of 440/660/880 Hz in the 0.2 s window starting at `at` seconds.
fn levels(file: &Path, at: f64) -> [f64; 3] {
    let s = common::decode_audio(file, at, 0.2);
    [440.0, 660.0, 880.0].map(|f| common::tone_db(&s, 48000, f))
}

fn near(got: f64, want: f64, tol: f64, what: &str) {
    assert!(
        (got - want).abs() <= tol,
        "{what}: {got:.2} dB, expected {want:.2} ± {tol} dB"
    );
}

#[test]
fn music_bed_is_mixed_at_its_position_and_level() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("music");
    let c = CancelToken::new();
    let mut e = engine(&dir, Some("music.cinecut"));
    let script = r#"
project("Music", fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
tone = load("tone660.m4a")
timeline(red | trim(0, 1s), blue | trim(0, 1s))
bed = music(tone, at=0.5s, volume=-6db)
"#;
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("V1: 2 clips; A2: 1 item"), "{}", r.text);
    assert!(
        r.text.contains("A2: bed[00:00.500+6s -6.0dB]"),
        "{}",
        r.text
    );

    let info = e.inspect(
        &InspectReq {
            q: Some("timeline".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(
        info.text
            .contains("A2: 1\n1. bed T 00:00.500-00:06.500 <- tone 00:00.000-00:06.000 [-6.0dB]"),
        "{}",
        info.text
    );
    assert!(!info.text.contains("off-timeline"), "{}", info.text);

    // Reference level of the V1 tone in its source file.
    let src = common::decode_audio(&dir.join("red.mp4"), 0.1, 0.2);
    let reference = common::tone_db(&src, 48000, 440.0);
    near(reference, -18.06, 0.5, "source sine");

    let data = export(&mut e, "final", "out.mp4", None);
    assert_eq!(data["frames"], json!(60));
    let out = dir.join("out.mp4");
    // Before the bed: only the red clip's 440 Hz, at its source level (the mix does not
    // normalize V1 down).
    let [l440, l660, _] = levels(&out, 0.1);
    near(l440, reference, 1.0, "440 Hz before the bed");
    assert!(
        l660 < reference - 40.0,
        "660 Hz before the bed: {l660:.1} dB"
    );
    // Bed under the red clip: both tones, the bed 6 dB down.
    let [l440, l660, _] = levels(&out, 0.6);
    near(l440, reference, 1.0, "440 Hz under the bed");
    near(l660, reference - 6.0, 1.0, "660 Hz bed");
    // Bed under the blue clip.
    let [l440, l660, l880] = levels(&out, 1.2);
    near(l880, reference, 1.0, "880 Hz under the bed");
    near(l660, reference - 6.0, 1.0, "660 Hz bed");
    assert!(
        l440 < reference - 40.0,
        "440 Hz after the cut: {l440:.1} dB"
    );

    // A range render starting before the bed: the bed's offset moves with the range start.
    // Range 0.2s..1.5s: the bed starts 0.3 s into the output.
    let data = export(&mut e, "preview", "range.mp4", Some(("0.2s", "1.5s")));
    assert_eq!(data["frames"], json!(39));
    let range = dir.join("range.mp4");
    let [l440, l660, _] = levels(&range, 0.05);
    near(l440, reference, 1.0, "range: 440 Hz before the bed");
    assert!(
        l660 < reference - 40.0,
        "range: 660 Hz before the bed: {l660:.1} dB"
    );
    let [_, l660, _] = levels(&range, 0.5);
    near(l660, reference - 6.0, 1.0, "range: 660 Hz bed");

    // The track persists in the project file and reopens.
    let timeline = e.project().timeline.clone();
    drop(e);
    let text = std::fs::read_to_string(dir.join("music.cinecut")).unwrap();
    assert!(
        text.contains("\"A2\"") && text.contains("\"placed\""),
        "{text}"
    );
    let e = engine(&dir, Some("music.cinecut"));
    assert_eq!(e.project().timeline, timeline);
}

#[test]
fn music_fades_keep_their_shape() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("music-fades");
    let c = CancelToken::new();
    let mut e = engine(&dir, None);
    // V1 is muted so only the bed is heard; the bed is at 0 dB with 1 s linear fades.
    let script = r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
tone = load("tone660.m4a")
timeline(red | trim(0, 3s) | mute)
bed = music(tone | trim(0, 3s), volume=0db, fade_in=1s, fade_out=1s)
"#;
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    let src = common::decode_audio(&dir.join("tone660.m4a"), 1.0, 0.2);
    let reference = common::tone_db(&src, 48000, 660.0);

    export(&mut e, "final", "fades.mp4", None);
    let out = dir.join("fades.mp4");
    let at = |t: f64| levels(&out, t)[1];
    // Window centred on the middle of each fade: mean gain 0.5 (-6 dB).
    near(at(0.4), reference - 6.02, 1.0, "middle of the fade-in");
    near(at(1.4), reference, 1.0, "between the fades");
    near(at(2.4), reference - 6.02, 1.0, "middle of the fade-out");
    assert!(
        at(0.0) < reference - 15.0,
        "start of the fade-in: {:.1}",
        at(0.0)
    );
    // The V1 tone is muted.
    assert!(levels(&out, 1.4)[0] < reference - 40.0);

    // A range starting inside the fade-in continues the fade instead of restarting it:
    // output 0..0.2 s is timeline 0.5..0.7 s, mean gain 0.6 (-4.4 dB).
    let data = export(&mut e, "preview", "fade-range.mp4", Some(("0.5s", "2s")));
    assert_eq!(data["frames"], json!(45));
    let range = dir.join("fade-range.mp4");
    near(
        levels(&range, 0.0)[1],
        reference + 20.0 * 0.6f64.log10(),
        1.0,
        "range inside the fade-in",
    );
}
