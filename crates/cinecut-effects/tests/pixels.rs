//! What drawings look like: golden hashes of pixels (the same on every platform CI runs on),
//! previews that are the same composition, the same bytes from every thread, and frames of
//! effects with their layers.
//!
//! `CINECUT_FX_PNG_DIR=/some/dir` writes every picture drawn here as a PNG, to look at.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

use cinecut_effects::{Canvas, Library, Painter, check, draw};
use cinecut_lang::fx::{Drawn, Effect, Files, Stage, font_ref, image_ref};
use cinecut_model::fx::ImageFile;
use cinecut_model::text::FontFile;
use cinecut_model::time::{FLICKS, Rate, Time};
use std::collections::BTreeMap;
use std::sync::Arc;

const NS: &str = r#"xmlns="http://www.w3.org/2000/svg""#;
const FRAME: (u32, u32) = (320, 180);

fn picture() -> ImageFile {
    ImageFile {
        path: "/pictures/checker.png".into(),
        fingerprint: "0000000000000c0c-60".into(),
        width: 8,
        height: 8,
    }
}

fn photo() -> ImageFile {
    ImageFile {
        path: "/pictures/testsrc.jpg".into(),
        fingerprint: "00000000000003a8-398".into(),
        width: 48,
        height: 32,
    }
}

fn title_font() -> FontFile {
    FontFile {
        path: "/fonts/Title-Bold.ttf".into(),
        fingerprint: "00000000000000ab-1f".into(),
        face: 0,
        name: "Title Bold".into(),
    }
}

/// An 8x8 checker of half-transparent red and opaque white, as a PNG with straight alpha.
fn checker() -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, 8, 8);
    enc.set_color(png::ColorType::Rgba);
    let mut wr = enc.write_header().unwrap();
    let px: Vec<u8> = (0..64)
        .flat_map(|i| {
            if (i % 8 + i / 8) % 2 == 0 {
                [220, 30, 40, 128]
            } else {
                [255, 255, 255, 255]
            }
        })
        .collect();
    wr.write_image_data(&px).unwrap();
    wr.finish().unwrap();
    out
}

fn library() -> Library {
    let mut lib = Library::new();
    let bold = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../assets/fonts/Inter-Bold.ttf"
    ))
    .unwrap();
    lib.add_font(&title_font(), bold).unwrap();
    lib.add_image(&picture(), checker()).unwrap();
    let jpeg = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/testsrc.jpg"
    ))
    .unwrap();
    lib.add_image(&photo(), jpeg).unwrap();
    lib
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Writes a canvas as a PNG (straight alpha) when `CINECUT_FX_PNG_DIR` is set.
fn keep(name: &str, c: &Canvas) {
    let Some(dir) = std::env::var_os("CINECUT_FX_PNG_DIR") else {
        return;
    };
    let path = std::path::Path::new(&dir).join(format!("{name}.png"));
    let file = std::fs::File::create(&path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), c.w, c.h);
    enc.set_color(png::ColorType::Rgba);
    let mut wr = enc.write_header().unwrap();
    let straight: Vec<u8> =
        c.px.as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, a]| {
                let un = |v: u8| match u32::from(a) {
                    0 => 0,
                    a => ((u32::from(v) * 255 + a / 2) / a).min(255) as u8,
                };
                [un(r), un(g), un(b), a]
            })
            .collect();
    wr.write_image_data(&straight).unwrap();
}

fn drawn(body: &str) -> Drawn {
    Drawn::new(format!("<svg {NS}>{body}</svg>"))
}

fn render(lib: &Library, d: &Drawn, frame: (u32, u32), size: (u32, u32)) -> Canvas {
    let mut c = Canvas::new(size.0, size.1);
    if let Err(e) = draw(d, lib, frame, &mut c) {
        panic!("{}:{}: {}", e.place.span.line, e.place.span.col, e.message);
    }
    c
}

