//! Shapes too small or too thin to be seen never stop a frame, at whatever size it is drawn:
//! whether a frame can be drawn does not depend on that size. What the renderer cannot draw and
//! could be seen is refused at every size.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

use cinecut_effects::{Canvas, Library, draw};
use cinecut_lang::fx::{Drawn, image_ref};
use cinecut_model::fx::ImageFile;

const NS: &str = r#"xmlns="http://www.w3.org/2000/svg""#;
/// The frame: a drawing's units.
const FRAME: (u32, u32) = (1920, 1080);
/// The sizes frames are drawn at: the lint's small frames and 1080p.
const SMALL_AND_FULL: [u32; 2] = [160, 1920];

fn small() -> ImageFile {
    ImageFile {
        path: "/pictures/small.png".into(),
        fingerprint: "00000000000000a1-40".into(),
        width: 4,
        height: 4,
    }
}

fn large() -> ImageFile {
    ImageFile {
        path: "/pictures/large.png".into(),
        fingerprint: "00000000000000a2-41".into(),
        width: 2000,
        height: 2000,
    }
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    let mut wr = enc.write_header().unwrap();
    wr.write_image_data(&vec![200u8; (w * h * 4) as usize])
        .unwrap();
    wr.finish().unwrap();
    out
}

fn library() -> Library {
    let mut lib = Library::new();
    lib.add_image(&small(), png(4, 4)).unwrap();
    lib.add_image(&large(), png(2000, 2000)).unwrap();
    lib
}

/// Draws `body` (inside `<svg>`, on line 2) at `width` pixels wide: the error's message and
/// line:col, if any.
fn drawn(lib: &Library, body: &str, width: u32) -> Result<Canvas, (String, u32, u32)> {
    let svg = format!("<svg {NS}>\n{body}\n</svg>");
    let mut c = Canvas::new(width, width * FRAME.1 / FRAME.0);
    draw(&Drawn::new(svg), lib, FRAME, &mut c)
        .map(|()| c)
        .map_err(|e| (e.message, e.place.span.line, e.place.span.col))
}

#[track_caller]
fn draws_at_every_size(lib: &Library, body: &str) -> Vec<Canvas> {
    SMALL_AND_FULL
        .iter()
        .map(|&w| match drawn(lib, body, w) {
            Ok(c) => c,
            Err(e) => panic!("at {w} px wide: {e:?}\n{body}"),
        })
        .collect()
}

#[track_caller]
fn refused_at_every_size(lib: &Library, body: &str, says: &str) -> (u32, u32) {
    let all: Vec<_> = SMALL_AND_FULL
        .iter()
        .map(|&w| match drawn(lib, body, w) {
            Ok(_) => panic!("drawn at {w} px wide:\n{body}"),
            Err((m, line, col)) => {
                assert!(
                    m.contains(says),
                    "at {w} px wide: {m}\ndoes not say: {says}"
                );
                (line, col)
            }
        })
        .collect();
    assert!(all.windows(2).all(|p| p[0] == p[1]), "{all:?}");
    all[0]
}

fn alpha(c: &Canvas) -> u64 {
    c.px.as_chunks::<4>()
        .0
        .iter()
        .map(|p| u64::from(p[3]))
        .sum()
}

