//! The look of titles and subtitles against real FFmpeg: font files (chosen face, changed and
//! missing files), read back from rendered pixels.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_core::Rate;
use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_perception::Image;
use std::path::{Path, PathBuf};

const INTER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts");
const SIZE: (u32, u32) = (640, 360);

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("p.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, src: &str) -> String {
    let r = e.eval(src, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
}

/// A render of the timeline as `kind` and its frame at 1 s.
fn frame(e: &mut Engine, dir: &Path, kind: &str, out: &str) -> Image {
    let r = e.export(
        &ExportReq {
            kind: Some(kind.into()),
            out: Some(out.into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    still(e, &dir.join(out))
}

fn still(e: &Engine, file: &Path) -> Image {
    let t = Rate::fps(30).frames_to_time(30);
    let c = CancelToken::new();
    extract_frame(e.backend().unwrap(), file, t, SIZE.0, SIZE.1, &c).unwrap()
}

fn luma(img: &Image, x: u32, y: u32) -> i32 {
    let [r, g, b] = img.get(x, y).map(i32::from);
    (2 * r + 7 * g + b) / 10
}

/// Columns with letters (bright pixels on the black picture): first and last.
fn text_columns(img: &Image) -> (u32, u32) {
    let lit = |x: &u32| (0..SIZE.1).any(|y| luma(img, *x, y) > 128);
    let mut cols = (0..SIZE.0).filter(lit);
    let first = cols.next().unwrap();
    (first, cols.next_back().unwrap())
}

fn lint(e: &mut Engine) -> String {
    let req = InspectReq {
        q: Some("lint".into()),
        ..Default::default()
    };
    e.inspect(&req, &CancelToken::new()).text
}

fn setup(tag: &str) -> Option<(PathBuf, Engine)> {
    if !common::ffmpeg_available() {
        return None;
    }
    let dir = common::workdir(tag);
    let mut e = engine(&dir);
    eval(&mut e, "project(fps=30, size=(640,360))\ntimeline(gap(2s))");
    Some((dir, e))
}

#[test]
fn font_files_are_drawn_checked_and_never_replaced() {
    let Some((dir, mut e)) = setup("text-font") else {
        return;
    };
    let copy = |name: &str| std::fs::copy(format!("{INTER}/{name}"), dir.join("my.ttf")).unwrap();
    copy("Inter-Regular.ttf");
    let title = "t = title(\"Привет, мир\", dur=2s, size=0.2, font=\"my.ttf\")";
    eval(&mut e, title);
    let light = text_columns(&frame(&mut e, &dir, "preview", "a.mp4"));
    // The bundled Regular is the same font; Bold is wider.
    eval(
        &mut e,
        &title.replace("font=\"my.ttf\"", "weight=\"regular\""),
    );
    assert_eq!(
        text_columns(&frame(&mut e, &dir, "preview", "b.mp4")),
        light
    );
    eval(&mut e, &title.replace(", font=\"my.ttf\"", ""));
    let bold = text_columns(&frame(&mut e, &dir, "preview", "c.mp4"));
    assert!(
        bold.1 - bold.0 > light.1 - light.0 + 4,
        "{bold:?} {light:?}"
    );

    // Missing glyphs name the font that lacks them, for titles and subtitles.
    std::fs::write(
        dir.join("s.srt"),
        "1\n00:00:00,000 --> 00:00:01,500\nok ✈\n",
    )
    .unwrap();
    let text = eval(
        &mut e,
        "t = title(\"a ✈\", dur=2s, font=\"my.ttf\")\nsubtitles(\"s.srt\", font=\"my.ttf\")",
    );
    for object in ["t", "subtitles"] {
        let line = format!("TEXT_MISSING_GLYPHS {object}");
        assert!(
            text.contains(&line) && text.contains("(Inter Regular)"),
            "{text}"
        );
    }
    eval(&mut e, "remove_subtitles()");

    // The project keeps the choice. A changed file is a warning, and previews (cached by
    // project state) show it; a missing or broken one is an error, not another font.
    eval(&mut e, title);
    let titles = e.project().titles.clone();
    drop(e);
    let mut e = engine(&dir);
    assert_eq!(e.project().titles, titles);
    let watch = |e: &mut Engine| {
        let req = serde_json::from_value(serde_json::json!({
            "target": "timeline", "mode": "frames", "times": ["1s"]
        }))
        .unwrap();
        let r = e.watch(&req, &CancelToken::new());
        assert!(r.ok, "{}", r.text);
        r.images[0].data.clone()
    };
    let before = watch(&mut e);
    copy("Inter-Bold.ttf");
    let text = lint(&mut e);
    assert!(text.contains("WARN FONT_CHANGED t"), "{text}");
    assert_ne!(
        watch(&mut e),
        before,
        "the preview is drawn with the new file"
    );
    assert_eq!(text_columns(&frame(&mut e, &dir, "preview", "d.mp4")), bold);
    std::fs::write(dir.join("my.ttf"), "broken").unwrap();
    assert!(
        lint(&mut e).contains("ERROR MISSING_FONT t"),
        "{}",
        lint(&mut e)
    );
    std::fs::remove_file(dir.join("my.ttf")).unwrap();
    assert!(
        lint(&mut e).contains("ERROR MISSING_FONT t"),
        "{}",
        lint(&mut e)
    );
    let r = e.eval(title, &EvalOpts::default(), &CancelToken::new());
    assert!(!r.ok && r.text.contains("my.ttf"), "{}", r.text);
    // A font outside the allowed roots is refused.
    let outside = title.replace("my.ttf", &format!("{INTER}/Inter-Bold.ttf"));
    let r = e.eval(&outside, &EvalOpts::default(), &CancelToken::new());
    assert!(
        !r.ok && r.text.contains("outside the allowed roots"),
        "{}",
        r.text
    );
}
