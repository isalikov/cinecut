//! Drawings and effects end to end through the engine (P12.3, P12.4): scripts reach files only
//! through the engine's host, a project with drawings is reopened as it was, and a render that
//! cannot draw leaves no file.
//!
//! The tests marked `ignore` render drawings; they wait for the painters in the render paths
//! (engine point 4, after `cinecut_media::Painters` lands). Run them with `--ignored`.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_core::Rate;
use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_perception::Image;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

/// RGBA, opaque red, 3x2.
const RED_3X2: [u8; 74] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 3, 0, 0, 0, 2, 8, 6, 0,
    0, 0, 157, 116, 102, 26, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31,
    134, 25, 144, 57, 0, 155, 126, 11, 245, 114, 176, 185, 60, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
    96, 130,
];

/// A template with a picture parameter and a line of Cyrillic text.
const CARD: &str = r##"<svg viewBox="0 0 {w} {h}">
  <rect x="0" y="0" width="{w / 2}" height="{h}" fill="#ffffff"/>
  <image href="{logo}" x="{w - 40}" y="0" width="30" height="20"/>
  <text x="{w / 2 + 10}" y="{h - 30}" font-size="40" fill="#00ff00">{title}</text>
</svg>"##;

/// A folder without media: drawings need none.
fn plain_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cinecut-painted-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("cards")).unwrap();
    std::fs::write(d.join("cards/card.svg"), CARD).unwrap();
    std::fs::write(d.join("logo.png"), RED_3X2).unwrap();
    d.canonicalize().unwrap()
}

fn engine(dir: &Path, project: Option<&str>) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: project.map(|p| dir.join(p)),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> Reply {
    e.eval(code, &EvalOpts::default(), &CancelToken::new())
}

fn ok(e: &mut Engine, code: &str) -> String {
    let r = eval(e, code);
    assert!(r.ok, "{code}\n{}", r.text);
    r.text
}

const DRAWN: &str = r#"project(fps=30, size=(320,180))
card = draw("cards/card.svg", dur=2s, title="День второй", logo=image("logo.png"))
timeline(card)"#;

fn inspect(e: &mut Engine, q: &str, id: Option<&str>) -> Reply {
    let req = InspectReq {
        q: Some(q.into()),
        id: id.map(str::to_string),
        ..InspectReq::default()
    };
    e.inspect(&req, &CancelToken::new())
}

/// Hidden working folders a render leaves beside its output, or any file but `keep`.
fn leftovers(dir: &Path, keep: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !keep.contains(&n.as_str()))
        .collect();
    v.sort();
    v
}

