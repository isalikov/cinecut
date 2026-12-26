//! Titles against real FFmpeg: the box is drawn where the shared layout puts it, from its
//! first frame to its last (frame-exact), its fade has the planned alpha, a range render that
//! starts inside the fade continues it, lint flags unsafe titles, and titles persist.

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
use cinecut_model::project::TitlePos;
use cinecut_model::text::{TextStyle, Weight};
use cinecut_perception::text::Font;
use serde_json::json;
use std::path::Path;

fn engine(dir: &Path, project: Option<&str>) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: project.map(|p| dir.join(p)),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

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

/// RGB at (x, y) of output frame k.
fn pixel(e: &Engine, file: &Path, k: i64, x: u32, y: u32) -> [u8; 3] {
    let t = Rate::fps(30).frames_to_time(k);
    let img = extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap();
    img.get(x, y)
}

fn near(got: [u8; 3], want: [u8; 3], tol: u8, what: &str) {
    let ok = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= tol);
    assert!(ok, "{what}: got {got:?}, want {want:?} ±{tol}");
}

#[test]
fn titles_are_drawn_frame_exactly_with_their_fades() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("titles");
    let c = CancelToken::new();
    let mut e = engine(&dir, Some("titles.cinecut"));
    // A magenta box in the solid-red lower half of the fixture, from frame 15 for 30 frames, fading in over 6.
    let script = r##"
project(fps=30, size=(320,180))
red = load("red.mp4")
timeline(red | trim(0, 2s))
card = title("TITLE", at=0.5s, dur=1s, pos=(0.5, 0.75), size=0.2, bg="#ff00ff", fade_in=0.2s)
"##;
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("V1: 1 clip; T1: 1 title"), "{}", r.text);
    assert!(
        r.text.contains("T1: card[00:00.500+1s \"TITLE\"]"),
        "{}",
        r.text
    );
    assert!(r.text.contains("lint: clean"), "{}", r.text);

    export(&mut e, "titles.mp4", None);
    let out = dir.join("titles.mp4");
    // A point inside the box padding, from the same layout the renderer uses.
    let (_, bx, by, _, _) = cinecut_perception::text::title_layout(
        "TITLE",
        TitlePos::At { x: 0.5, y: 0.75 },
        &TextStyle::new(0.2, [255; 4], Some([255, 0, 255, 255])),
        &Font::bundled(Weight::Bold),
        (320, 180),
    );
    let (px, py) = ((bx + 4) as u32, (by + 4) as u32);
    let red = [254, 0, 0];
    let magenta = [255, 0, 255];
    near(pixel(&e, &out, 14, px, py), red, 12, "before the title");
    near(
        pixel(&e, &out, 15, px, py),
        red,
        12,
        "first fade frame (alpha 0)",
    );
    near(
        pixel(&e, &out, 18, px, py),
        [255, 0, 128],
        20,
        "fade-in half way (alpha 0.5)",
    );
    near(pixel(&e, &out, 21, px, py), magenta, 16, "fully shown");
    near(pixel(&e, &out, 44, px, py), magenta, 16, "last frame");
    near(pixel(&e, &out, 45, px, py), red, 12, "after the title");
    near(pixel(&e, &out, 30, 5, 170), red, 12, "outside the box");

    // A range starting inside the fade continues it: output frame 0 is timeline frame 18.
    export(&mut e, "range.mp4", Some(("0.6s", "1.5s")));
    let range = dir.join("range.mp4");
    near(
        pixel(&e, &range, 0, px, py),
        [255, 0, 128],
        20,
        "range: half way",
    );
    near(
        pixel(&e, &range, 5, px, py),
        magenta,
        16,
        "range: fully shown",
    );

    // Lint: too small, outside the title-safe area, missing glyphs.
    let r = e.eval(
        "tag = title(\"tiny ✈\", at=0s, pos=(0.5, 0.02), size=0.02)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    for code in [
        "TEXT_TOO_SMALL tag",
        "TEXT_OUTSIDE_SAFE_AREA tag",
        "TEXT_MISSING_GLYPHS tag",
    ] {
        assert!(r.text.contains(code), "missing {code}: {}", r.text);
    }

    // Titles persist in the project file.
    let titles = e.project().titles.clone();
    drop(e);
    let text = std::fs::read_to_string(dir.join("titles.cinecut")).unwrap();
    assert!(
        text.contains("\"T1\"") && text.contains("\"type\": \"title\""),
        "{text}"
    );
    assert_eq!(
        engine(&dir, Some("titles.cinecut")).project().titles,
        titles
    );
}