fn goldens() -> Vec<(&'static str, String)> {
    let r = image_ref(&picture());
    let jpg = image_ref(&photo());
    let font = font_ref(&title_font());
    vec![
        (
            "text_cyrillic",
            format!(
                r##"<rect width="320" height="180" fill="#14213d"/>
<text x="16" y="70" font-size="40" font-weight="700" fill="#fca311">Привет, мир!</text>
<text x="16" y="120" font-size="24" fill="#e5e5e5">Ёжик <tspan font-weight="500">в тумане</tspan> — 1977</text>
<text x="16" y="160" font-family="{font}" font-size="22" fill="#fff" letter-spacing="2">FILE FONT</text>"##
            ),
        ),
        (
            "gradients",
            r##"<defs>
<linearGradient id="a" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#ff006e"/><stop offset="0.5" stop-color="#8338ec" stop-opacity="0.6"/><stop offset="1" stop-color="#3a86ff"/></linearGradient>
<radialGradient id="b" cx="0.5" cy="0.5" r="0.5" fx="0.35" fy="0.35"><stop offset="0" stop-color="#fff"/><stop offset="1" stop-color="#ffbe0b" stop-opacity="0"/></radialGradient>
</defs>
<rect x="10" y="10" width="180" height="160" rx="16" fill="url(#a)"/>
<circle cx="230" cy="90" r="70" fill="url(#b)" stroke="#fb5607" stroke-width="4"/>"##
                .to_string(),
        ),
        (
            "filters",
            r##"<filter id="soft" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="6"/></filter>
<filter id="shadow" x="-20%" y="-20%" width="160%" height="160%"><feDropShadow dx="6" dy="6" stdDeviation="3" flood-color="#000" flood-opacity="0.7"/></filter>
<rect width="320" height="180" fill="#e9edc9"/>
<circle cx="80" cy="90" r="45" fill="#d62828" filter="url(#soft)"/>
<rect x="170" y="45" width="110" height="90" rx="8" fill="#003049" filter="url(#shadow)"/>
<text x="180" y="100" font-size="20" font-weight="600" fill="#fff" filter="url(#shadow)">Shadow</text>"##
                .to_string(),
        ),
        (
            "masks",
            r##"<defs>
<linearGradient id="fade"><stop offset="0" stop-color="#fff"/><stop offset="1" stop-color="#000"/></linearGradient>
<mask id="m"><rect width="320" height="180" fill="url(#fade)"/></mask>
<clipPath id="c"><circle cx="240" cy="90" r="60"/><rect x="20" y="130" width="120" height="30"/></clipPath>
</defs>
<rect width="320" height="180" fill="#2a9d8f" mask="url(#m)"/>
<g clip-path="url(#c)"><rect width="320" height="180" fill="#e76f51"/><text x="190" y="100" font-size="30" font-weight="700" fill="#264653">CLIP</text></g>"##
                .to_string(),
        ),
        (
            "pictures",
            format!(
                r##"<rect width="320" height="180" fill="#333"/>
<image href="{r}" x="10" y="10" width="160" height="160" style="image-rendering: pixelated"/>
<image href="{r}" x="180" y="10" width="64" height="64" opacity="0.5"/>
<image href="{jpg}" x="180" y="90" width="120" height="80" preserveAspectRatio="xMidYMid slice"/>"##
            ),
        ),
        (
            // Rotation as numbers computed beforehand (cos 30° and sin 30°), not rotate(): the
            // trigonometry of the C library differs between platforms.
            "rotation",
            r##"<rect width="320" height="180" fill="#fff"/>
<g transform="matrix(0.8660254 0.5 -0.5 0.8660254 120 10)">
<rect width="120" height="60" fill="#06d6a0" stroke="#073b4c" stroke-width="3" stroke-dasharray="12 6"/>
<text x="10" y="40" font-size="24" font-weight="600" fill="#073b4c">Tilted</text>
</g>
<path d="M20 160 C 60 100, 100 200, 140 140 S 220 120, 300 160" fill="none" stroke="#ef476f" stroke-width="5" stroke-linecap="round"/>"##
                .to_string(),
        ),
    ]
}

/// Hashes of the pixels, measured on macOS arm64; CI checks them on Linux x86_64.
const GOLDEN: &[(&str, u64)] = &[
    ("text_cyrillic", 0xb282800a72c9a4e9),
    ("gradients", 0xf7f3a1dfca83e03f),
    ("filters", 0x4e9839c969c3bd8f),
    ("masks", 0x978672f8704616a8),
    ("pictures", 0x67f0e3d0710f95f1),
    ("rotation", 0xaaba807f3f69f9d9),
];