#[test]
fn scripts_draw_through_the_engines_host() {
    let dir = plain_dir("host");
    let mut e = engine(&dir, None);
    ok(&mut e, DRAWN);
    let p = e.project().clone();
    assert_eq!(p.assets.len(), 1);
    let d1 = p.assets.values().next().unwrap();
    assert!(d1.is_drawn(), "{d1:?}");
    let asset = inspect(&mut e, "asset", Some(&d1.id));
    assert!(
        asset
            .text
            .contains("drawn by Cinecut from the SVG template cards/card.svg"),
        "{}",
        asset.text
    );
    assert!(
        asset.text.contains("title=\"День второй\""),
        "{}",
        asset.text
    );
    let lint = inspect(&mut e, "lint", None);
    assert!(!lint.text.contains("ERROR"), "{}", lint.text);

    // Files the script names go through the policy and the language's limits.
    let rev = e.rev();
    let r = eval(&mut e, "x = draw(\"cards/none.svg\", dur=1s)");
    assert!(
        !r.ok && r.text.contains("cannot open 'cards/none.svg'"),
        "{}",
        r.text
    );
    std::fs::write(dir.join("cards/notes.txt"), "<svg/>").unwrap();
    let r = eval(&mut e, "x = draw(\"cards/notes.txt\", dur=1s)");
    assert!(
        !r.ok && r.text.contains("is not an SVG file (.svg)"),
        "{}",
        r.text
    );
    let r = eval(
        &mut e,
        "x = draw(\"cards/card.svg\", dur=1s, title=\"x\", logo=image(\"cards/card.svg\"))",
    );
    assert!(
        !r.ok && r.text.contains("is not a PNG or JPEG picture"),
        "{}",
        r.text
    );
    // What only drawing would find is found by the frame check, before anything is stored.
    let r = eval(
        &mut e,
        "x = draw(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><foreignObject/></svg>\"\"\", dur=1s)",
    );
    assert!(!r.ok && r.text.contains("foreignObject"), "{}", r.text);
    assert_eq!(e.rev(), rev, "nothing was stored");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn effects_that_use_luts_are_checked_with_their_luts() {
    let dir = plain_dir("luts");
    let cube = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
    std::fs::write(dir.join("warm.cube"), cube).unwrap();
    let mut e = engine(&dir, None);
    ok(
        &mut e,
        r#"project(fps=30, size=(320,180))
effect warm(k=0.5) {
  picture | lut("warm.cube", mix=k)
}
card = draw("cards/card.svg", dur=2s, title="Тепло", logo=image("logo.png")) | warm(k=0.25)
timeline(card)"#,
    );
    let lint = inspect(&mut e, "lint", None);
    assert!(!lint.text.contains("ERROR"), "{}", lint.text);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_project_with_drawings_is_reopened_as_it_was() {
    let dir = plain_dir("reopen");
    let mut e = engine(&dir, None);
    ok(&mut e, DRAWN);
    let id = e.project().content_id();
    let r = e.tx("save", None, Some("edit.cinecut"));
    assert!(r.ok, "{}", r.text);
    let bytes = std::fs::read(dir.join("edit.cinecut")).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("\"version\": 2"));

    let mut again = engine(&dir, Some("edit.cinecut"));
    assert_eq!(again.project().content_id(), id);
    let r = again.tx("save", None, Some("edit.cinecut"));
    assert!(r.ok, "{}", r.text);
    assert_eq!(std::fs::read(dir.join("edit.cinecut")).unwrap(), bytes);
    let lint = inspect(&mut again, "lint", None);
    assert!(!lint.text.contains("ERROR"), "{}", lint.text);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_render_that_cannot_draw_leaves_no_file() {
    let dir = plain_dir("no-file");
    let mut e = engine(&dir, None);
    ok(&mut e, DRAWN);
    std::fs::remove_file(dir.join("logo.png")).unwrap();
    let before = leftovers(&dir, &[]);
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("film.mp4".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(!r.ok && r.text.contains("MISSING_IMAGE"), "{}", r.text);
    assert_eq!(
        leftovers(&dir, &[]),
        before,
        "no output and no working folder"
    );
    let _ = std::fs::remove_dir_all(dir);
}

// ------------------------------------------------------------------ renders (wait for point 4)

/// The fixtures (footage) and the drawing files in one folder.
fn media_dir(tag: &str) -> PathBuf {
    let dir = common::workdir(&format!("painted-{tag}"));
    std::fs::create_dir_all(dir.join("cards")).unwrap();
    std::fs::write(dir.join("cards/card.svg"), CARD).unwrap();
    std::fs::write(dir.join("logo.png"), RED_3X2).unwrap();
    dir
}

fn export(e: &mut Engine, kind: &str, out: &str, range: Option<(&str, &str)>) -> Reply {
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
    r
}

/// RGB at (x, y) of output frame k (decoded at 320x180).
fn pixel(e: &Engine, file: &Path, k: i64, x: u32, y: u32) -> [u8; 3] {
    let t = Rate::fps(30).frames_to_time(k);
    let img = extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap();
    img.get(x, y)
}

fn near(got: [u8; 3], want: [u8; 3], tol: u8, what: &str) {
    let ok = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= tol);
    assert!(ok, "{what}: got {got:?}, want {want:?} ±{tol}");
}

/// Every frame of a file, decoded to RGB at 320x180.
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

/// V1: 1 s of red footage, a 0.5 s dissolve into the card (2 s), 1 s of blue. V2: a blue
/// corner drawn over the footage from 0.25 s for 1 s.
const FILM: &str = r##"project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
card = draw("cards/card.svg", dur=2s, title="День", logo=image("logo.png"))
timeline(red | trim(0, 1s), dissolve(0.5s), card, blue | trim(0, 1s))
corner = place(draw("""<svg viewBox="0 0 {w} {h}"><rect x="0" y="{h - 45}" width="80" height="45" fill="#0000ff"/></svg>""", dur=1s), at=0.25s)"##;

#[test]
#[ignore = "waits for painters in the render paths (engine point 4)"]
fn drawings_on_v1_and_v2_are_rendered_where_they_are_drawn() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = media_dir("pixels");
    let mut e = engine(&dir, None);
    ok(&mut e, FILM);
    export(&mut e, "final", "film.mp4", None);
    let f = dir.join("film.mp4");
    // Frames: red 0..30, dissolve 15..30, card 15..75, blue 75..105.
    assert_eq!(frames(&f).len(), 105);
    // The card alone (frame 45): white left half, black right half, the picture top right,
    // green Cyrillic text in the lower right quarter.
    near(pixel(&e, &f, 45, 40, 90), [255, 255, 255], 6, "white half");
    near(
        pixel(&e, &f, 45, 240, 60),
        [0, 0, 0],
        6,
        "transparent over black",
    );
    near(pixel(&e, &f, 45, 300, 10), [255, 0, 0], 40, "the picture");
    let text = frames(&f)[45].clone();
    let green = (170..320)
        .flat_map(|x| (110..160).map(move |y| (x, y)))
        .filter(|&(x, y)| {
            let [r, g, b] = text.get(x, y);
            g > 150 && r < 100 && b < 100
        })
        .count();
    assert!(
        green > 100,
        "the text \"День\" is drawn: {green} green pixels"
    );
    // Mid-dissolve (frame 22): red footage and the card's white half mixed.
    let [r, g, _] = pixel(&e, &f, 22, 40, 150);
    assert!(
        r > 150 && g > 60 && g < 220,
        "a dissolve into the drawing: {r} {g}"
    );
    // V2 (frames 7..37): blue corner over the footage, over the dissolve and the card.
    near(
        pixel(&e, &f, 10, 20, 170),
        [0, 0, 255],
        40,
        "V2 over footage",
    );
    near(
        pixel(&e, &f, 36, 20, 170),
        [0, 0, 255],
        40,
        "V2 over the card",
    );
    near(pixel(&e, &f, 40, 20, 170), [255, 255, 255], 6, "V2 ended");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "waits for painters in the render paths (engine point 4)"]
fn ranges_split_parts_and_previews_show_the_same_drawings() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = media_dir("same");
    let mut e = engine(&dir, None);
    ok(&mut e, FILM);
    export(&mut e, "final", "whole.mp4", None);
    let whole = frames(&dir.join("whole.mp4"));
    // A range that starts inside the dissolve and ends inside the card.
    export(&mut e, "final", "range.mp4", Some(("0.7s", "2.2s")));
    let range = frames(&dir.join("range.mp4"));
    assert_eq!(range.len(), 45);
    for (k, img) in range.iter().enumerate() {
        let d = mean_diff(img, &whole[21 + k]);
        assert!(d < 2.0, "range frame {k}: {d:.2}");
    }
    // Split parts of the card render as the whole card.
    ok(&mut e, "split(card, at=1s)");
    export(&mut e, "final", "split.mp4", None);
    for (k, (a, b)) in whole
        .iter()
        .zip(&frames(&dir.join("split.mp4")))
        .enumerate()
    {
        let d = mean_diff(a, b);
        assert!(d < 1.0, "split frame {k}: {d:.2}");
    }
    // In parts, with the input limit lowered: the same frames.
    e.set_render_input_limit(2);
    export(&mut e, "final", "parts.mp4", None);
    for (k, (a, b)) in whole
        .iter()
        .zip(&frames(&dir.join("parts.mp4")))
        .enumerate()
    {
        let d = mean_diff(a, b);
        assert!(d < 1.0, "parts frame {k}: {d:.2}");
    }
    // The preview shows the same composition (smaller, so compared within a looser bound).
    e.set_render_input_limit(64);
    export(&mut e, "preview", "preview.mp4", None);
    let preview = frames(&dir.join("preview.mp4"));
    assert_eq!(preview.len(), whole.len());
    for k in [10, 22, 45, 90] {
        let d = mean_diff(&preview[k], &whole[k]);
        assert!(d < 12.0, "preview frame {k}: {d:.2}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "waits for painters in the render paths (engine point 4)"]
fn a_reopened_project_renders_the_same_drawings() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = media_dir("reopened");
    let mut e = engine(&dir, None);
    ok(&mut e, FILM);
    export(&mut e, "final", "a.mp4", None);
    assert!(e.tx("save", None, Some("edit.cinecut")).ok);
    let mut again = engine(&dir, Some("edit.cinecut"));
    export(&mut again, "final", "b.mp4", None);
    let (a, b) = (frames(&dir.join("a.mp4")), frames(&dir.join("b.mp4")));
    assert_eq!(a.len(), b.len());
    for (k, (x, y)) in a.iter().zip(&b).enumerate() {
        assert_eq!(x.px, y.px, "frame {k}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "waits for painters in the render paths (engine point 4)"]
fn cancelling_a_render_with_drawings_leaves_no_file() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = media_dir("cancel");
    let mut e = engine(&dir, None);
    // Long enough to be cancelled while drawing.
    ok(
        &mut e,
        r#"project(fps=30, size=(320,180))
card = draw("cards/card.svg", dur=120s, title="{timecode(t)}", logo=image("logo.png"))
timeline(card)"#,
    );
    let before = leftovers(&dir, &[]);
    let cancel = CancelToken::new();
    let c = cancel.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        c.cancel();
    });
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("film.mp4".into()),
            from: None,
            to: None,
        },
        &cancel,
    );
    t.join().unwrap();
    assert!(!r.ok, "{}", r.text);
    assert_eq!(
        leftovers(&dir, &[]),
        before,
        "no output and no working folder"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "waits for painters in the render paths (engine point 4)"]
fn a_changed_picture_is_drawn_as_it_is_now_in_previews() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = media_dir("changed");
    let mut e = engine(&dir, None);
    ok(&mut e, FILM);
    export(&mut e, "preview", "a.mp4", None);
    // The same path, now a blue picture: a warning, drawn as it is now, never the cached red.
    let st = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("color=c=blue:s=3x2")
        .args(["-frames:v", "1", "-update", "1"])
        .arg(dir.join("logo.png"))
        .status()
        .unwrap();
    assert!(st.success());
    let lint = inspect(&mut e, "lint", None);
    assert!(lint.text.contains("IMAGE_CHANGED"), "{}", lint.text);
    export(&mut e, "preview", "b.mp4", None);
    let b = dir.join("b.mp4");
    near(
        pixel(&e, &b, 45, 300, 10),
        [0, 0, 255],
        60,
        "the picture as it is now",
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Bytes of the files under `dir`, recursively.
fn bytes_under(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(|e| e.ok())
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => bytes_under(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

#[test]
#[ignore = "waits for painters in the render paths (engine point 4)"]
fn the_cache_keeps_painted_previews_within_its_limit() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = media_dir("cache");
    let parts = dir.join(".cache/parts");
    let mut e = engine(&dir, None);
    ok(&mut e, FILM);
    export(&mut e, "preview", "p0.mp4", None);
    let one = bytes_under(&parts);
    assert!(one > 0, "the painted preview is cached");
    // Room for about one and a half previews: each new title replaces the oldest parts.
    let cap = one * 3 / 2;
    e.set_part_cache_limit(cap);
    for (k, title) in ["Один", "Два", "Три"].iter().enumerate() {
        ok(
            &mut e,
            &format!(
                "card = draw(\"cards/card.svg\", dur=2s, title=\"{title}\", logo=image(\"logo.png\"))\ntimeline(red | trim(0, 1s), dissolve(0.5s), card, blue | trim(0, 1s))"
            ),
        );
        export(&mut e, "preview", &format!("p{}.mp4", k + 1), None);
        let held = bytes_under(&parts);
        assert!(
            held > 0 && held <= cap,
            "preview {k}: {held} bytes, cap {cap}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}