/// Kinds of shapes of size `s` (in the frame's pixels), at a position between pixels.
fn kinds(s: f64) -> Vec<String> {
    let h = s / 2.0;
    let (x, y) = (100.37, 200.71);
    let picture = image_ref(&small());
    let gradient = r#"<linearGradient id="g"><stop offset="0" stop-color="white"/><stop offset="1" stop-color="red"/></linearGradient>"#;
    vec![
        format!(r#"<circle cx="{x}" cy="{y}" r="{h}" fill="white"/>"#),
        format!(r#"<rect x="{x}" y="{y}" width="{s}" height="{s}" fill="white"/>"#),
        format!(r#"<rect x="{x}" y="{y}" width="{s}" height="300" fill="white"/>"#),
        format!(r#"<rect x="{x}" y="{y}" width="{s}" height="{s}" rx="{h}" fill="white"/>"#),
        format!(r#"<ellipse cx="{x}" cy="{y}" rx="{h}" ry="{s}" fill="white"/>"#),
        format!(r#"<path d="M{x} {y} l{s} 0 l0 {s} z" fill="white"/>"#),
        format!(
            r#"<polygon points="{x},{y} {} {y} {x},{}" fill="white"/>"#,
            x + s,
            y + s
        ),
        format!(
            r#"<circle cx="{x}" cy="{y}" r="{h}" fill="none" stroke="white" stroke-width="{s}"/>"#
        ),
        format!(
            r#"<circle cx="{x}" cy="{y}" r="{h}" fill="white" stroke="white" stroke-width="30"/>"#
        ),
        format!(
            r#"<line x1="{x}" y1="{y}" x2="{}" y2="{y}" stroke="white" stroke-width="30"/>"#,
            x + s
        ),
        format!(
            r#"<line x1="{x}" y1="{y}" x2="{}" y2="{y}" stroke="white" stroke-width="30" stroke-linecap="round"/>"#,
            x + s
        ),
        format!(
            r#"<path d="M{x} {y} h{s}" stroke="white" stroke-width="30" stroke-dasharray="5 5"/>"#
        ),
        format!(
            r#"<line x1="{x}" y1="{y}" x2="900" y2="{}" stroke="white" stroke-width="{s}"/>"#,
            y + s
        ),
        format!(r#"<text x="{x}" y="{y}" font-size="{s}" fill="white">Ab 12</text>"#),
        format!(
            r#"<text x="{x}" y="{y}" font-size="{s}" fill="none" stroke="white" stroke-width="2">Ab</text>"#
        ),
        format!(r#"<defs>{gradient}</defs><circle cx="{x}" cy="{y}" r="{h}" fill="url(#g)"/>"#),
        format!(
            r#"<defs>{gradient}</defs><rect x="{x}" y="{y}" width="{s}" height="400" transform="rotate(30 {x} {y})" fill="url(#g)"/>"#
        ),
        format!(
            r#"<defs><linearGradient id="u" gradientUnits="userSpaceOnUse" x2="100" gradientTransform="rotate(30) scale({s})"><stop offset="0" stop-color="white"/><stop offset="1" stop-color="red"/></linearGradient></defs><rect x="100" y="100" width="500" height="500" fill="url(#u)"/>"#
        ),
        format!(
            r#"<defs><clipPath id="c"><circle cx="{x}" cy="{y}" r="{h}"/></clipPath></defs><rect width="400" height="400" fill="white" clip-path="url(#c)"/>"#
        ),
        format!(
            r#"<defs><mask id="m"><circle cx="{x}" cy="{y}" r="{h}" fill="white"/></mask></defs><rect width="400" height="400" fill="white" mask="url(#m)"/>"#
        ),
        format!(r#"<g opacity="0.5"><circle cx="{x}" cy="{y}" r="{h}" fill="white"/></g>"#),
        format!(
            r#"<defs><filter id="f"><feGaussianBlur stdDeviation="4"/></filter></defs><circle cx="{x}" cy="{y}" r="{h}" fill="white" filter="url(#f)"/>"#
        ),
        format!(
            r#"<g transform="translate({x} {y}) scale({s})"><circle r="50" fill="white"/><text font-size="40" fill="white">Ab</text></g>"#
        ),
        format!(r#"<image href="{picture}" x="{x}" y="{y}" width="{s}" height="{s}"/>"#),
        format!(
            r#"<image href="{}" x="{x}" y="{y}" width="{s}" height="{s}" transform="rotate(30 {x} {y})"/>"#,
            image_ref(&large())
        ),
    ]
}

#[test]
fn shapes_of_any_size_never_stop_a_frame() {
    let lib = library();
    let mut failed = Vec::new();
    // Sizes from 10^-6 to 1 pixel of the frame, two for every factor of ten.
    for i in 0..=12 {
        let s = 1e-6 * 10f64.powf(f64::from(i) / 2.0);
        for body in kinds(s) {
            for width in [160, 640, 1920] {
                if let Err(e) = drawn(&lib, &body, width) {
                    failed.push(format!("{width} px, size {s:e}: {e:?}\n  {body}"));
                }
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn dust_too_small_to_see_draws_at_160_and_1080p() {
    let lib = library();
    // A speck of r=0.0003 among others, as an effect's random dust gives it in one frame.
    let body = r#"<circle cx="1210.4" cy="610.2" r="0.0003" fill="white"/><circle cx="300" cy="300" r="6" fill="white"/>"#;
    let speck = r#"<circle cx="300" cy="300" r="6" fill="white"/>"#;
    let with = draws_at_every_size(&lib, body);
    let without = draws_at_every_size(&lib, speck);
    for (a, b) in with.iter().zip(&without) {
        assert!(alpha(a) > 0);
        assert_eq!(alpha(a), alpha(b), "a speck of r=0.0003 shows nothing");
    }
}

#[test]
fn a_stroke_around_nothing_draws_at_160_and_1080p() {
    let lib = library();
    // Text 0.00001 high with a stroke of 2: drawn as a hairline at 160 px, refused at 1080p
    // before.
    draws_at_every_size(
        &lib,
        r#"<text x="100" y="100" font-size="0.00001" fill="none" stroke="white" stroke-width="2">Ab</text>"#,
    );
    // A line of length 0 with butt caps is not stroked; one with round caps is a dot.
    let butt = draws_at_every_size(
        &lib,
        r#"<path d="M100 100 h0.00001" stroke="white" stroke-width="30"/>"#,
    );
    assert!(butt.iter().all(|c| alpha(c) == 0));
    let round = draws_at_every_size(
        &lib,
        r#"<path d="M100 100 h0" stroke="white" stroke-width="30" stroke-linecap="round"/>"#,
    );
    assert!(round.iter().all(|c| alpha(c) > 0));
}

#[test]
fn a_dashed_line_of_length_0() {
    let lib = library();
    // A dashed line growing from 0, at its first frame: nothing by the SVG rules.
    draws_at_every_size(
        &lib,
        r#"<line x1="100" y1="100" x2="100" y2="100" stroke="white" stroke-width="30" stroke-dasharray="5 5"/>"#,
    );
    // With round caps its caps would be left out: refused at every size, at the element (its
    // id).
    let at = refused_at_every_size(
        &lib,
        r#"<rect width="9" height="9"/><path id="d" d="M100 100 h0" stroke="white" stroke-width="30" stroke-linecap="round" stroke-dasharray="5 5"/>"#,
        "a dashed stroke with round or square caps on a path of length 0",
    );
    assert_eq!(at, (2, 35));
}

#[test]
fn squeezed_paints_and_pictures_too_small_to_see_draw_at_160_and_1080p() {
    let lib = library();
    // A gradient squeezed to 0.00001 with a rotation: its transform cannot be inverted at 160
    // px; a pattern whose transform has no inverse at all; a 2000-pixel picture 0.01 wide.
    draws_at_every_size(
        &lib,
        r#"<defs><linearGradient id="u" gradientUnits="userSpaceOnUse" x2="100" gradientTransform="rotate(30) scale(0.00001)"><stop offset="0" stop-color="white"/><stop offset="1" stop-color="red"/></linearGradient></defs><rect x="100" y="100" width="500" height="500" fill="url(#u)"/>"#,
    );
    draws_at_every_size(
        &lib,
        r#"<defs><pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse" patternTransform="rotate(30) scale(0 1)"><rect width="5" height="5" fill="white"/></pattern></defs><rect x="100" y="100" width="500" height="500" fill="url(#p)"/>"#,
    );
    draws_at_every_size(
        &lib,
        &format!(
            r#"<image href="{}" x="100" y="100" width="0.01" height="0.01" transform="rotate(30 100 100)"/>"#,
            image_ref(&large())
        ),
    );
}

#[test]
fn shapes_that_cross_the_frame_from_far_away() {
    let lib = library();
    // The renderer's arithmetic overflows past 10^9 pixels: such a shape was drawn at 160 px
    // and stopped the renderer at 1080p (or the other way round). Refused at every size, with
    // the element and the limit.
    let says = "frame widths from it; the renderer draws at most 1000 frame widths away";
    let at = refused_at_every_size(
        &lib,
        r#"<rect id="huge" x="-1e9" y="-1e9" width="2e9" height="2e9" fill="white"/>"#,
        "the shape #huge crosses the frame and reaches 520833 frame widths from it",
    );
    assert_eq!(at, (2, 7));
    refused_at_every_size(
        &lib,
        r#"<line x1="-1e12" y1="5" x2="1e12" y2="500" stroke="white" stroke-width="3"/>"#,
        says,
    );
    refused_at_every_size(
        &lib,
        r#"<g transform="scale(1e12)"><circle r="1" fill="white"/></g>"#,
        says,
    );
    refused_at_every_size(
        &lib,
        r#"<text id="far" x="-10" y="100" font-size="40" transform="scale(1e9 1)" fill="white">Ab</text>"#,
        "the text #far crosses the frame",
    );
    // Far shapes that do not cross it are never drawn, and closer ones are drawn.
    draws_at_every_size(
        &lib,
        r#"<rect x="1e12" y="0" width="10" height="10" fill="white"/><rect x="2e7" y="0" width="1e30" height="500" fill="white"/>"#,
    );
    let near = draws_at_every_size(
        &lib,
        r#"<rect x="-1e6" y="-1e6" width="2e6" height="2e6" fill="white"/>"#,
    );
    assert!(near.iter().all(|c| alpha(c) == 255 * c.px.len() as u64 / 4));
    // Ordinary large shapes: a ring grown to 20 frame widths (its band through the frame), a strip 50 frames long scrolled
    // halfway, a radial wedge of radius w + h, as a countdown draws it.
    let (w, h) = (f64::from(FRAME.0), f64::from(FRAME.1));
    let large = [
        format!(
            r#"<circle cx="{}" cy="{}" r="{}" fill="none" stroke="white" stroke-width="{}"/>"#,
            w / 2.0 - 20.0 * w,
            h / 2.0,
            20.0 * w,
            0.6 * w
        ),
        format!(
            r#"<g transform="translate({} 0)"><rect width="{}" height="{}" fill="white"/></g>"#,
            -25.0 * w,
            50.0 * w,
            h / 3.0
        ),
        format!(
            r#"<path d="M{cx} {cy} L{cx} {top} A{r} {r} 0 1 1 {x2} {y2} Z" fill="white"/>"#,
            cx = w / 2.0,
            cy = h / 2.0,
            top = h / 2.0 - (w + h),
            r = w + h,
            x2 = w / 2.0 - (w + h) * 0.6f64.sin(),
            y2 = h / 2.0 - (w + h) * 0.6f64.cos()
        ),
    ];
    for body in &large {
        let drawn = draws_at_every_size(&lib, body);
        assert!(drawn.iter().all(|c| alpha(c) > 0), "{body}");
    }
}