#[test]
fn golden_pictures() {
    let lib = library();
    let mut wrong = Vec::new();
    for (name, body) in goldens() {
        let c = render(&lib, &drawn(&body), FRAME, FRAME);
        keep(name, &c);
        let got = fnv(&c.px);
        let want = GOLDEN.iter().find(|g| g.0 == name).map_or(0, |g| g.1);
        if got != want {
            wrong.push(format!("    (\"{name}\", 0x{got:016x}),"));
        }
    }
    assert!(
        wrong.is_empty(),
        "pixels changed (set CINECUT_FX_PNG_DIR to look at them); now:\n{}",
        wrong.join("\n")
    );
}

/// A preview is the same composition drawn smaller: a third of the frame against the full
/// frame scaled down by averaging 3x3 pixels.
#[test]
fn previews_are_the_same_composition() {
    let lib = library();
    for (name, body) in goldens() {
        // The same drawing on a frame three times as large: units are the frame's pixels, so it
        // uses a viewBox of the small frame.
        let d = Drawn::new(format!("<svg {NS} viewBox=\"0 0 320 180\">{body}</svg>"));
        let big = render(&lib, &d, (960, 540), (960, 540));
        let small = render(&lib, &d, (960, 540), (320, 180));
        keep(&format!("{name}_preview"), &small);
        let mut total = 0u64;
        let mut far = 0usize;
        for y in 0..180usize {
            for x in 0..320usize {
                for ch in 0..4 {
                    let mut sum = 0u32;
                    for dy in 0..3 {
                        for dx in 0..3 {
                            sum += u32::from(big.px[((y * 3 + dy) * 960 + x * 3 + dx) * 4 + ch]);
                        }
                    }
                    let avg = (sum + 4) / 9;
                    let d = avg.abs_diff(u32::from(small.px[(y * 320 + x) * 4 + ch]));
                    total += u64::from(d);
                    if d > 48 {
                        far += 1;
                    }
                }
            }
        }
        let mean = total as f64 / (320.0 * 180.0 * 4.0);
        let far = far as f64 / (320.0 * 180.0 * 4.0);
        assert!(
            mean < 2.0 && far < 0.01,
            "{name}: mean difference {mean:.2}, {:.2}% far",
            far * 100.0
        );
    }
}

/// Without a viewBox the units are the frame's pixels, whatever the drawing holds: a small
/// rectangle in a corner stays there (the parser alone would size the root by its content and
/// the fit would blow the corner up to the whole frame).
#[test]
fn a_root_without_viewbox_is_the_frame() {
    let lib = library();
    let alpha = |c: &Canvas, x: u32, y: u32| c.px[((y * c.w + x) * 4 + 3) as usize];
    for attrs in [
        "",
        r#"width="100%" height="100%""#,
        r#"width="320" height="180""#,
    ] {
        let d = Drawn::new(format!(
            r##"<svg {NS} {attrs}><rect x="10" y="20" width="16" height="8" fill="#fff"/></svg>"##
        ));
        let c = render(&lib, &d, FRAME, FRAME);
        assert_eq!(alpha(&c, 10, 20), 255, "{attrs}");
        assert_eq!(alpha(&c, 25, 27), 255, "{attrs}");
        assert_eq!(alpha(&c, 26, 20), 0, "{attrs}");
        assert_eq!(alpha(&c, 10, 28), 0, "{attrs}");
        assert_eq!(alpha(&c, 9, 20), 0, "{attrs}");
        // A preview is the same composition, smaller.
        let small = render(&lib, &d, FRAME, (160, 90));
        assert_eq!(alpha(&small, 5, 10), 255, "{attrs}");
        assert_eq!(alpha(&small, 13, 10), 0, "{attrs}");
    }
}

