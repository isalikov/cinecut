//! Drawings and effects end to end through the engine (P12.3, P12.4) on real FFmpeg output:
//! scripts reach files only through the engine's host; drawings on V1 and V2 land where they
//! are drawn; ranges, split parts, parts and previews show the same pictures; a reopened
//! project renders the same; `watch` draws a drawing directly; effects with LUTs are checked
//! and rendered with them; previews from proxies never stand in for finals; a render that
//! cannot draw or is cancelled leaves no file; the cache keeps painted previews within its
//! limit.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Rate;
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
fn effects_that_use_luts_are_checked_and_rendered_with_their_luts() {
    let dir = plain_dir("luts");
    // Inverts colours: red fastest, then green, then blue.
    let cube = "LUT_3D_SIZE 2\n1 1 1\n0 1 1\n1 0 1\n0 0 1\n1 1 0\n0 1 0\n1 0 0\n0 0 0\n";
    std::fs::write(dir.join("negative.cube"), cube).unwrap();
    let mut e = engine(&dir, None);
    ok(
        &mut e,
        r#"project(fps=30, size=(320,180))
effect negative(k=1) {
  picture | lut("negative.cube", mix=k)
}
card = draw("cards/card.svg", dur=1s, title="Тепло", logo=image("logo.png")) | negative()
timeline(card)"#,
    );
    let lint = inspect(&mut e, "lint", None);
    assert!(!lint.text.contains("ERROR"), "{}", lint.text);
    if !common::ffmpeg_available() {
        return;
    }
    export(&mut e, "final", "negative.mp4", None);
    let f = dir.join("negative.mp4");
    near(pixel(&e, &f, 15, 40, 90), [0, 0, 0], 8, "white drawn black");
    near(
        pixel(&e, &f, 15, 295, 10),
        [0, 255, 255],
        40,
        "red drawn cyan",
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// RGB of a PNG at `w` x `h`, decoded by FFmpeg.
fn png_rgb(dir: &Path, png: &[u8], w: u32, h: u32) -> Image {
    let file = dir.join("watched.png");
    std::fs::write(&file, png).unwrap();
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&file)
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
        .output()
        .unwrap();
    Image::from_rgb(w, h, out.stdout).unwrap()
}

#[test]
fn watch_draws_a_drawing_directly_on_grey() {
    let dir = plain_dir("watch");
    let mut e = engine(&dir, None);
    ok(&mut e, DRAWN);
    let id = e.project().assets.keys().next().cloned().unwrap();
    for target in ["card", id.as_str()] {
        let req = cinecut_engine::WatchReq {
            target: target.into(),
            mode: Some("frames".into()),
            times: Some(vec![json!("0.5s")]),
            format: Some("png".into()),
            ..cinecut_engine::WatchReq::default()
        };
        let r = e.watch(&req, &CancelToken::new());
        assert!(r.ok, "{}", r.text);
        assert!(r.text.contains("drawn on grey"), "{}", r.text);
        assert!(r.text.contains("frame 15"), "{}", r.text);
        assert_eq!((r.images[0].width, r.images[0].height), (320, 180));
        if !common::ffmpeg_available() {
            continue;
        }
        let img = png_rgb(&dir, &r.images[0].data, 320, 180);
        near(img.get(40, 90), [255, 255, 255], 4, "the white half");
        near(
            img.get(240, 90),
            [128, 128, 128],
            4,
            "grey where it is transparent",
        );
        let green = (170..320)
            .flat_map(|x| (110..160).map(move |y| (x, y)))
            .filter(|&(x, y)| {
                let [r, g, b] = img.get(x, y);
                g > 150 && r < 100 && b < 100
            })
            .count();
        assert!(green > 100, "the Cyrillic text: {green} green pixels");
    }
    let sound = cinecut_engine::WatchReq {
        target: "card".into(),
        mode: Some("audio".into()),
        ..cinecut_engine::WatchReq::default()
    };
    let r = e.watch(&sound, &CancelToken::new());
    assert!(
        !r.ok && r.text.contains("is a drawing and has no sound"),
        "{}",
        r.text
    );
    let shots = cinecut_engine::WatchReq {
        target: "card".into(),
        mode: Some("shots".into()),
        ..cinecut_engine::WatchReq::default()
    };
    let r = e.watch(&shots, &CancelToken::new());
    assert!(
        !r.ok
            && r.text
                .contains("'card' is a drawing and has no shots; mode=\"sheet\" shows its frames"),
        "{}",
        r.text
    );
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
    // Mid-dissolve (frame 22): red footage (its lower half) and the card's white half mixed.
    let [r, g, _] = pixel(&e, &f, 22, 120, 120);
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
    // The dissolve under the corner needs 3 inputs at once.
    e.set_render_input_limit(3);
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
    assert!(!r.ok && r.text.contains("cancel"), "{}", r.text);
    assert_eq!(
        leftovers(&dir, &[]),
        before,
        "no output and no working folder"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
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
fn the_cache_keeps_painted_previews_within_its_limit() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = media_dir("cache");
    let mut e = engine(&dir, None);
    let parts = e.cache().root().join("parts");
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

#[test]
fn watch_shows_a_definition_with_its_defaults() {
    let dir = plain_dir("defaults");
    let mut e = engine(&dir, None);
    ok(
        &mut e,
        r##"project(fps=30, size=(320,180))
effect tint(k=0.5) {
  picture | opacity(1 - k)
}
effect badge(label="NEW") {
  draw("""<svg viewBox="0 0 {w} {h}"><rect x="0" y="0" width="{w / 2}" height="{h}" fill="#ffffff"/><text x="{w / 2 + 20}" y="{h - 40}" font-size="40" fill="#00ff00">{label}</text></svg>""")
}
effect named(name) {
  draw("""<svg viewBox="0 0 {w} {h}"><text x="10" y="100" font-size="30" fill="#ffffff">{name}</text></svg>""")
}
card = draw("cards/card.svg", dur=1s, title="x", logo=image("logo.png")) | tint()
timeline(card, badge(dur=1s), named(name="Ann", dur=1s))"##,
    );
    let watch = |e: &mut Engine, target: &str| {
        let req = cinecut_engine::WatchReq {
            target: target.into(),
            mode: Some("frames".into()),
            times: Some(vec![json!("1s")]),
            format: Some("png".into()),
            ..cinecut_engine::WatchReq::default()
        };
        e.watch(&req, &CancelToken::new())
    };
    let r = watch(&mut e, "effect:badge");
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.contains("effect:badge (badge(label=\"NEW\"))"),
        "{}",
        r.text
    );
    assert!(
        r.text.contains("#1 effect:badge +00:01.000 | frame 30"),
        "{}",
        r.text
    );
    let shots = e.watch(
        &cinecut_engine::WatchReq {
            target: "effect:badge".into(),
            mode: Some("shots".into()),
            ..cinecut_engine::WatchReq::default()
        },
        &CancelToken::new(),
    );
    assert!(
        !shots.ok
            && shots.text.contains(
                "'effect:badge' is an effect and has no shots; mode=\"sheet\" shows its frames"
            ),
        "{}",
        shots.text
    );
    let r2 = watch(&mut e, "effect:tint");
    assert!(r2.ok, "{}", r2.text);
    assert!(
        r2.text.contains("tint(k=0.5) over a neutral picture"),
        "{}",
        r2.text
    );
    let r3 = watch(&mut e, "effect:named");
    assert!(
        !r3.ok
            && r3
                .text
                .contains("effect:named cannot be shown with its defaults: 'name' has none; give it a default in the definition, or watch a clip that uses the effect"),
        "{}",
        r3.text
    );
    let r4 = watch(&mut e, "effect:none");
    assert!(
        !r4.ok
            && r4
                .text
                .contains("no effect 'none' (effects: badge, named, tint)"),
        "{}",
        r4.text
    );
    if !common::ffmpeg_available() {
        return;
    }
    let img = png_rgb(&dir, &r.images[0].data, 320, 180);
    near(
        img.get(40, 90),
        [255, 255, 255],
        4,
        "the drawing's white half",
    );
    near(
        img.get(220, 60),
        [128, 128, 128],
        4,
        "grey where it draws nothing",
    );
    let green = (160..320)
        .flat_map(|x| (100..150).map(move |y| (x, y)))
        .filter(|&(x, y)| {
            let [r, g, b] = img.get(x, y);
            g > 150 && r < 100 && b < 100
        })
        .count();
    assert!(green > 50, "the default label: {green} green pixels");
    // The neutral picture at half opacity over the grey: two greys, no colour.
    let img = png_rgb(&dir, &r2.images[0].data, 320, 180);
    let (a, b) = (img.get(10, 90), img.get(30, 90));
    for px in [a, b] {
        assert!(
            px[0].abs_diff(px[1]) <= 3 && px[1].abs_diff(px[2]) <= 3,
            "grey: {px:?}"
        );
        assert!((100..=150).contains(&px[1]), "about middle grey: {px:?}");
    }
    assert!(a[1].abs_diff(b[1]) >= 6, "the squares show: {a:?} {b:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn previews_from_proxies_never_stand_in_for_finals() {
    if !common::ffmpeg_available() {
        return;
    }
    // The frame is the size of a preview (320x180 fits 640x640), so previews and finals paint
    // at the same size.
    let dir = media_dir("proxies");
    let script = r#"project(fps=30, size=(320,180))
red = load("red.mp4")
effect soft(k=0.5) {
  picture | opacity(1 - k / 2)
}
timeline(red | trim(0, 1s) | soft(k=0.4))"#;
    let mut e = engine(&dir, None);
    ok(&mut e, script);
    let r = inspect(&mut e, "proxy", Some("red"));
    assert!(r.ok, "{}", r.text);
    let preview = export(&mut e, "preview", "preview.mp4", None);
    assert!(
        preview.text.contains(" from proxies (1 inputs)"),
        "{}",
        preview.text
    );
    let report = export(&mut e, "final", "final.mp4", None);
    assert!(!report.text.contains(" from proxies"), "{}", report.text);

    // The same final with an empty cache and no proxy.
    let clean = dir.join("clean");
    std::fs::create_dir_all(&clean).unwrap();
    for f in ["red.mp4", "logo.png"] {
        std::fs::copy(dir.join(f), clean.join(f)).unwrap();
    }
    let mut fresh = engine(&clean, None);
    ok(&mut fresh, script);
    export(&mut fresh, "final", "final.mp4", None);
    let (a, b) = (
        frames(&dir.join("final.mp4")),
        frames(&clean.join("final.mp4")),
    );
    assert_eq!(a.len(), 30);
    assert_eq!(a.len(), b.len());
    for (k, (x, y)) in a.iter().zip(&b).enumerate() {
        assert_eq!(x.px, y.px, "frame {k}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Frame `k` of `r` (one PNG per time asked) as RGB at `w` x `h`.
fn watched(dir: &Path, r: &Reply, k: usize, w: u32, h: u32) -> Image {
    assert!(r.ok, "{}", r.text);
    png_rgb(dir, &r.images[k].data, w, h)
}

fn watch_frames(e: &mut Engine, target: &str, times: &[&str]) -> Reply {
    let req = cinecut_engine::WatchReq {
        target: target.into(),
        mode: Some("frames".into()),
        times: Some(times.iter().map(|t| json!(t)).collect()),
        size: Some(320),
        format: Some("png".into()),
        ..cinecut_engine::WatchReq::default()
    };
    e.watch(&req, &CancelToken::new())
}

/// V1: a clip of red footage with an effect that greys its picture and draws a green box; V2: a
/// clip of blue footage, cropped to its middle half, scaled, placed and fading in, with the same
/// effect; and a clip with the effect that is not placed.
const MARKED: &str = r##"project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
effect marked(s=0) {
  picture | grade(saturation=s)
  draw("""<svg viewBox="0 0 {w} {h}"><rect x="0" y="{h - 40}" width="60" height="40" fill="#00ff00"/></svg>""")
}
a = red | trim(1s, 2s) | marked()
timeline(a)
pip = place(blue | trim(0, 1s) | transform(scale=0.5, pos=(0.7, 0.7), crop=(0.25, 0, 0.25, 0)) | fade_in(0.5s) | marked(), at=0s, track="V2")
loose = red | trim(0, 1s) | marked()"##;

#[test]
fn watch_shows_a_clip_with_its_effects_as_renders_paint_it() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = media_dir("clip-effects");
    let mut e = engine(&dir, None);
    ok(&mut e, MARKED);
    // V1: the clip's own frame 15 (source frame 45), greyed, the box drawn over it.
    let r = watch_frames(&mut e, "a", &["0.5s"]);
    assert!(
        r.text.contains("a with its effects (marked) as on V1 "),
        "{}",
        r.text
    );
    assert!(
        r.text.contains(
            "the clip alone, fitted into the frame: the timeline's scale, position, opacity and fades are not in it"
        ),
        "{}",
        r.text
    );
    assert!(r.text.contains("red 00:01.500 frame 15"), "{}", r.text);
    let img = watched(&dir, &r, 0, 320, 180);
    assert_eq!(common::read_framecode(&img), 45);
    let [red, g, b] = img.get(160, 135);
    assert!(
        red.abs_diff(g) <= 4 && g.abs_diff(b) <= 4 && g > 40,
        "greyed: {:?}",
        [red, g, b]
    );
    near(img.get(30, 165), [0, 255, 0], 30, "the box");
    // The same frame as a final render shows it (through its encoder), left of the overlay and
    // below the caption.
    export(&mut e, "final", "marked.mp4", None);
    let rendered = &frames(&dir.join("marked.mp4"))[15];
    let (mut sum, mut count) = (0u64, 0u64);
    for y in 40..180 {
        for x in 0..140 {
            let (p, q) = (img.get(x, y), rendered.get(x, y));
            sum += p
                .iter()
                .zip(q)
                .map(|(a, b)| u64::from(a.abs_diff(b)))
                .sum::<u64>();
            count += 3;
        }
    }
    let d = sum as f64 / count as f64;
    assert!(d < 3.0, "watch and the render differ by {d:.2} on average");

    // V2: alpha, cropped and fitted into the frame, transparent (grey) around it, no fade, no
    // scale: frame 0 is all there.
    let r = watch_frames(&mut e, "pip", &["0s"]);
    assert!(
        r.text.contains(
            "pip with its effects (marked) as on V2 00:00.000-00:01.000 frames, drawn on grey"
        ),
        "{}",
        r.text
    );
    let img = watched(&dir, &r, 0, 320, 180);
    near(img.get(40, 90), [128, 128, 128], 4, "transparent around it");
    near(
        img.get(280, 90),
        [128, 128, 128],
        4,
        "transparent around it",
    );
    let [x, y, z] = img.get(160, 135);
    assert!(
        x < 60 && x.abs_diff(z) <= 4 && y.abs_diff(z) <= 4,
        "greyed blue: {:?}",
        [x, y, z]
    );
    near(
        img.get(30, 165),
        [0, 255, 0],
        30,
        "the box over transparency",
    );

    // Not placed: as on V1. Sheets, frames outside the clip, its sound.
    let r = watch_frames(&mut e, "loose", &["0.2s"]);
    assert!(r.text.contains("as on V1, not placed"), "{}", r.text);
    let sheet = e.watch(
        &cinecut_engine::WatchReq {
            target: "a".into(),
            n: Some(4),
            ..cinecut_engine::WatchReq::default()
        },
        &CancelToken::new(),
    );
    assert!(sheet.ok && sheet.images.len() == 1, "{}", sheet.text);
    assert_eq!(sheet.data["frames"].as_array().map(Vec::len), Some(4));
    let r = watch_frames(&mut e, "a", &["1.5s"]);
    assert!(
        !r.ok
            && r.text
                .contains("00:01.500 is outside clip 'a' (it lasts 00:01.000)"),
        "{}",
        r.text
    );
    let sound = e.watch(
        &cinecut_engine::WatchReq {
            target: "a".into(),
            mode: Some("audio".into()),
            ..cinecut_engine::WatchReq::default()
        },
        &CancelToken::new(),
    );
    assert!(
        sound.ok && sound.text.starts_with("a audio"),
        "{}",
        sound.text
    );

    // With a proxy (it fits: red is no larger than the frame): read from it, as previews are.
    let p = inspect(&mut e, "proxy", Some("red"));
    assert!(p.ok, "{}", p.text);
    let r = watch_frames(&mut e, "a", &["0.5s", "0s", "0.5s"]);
    assert!(
        r.text.contains("read from its proxy, as previews read it"),
        "{}",
        r.text
    );
    let codes: Vec<u32> = (0..3)
        .map(|k| common::read_framecode(&watched(&dir, &r, k, 320, 180)))
        .collect();
    assert_eq!(codes, [45, 30, 45]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_folder_of_a_killed_render_is_gone_after_the_next_render() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = media_dir("leftover");
    // As a killed render leaves it: its lock file free. And one without a lock file, fresh.
    let dead = dir.join(".short.mp4.4242-1.parts");
    std::fs::create_dir_all(&dead).unwrap();
    std::fs::write(dead.join("lock"), b"").unwrap();
    std::fs::write(dead.join("paint0.mkv"), vec![0u8; 1 << 20]).unwrap();
    let fresh = dir.join(".short.mp4.4242-2.parts");
    std::fs::create_dir_all(&fresh).unwrap();
    let mut e = engine(&dir, None);
    ok(
        &mut e,
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\ntimeline(red | trim(0, 0.5s))",
    );
    export(&mut e, "final", "short.mp4", None);
    assert!(!dead.exists(), "the killed render's folder is gone");
    assert!(fresh.exists(), "a fresh folder without a lock stays");
    let hidden: Vec<String> = leftovers(&dir, &[])
        .into_iter()
        .filter(|n| n.starts_with(".short.mp4."))
        .collect();
    assert_eq!(hidden, [".short.mp4.4242-2.parts"]);
    let _ = std::fs::remove_dir_all(dir);
}