/// Figures of Inter have their own widths, and the renderer applies no OpenType features. The
/// way the check's message gives, one x per character centred, keeps a running timecode in its
/// place: the columns right of a changed digit stay the same.
#[test]
fn a_running_number_keeps_its_place_with_one_x_per_character() {
    let lib = Arc::new(Library::new());
    // The pixels right of column `from` at time `at`.
    let tail = |body: &str, at: Time, from: usize| {
        let source = format!("effect tc() {{\n  draw(\"\"\"<svg>{body}</svg>\"\"\")\n}}");
        let p = painter(&source, lib.clone(), FRAME);
        let mut c = Canvas::new(FRAME.0, FRAME.1);
        p.paint(at, &mut c).unwrap();
        let w = FRAME.0 as usize * 4;
        c.px.chunks(w)
            .flat_map(|r| r[from * 4..].to_vec())
            .collect::<Vec<u8>>()
    };
    // "00:00:00:00" and "00:00:01:00": only the 8th character changes, from 0 to 1.
    let (zero, one) = (Time::ZERO, seconds(1.0));
    let placed = r##"<text x="{for i in range(11)}{100 + 18 * i} {end}" y="100" font-size="24" text-anchor="middle" fill="#fff">{timecode(t)}</text>"##;
    // The 8th character is centred at 226, the 9th at 244.
    assert!(tail(placed, zero, 236) == tail(placed, one, 236));
    assert!(
        tail(placed, zero, 0) != tail(placed, one, 0),
        "the digit changed"
    );
    // Without it, the characters after the narrower 1 move left.
    let plain = r##"<text x="100" y="100" font-size="24" fill="#fff">{timecode(t)}</text>"##;
    assert!(tail(plain, zero, 190) != tail(plain, one, 190));
}

#[test]
fn every_thread_draws_the_same_bytes() {
    let lib = Arc::new(library());
    let all = goldens();
    let reference: Vec<Vec<u8>> = all
        .iter()
        .map(|(_, b)| render(&lib, &drawn(b), FRAME, FRAME).px)
        .collect();
    std::thread::scope(|s| {
        for _ in 0..2 {
            let lib = lib.clone();
            let all = &all;
            let reference = &reference;
            s.spawn(move || {
                for (i, (name, b)) in all.iter().enumerate().rev() {
                    let c = render(&lib, &drawn(b), FRAME, FRAME);
                    assert!(c.px == reference[i], "{name} differs on another thread");
                }
            });
        }
    });
}

fn stage(frames: i64) -> Stage {
    Stage {
        width: FRAME.0,
        height: FRAME.1,
        fps: Rate { num: 25, den: 1 },
        frames,
    }
}

fn seconds(s: f64) -> Time {
    Time((s * FLICKS as f64).round() as i64)
}

fn painter(source: &str, lib: Arc<Library>, size: (u32, u32)) -> Painter {
    let effect = Effect::compile(source, &Files::default())
        .unwrap_or_else(|e| panic!("{}: {}", e.place, e.message));
    let bound = effect.bind(&BTreeMap::new(), stage(50)).unwrap();
    Painter::new(bound, lib, size)
}

#[test]
fn frames_of_an_effect() {
    let lib = Arc::new(library());
    let source = r##"effect lower_third(name="Анна Петрова") {
  k = ease_out(t, 0s, 0.5s)
  fill("#00000000")
  draw("""<svg viewBox="0 0 {w} {h}">
<rect x="{lerp(-200, 16, k)}" y="120" width="200" height="44" rx="6" fill="#1d3557"/>
<text x="{lerp(-190, 26, k)}" y="150" font-size="22" font-weight="600" fill="#f1faee">{name}</text>
</svg>""") | opacity(k)
}"##;
    let p = painter(source, lib.clone(), FRAME);
    let mut first = Canvas::default();
    p.paint(Time(0), &mut first).unwrap();
    assert!(first.px.iter().all(|&b| b == 0), "invisible at the start");
    let mut late = Canvas::default();
    p.paint(seconds(1.0), &mut late).unwrap();
    keep("lower_third_1s", &late);
    assert_eq!((late.w, late.h), FRAME);
    // After the motion the frames stand still: the same pixels as a fresh drawing of that SVG.
    let mut again = Canvas::default();
    for _ in 0..3 {
        p.paint(seconds(1.2), &mut again).unwrap();
        assert!(again.px == late.px);
    }
    let still = Drawn::new(
        r##"<svg viewBox="0 0 320 180">
<rect x="16" y="120" width="200" height="44" rx="6" fill="#1d3557"/>
<text x="26" y="150" font-size="22" font-weight="600" fill="#f1faee">Анна Петрова</text>
</svg>"##
            .to_string(),
    );
    assert!(render(&lib, &still, FRAME, FRAME).px == late.px);
    // Threads share a painter and get the same frames.
    let times: Vec<Time> = (0..20).map(|f| seconds(f64::from(f) / 25.0)).collect();
    let alone: Vec<Vec<u8>> = times
        .iter()
        .map(|&t| {
            let mut c = Canvas::default();
            p.paint(t, &mut c).unwrap();
            c.px
        })
        .collect();
    std::thread::scope(|s| {
        for _ in 0..2 {
            let (p, times, alone) = (&p, &times, &alone);
            s.spawn(move || {
                for (i, &t) in times.iter().enumerate().rev() {
                    let mut c = Canvas::default();
                    p.paint(t, &mut c).unwrap();
                    assert!(c.px == alone[i], "frame {i}");
                }
            });
        }
    });
    assert!(check(&p_bound(source), &lib, seconds(0.3)).is_ok());
}

fn p_bound(source: &str) -> cinecut_lang::fx::Bound {
    Effect::compile(source, &Files::default())
        .unwrap()
        .bind(&BTreeMap::new(), stage(50))
        .unwrap()
}

#[test]
fn fills_opacity_and_grades() {
    let lib = Arc::new(library());
    let p = painter(
        r##"effect tint() {
  fill("#ff0000")
  fill("#0000ff") | opacity(0.5)
}"##,
        lib.clone(),
        (4, 2),
    );
    let mut c = Canvas::default();
    p.paint(Time(0), &mut c).unwrap();
    assert_eq!(&c.px[..4], &[127, 0, 128, 255]);
    let p = painter(
        r##"effect grey() {
  fill("#80402080") | grade(saturation=0)
}"##,
        lib,
        (2, 2),
    );
    p.paint(Time(0), &mut c).unwrap();
    // Straight #804020 graded to grey by BT.709 luma, then premultiplied by 128/255.
    let y = (0.2126 * 128.0 + 0.7152 * 64.0 + 0.0722 * 32.0) / 255.0;
    let grey = ((y * 255.0f64).round() * 128.0 / 255.0).round() as u8;
    assert_eq!(&c.px[..4], &[grey, grey, grey, 128]);
}

#[test]
fn errors_of_drawings_point_into_the_template() {
    let lib = Arc::new(library());
    let source =
        "effect bad() {\n  draw(\"\"\"<svg>\n<rect fil=\"red\" width=\"{w}\"/>\n</svg>\"\"\")\n}";
    let p = painter(source, lib.clone(), FRAME);
    let e = p.paint(Time(0), &mut Canvas::default()).unwrap_err();
    assert!(e.message.contains("did you mean fill?"), "{}", e.message);
    assert_eq!(
        (e.place.span.line, e.place.span.col),
        (3, 7),
        "{}",
        e.message
    );
    let e = check(&p_bound(source), &lib, Time(0)).unwrap_err();
    assert_eq!(
        (e.place.span.line, e.place.span.col),
        (3, 7),
        "{}",
        e.message
    );
}

/// Text measured through the library is the width drawings lay out.
#[test]
fn text_is_measured_as_it_is_drawn() {
    use cinecut_lang::fx::TextMeasure;
    let lib = library();
    let w = lib.width("Привет", 40.0, 700, None).unwrap();
    let w2 = lib.width("Привет", 80.0, 700, None).unwrap();
    assert!(w > 100.0 && w < 200.0, "{w}");
    assert!((w2 - 2.0 * w).abs() < 0.5, "{w} {w2}");
    assert!(lib.width("Привет", 40.0, 400, None).unwrap() < w);
    let f = lib.width("Привет", 40.0, 400, Some(&title_font())).unwrap();
    assert!((f - w).abs() < 0.01, "the file is Inter Bold: {f} {w}");
    let e = lib.width("中", 40.0, 400, None).unwrap_err();
    assert!(e.contains("\"中\" (U+4E2D)"), "{e}");
    let e = lib.width("a", 40.0, 300, None).unwrap_err();
    assert!(e.contains("weights 400, 500, 600 and 700"), "{e}");
}
