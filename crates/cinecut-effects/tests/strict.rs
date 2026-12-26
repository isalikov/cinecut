//! The strict check: everything a drawing says is drawn, or the drawing is refused with a
//! message and the place it is about. And the limits, tested with documents the check refuses
//! (never by letting anything overflow).

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

use cinecut_effects::{Canvas, Library, check_drawing, draw};
use cinecut_lang::fx::{Drawn, font_ref, image_ref};
use cinecut_model::fx::ImageFile;
use cinecut_model::text::FontFile;

const FRAME: (u32, u32) = (320, 180);
const NS: &str = r#"xmlns="http://www.w3.org/2000/svg""#;

fn library() -> Library {
    let mut lib = Library::new();
    let bold = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../assets/fonts/Inter-Bold.ttf"
    ))
    .unwrap();
    lib.add_font(&title_font(), bold).unwrap();
    lib.add_image(&picture(), png(4, 4)).unwrap();
    lib
}

fn title_font() -> FontFile {
    FontFile {
        path: "/fonts/Title-Bold.ttf".into(),
        fingerprint: "00000000000000ab-1f".into(),
        face: 0,
        name: "Title Bold".into(),
    }
}

fn picture() -> ImageFile {
    ImageFile {
        path: "/pictures/logo.png".into(),
        fingerprint: "00000000000000cd-2e".into(),
        width: 4,
        height: 4,
    }
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    let mut wr = enc.write_header().unwrap();
    let px: Vec<u8> = (0..w * h)
        .flat_map(|i| [(i * 40) as u8, 200, 90, 255])
        .collect();
    wr.write_image_data(&px).unwrap();
    wr.finish().unwrap();
    out
}

/// The message and line:col of the refusal of `body` inside `<svg>` (on line 2).
fn refuse(body: &str) -> (String, u32, u32) {
    refuse_doc(&format!("<svg {NS}>\n{body}\n</svg>"))
}

fn refuse_doc(svg: &str) -> (String, u32, u32) {
    let lib = library();
    let drawn = Drawn::new(svg.to_string());
    match check_drawing(&drawn, &lib, FRAME) {
        Ok(()) => panic!("accepted:\n{svg}"),
        Err(e) => (e.message, e.place.span.line, e.place.span.col),
    }
}

fn accept(body: &str) {
    let svg = format!("<svg {NS}>\n{body}\n</svg>");
    let lib = library();
    if let Err(e) = check_drawing(&Drawn::new(svg.clone()), &lib, FRAME) {
        panic!(
            "refused at {}:{}: {}\n{svg}",
            e.place.span.line, e.place.span.col, e.message
        );
    }
}

/// Each case: the body, a piece of the message, and the column on line 2 it points at.
#[track_caller]
fn case(body: &str, says: &str, col: u32) {
    let (message, line, c) = refuse(body);
    assert!(
        message.contains(says),
        "the message for\n{body}\nis\n{message}\nand does not say\n{says}"
    );
    assert_eq!((line, c), (2, col), "the place of\n{message}\nin\n{body}");
}

#[test]
fn ordinary_drawings_pass() {
    accept(r##"<rect width="320" height="180" fill="#123"/>"##);
    accept(
        r##"<defs><linearGradient id="g"><stop offset="0" stop-color="#fff"/><stop offset="1" stop-color="#000" stop-opacity="0.5"/></linearGradient></defs>
<rect x="10" y="10" width="100" height="40" rx="6" fill="url(#g)" stroke="#fff" stroke-width="2"/>"##,
    );
    accept(
        r##"<text x="20" y="90" font-family="Inter" font-size="40" font-weight="600" fill="white">Привет, мир <tspan font-weight="700">Ünïcödé</tspan></text>"##,
    );
    accept(&format!(
        r##"<text x="20" y="90" font-family="'{}'" font-size="40">Title</text>"##,
        font_ref(&title_font())
    ));
    accept(&format!(
        r##"<image href="{}" x="0" y="0" width="40" height="40"/>"##,
        image_ref(&picture())
    ));
    accept(
        r##"<style>.a { fill: #f00; opacity: 0.5 } rect:first-child { stroke: blue }</style>
<g class="a"><rect width="10" height="10"/></g>"##,
    );
    accept(r##"<switch><g><rect width="10" height="10"/></g></switch>"##);
    accept(
        r##"<filter id="f"><feGaussianBlur stdDeviation="3" result="b"/><feOffset in="b" dx="2" dy="2"/></filter><circle cx="50" cy="50" r="20" filter="url(#f)"/>"##,
    );
    accept(r##"<title>A title</title><desc>ignored</desc><metadata>anything</metadata>"##);
    accept(r##"<g xml:space="preserve" style="fill: red; stroke-width: 2px"/>"##);
}

#[test]
fn xml_problems() {
    let (m, line, col) = refuse_doc(&format!("<!DOCTYPE svg [<!ENTITY x \"y\">]>\n<svg {NS}/>"));
    assert!(m.contains("<!DOCTYPE>"), "{m}");
    assert_eq!((line, col), (1, 1));
    case("<g><rect/></svg>", "not well-formed", 11);
    case(
        "<text font-family=\"Inter\">a&nbsp;b</text>",
        "&nbsp; is not defined",
        28,
    );
    case(
        "<use xlink:href=\"#a\"/>",
        "xmlns:xlink=\"http://www.w3.org/1999/xlink\"",
        6,
    );
    let (m, ..) = refuse_doc("");
    assert!(m.contains("empty"), "{m}");
    let (m, line, col) = refuse_doc(&format!("<g {NS}/>"));
    assert!(m.contains("starts with <svg>"), "{m}");
    assert_eq!((line, col), (1, 1));
}

#[test]
fn elements_that_are_not_drawn() {
    case("<sparkle/>", "<sparkle> is not an SVG element", 1);
    case(
        "<lineargradient id=\"g\"/>",
        "names are case-sensitive, write <linearGradient>",
        1,
    );
    case("<rectt/>", "did you mean <rect>?", 1);
    case(
        "<rect width=\"10\" height=\"10\"><animate attributeName=\"x\"/></rect>",
        "let values follow time with {…}",
        30,
    );
    case("<script>alert(1)</script>", "<script> is not drawn", 1);
    case("<foreignObject/>", "<foreignObject> is not drawn", 1);
    case("<x:thing xmlns:x=\"urn:x\"/>", "<x:thing> is not SVG", 1);
    case(
        "<linearGradient id=\"g\"><rect/></linearGradient>",
        "<linearGradient> holds <stop> elements only",
        24,
    );
    case(
        "<clipPath id=\"c\"><line x2=\"5\"/></clipPath>",
        "<line> inside <clipPath> is not drawn",
        18,
    );
    case(
        "<switch><rect/><circle/></switch>",
        "draws only its first child",
        1,
    );
    case(
        "<g>hello</g>",
        "text outside <text> is not drawn: \"hello\"",
        4,
    );
    case("<use/>", "<use> without href draws nothing", 1);
    case(
        "<rect width=\"10\"/>",
        "<rect> without height is not drawn",
        1,
    );
    case("<circle cx=\"10\"/>", "<circle> without r is not drawn", 1);
    // Sizes of zero are invisible by their own numbers: a bar that grows from nothing.
    accept(
        "<rect width=\"0\" height=\"10\" fill=\"red\"/><circle r=\"0\"/>\
         <image href=\"image:00000000000000cd-2e\" width=\"0\" height=\"0\"/>\
         <polyline points=\"1 1\" stroke=\"red\"/>",
    );
}

#[test]
fn attributes_that_are_not_drawn() {
    case("<rect fil=\"red\"/>", "did you mean fill?", 7);
    case(
        "<circle x=\"10\" r=\"5\"/>",
        "x does nothing on <circle>; did you mean cx?",
        9,
    );
    case(
        "<rect width=\"9\" height=\"9\" offset=\"1\"/>",
        "offset does nothing on <rect>; <rect> takes x, y, width, height, rx, ry, pathLength",
        28,
    );
    case(
        "<filter id=\"f\"><feGaussianBlur stdDeviaton=\"2\"/></filter>",
        "stdDeviaton is not an SVG attribute the renderer reads; did you mean stdDeviation?",
        32,
    );
    case(
        "<filter id=\"f\"><feOffset stdDeviation=\"2\"/></filter>",
        "stdDeviation does nothing on <feOffset>; <feOffset> takes x, y, width, height, result, in, dx, dy",
        26,
    );
    let (m, ..) = refuse_doc(&format!("<svg {NS} x=\"10\"/>"));
    assert!(m.contains("does nothing on the outermost <svg>"), "{m}");
    case(
        "<rect x:label=\"a\" xmlns:x=\"urn:x\"/>",
        "x:label is not an SVG attribute",
        7,
    );
    case(
        "<rect onclick=\"go()\"/>",
        "scripts and events are not run",
        7,
    );
    case(
        "<g mix-blend-mode=\"multiply\"/>",
        "write style=\"mix-blend-mode: multiply\"",
        4,
    );
    case(
        "<image image-rendering=\"pixelated\" href=\"#a\"/>",
        "read from CSS only",
        8,
    );
    case(
        "<text inline-size=\"100\">a</text>",
        "wrap(text, width, size)",
        7,
    );
    case("<g systemLanguage=\"en\"/>", "a drawing has one viewer", 4);
    case("<rect width=\"ten\"/>", "width takes a length", 14);
    case(
        "<rect fill=\"reddish\"/>",
        "fill=\"reddish\" is not valid",
        13,
    );
    case(
        "<path d=\"M 0 0 L 10\"/>",
        "cannot be read after segment 1",
        10,
    );
    case(
        "<path d=\"M0 0H9\" stroke-dasharray=\"4 -2\"/>",
        "cannot be negative",
        36,
    );
    case(
        "<text font-weight=\"heavy\">a</text>",
        "font-weight takes normal, bold",
        20,
    );
    case(
        "<rect style=\"fill: red; colour: blue\"/>",
        "colour is not an SVG CSS property",
        25,
    );
}

#[test]
fn references() {
    case(
        "<rect fill=\"url(http://example.com/a.svg#p)\"/>",
        "files and URLs are not read",
        13,
    );
    case(
        "<linearGradient id=\"grad\"/><rect fill=\"url(#gard)\" width=\"1\" height=\"1\"/>",
        "#gard refers to nothing: no element has id=\"gard\" (did you mean #grad?)",
        40,
    );
    case(
        "<linearGradient id=\"g\"/><rect clip-path=\"url(#g)\" width=\"1\" height=\"1\"/>",
        "#g is a <linearGradient>, but this reference needs a <clipPath>",
        42,
    );
    case(
        "<linearGradient id=\"g\"/><rect fill=\"url(#g)\" width=\"1\" height=\"1\"/>",
        "<linearGradient id=\"g\"> has no <stop> elements (nor one it refers to with href), so it paints nothing",
        37,
    );
    accept(
        "<linearGradient id=\"a\"><stop offset=\"0\" stop-color=\"red\"/></linearGradient>\
         <radialGradient id=\"b\" href=\"#a\"/><rect width=\"5\" height=\"5\" fill=\"url(#b)\"/>",
    );
    case(
        "<image href=\"logo.png\"/>",
        "drawings read no files, URLs or data URLs",
        14,
    );
    case(
        "<image href=\"data:image/png;base64,AAAA\"/>",
        "drawings read no files",
        14,
    );
    case(
        "<image href=\"image:0000000000000099-1\"/>",
        "the picture image:0000000000000099-1 is not loaded",
        14,
    );
    case(
        "<use href=\"other.svg#a\"/>",
        "only references to an element of this drawing (#id) are followed",
        12,
    );
    case("<g id=\"a\"/><g id=\"a\"/>", "id \"a\" is used twice", 15);
    case(
        "<g id=\"a\"><use href=\"#a\"/></g>",
        "#a contains a reference back to itself",
        1,
    );
    case(
        "<filter id=\"f\"><feOffset in=\"blurred\"/></filter>",
        "in=\"blurred\" names no result of an earlier primitive",
        26,
    );
    case(
        "<filter id=\"f\"><feOffset in=\"BackgroundImage\"/></filter>",
        "cannot read the picture behind them",
        30,
    );
}

/// The renderer's own resolver reads files from disk and decodes nested SVG data URLs; drawings
/// get neither, also for files that exist.
#[test]
fn files_on_disk_are_never_read() {
    let jpeg = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/testsrc.jpg");
    assert!(std::path::Path::new(jpeg).is_file());
    let svg_data = "data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg'/>";
    for href in [
        jpeg.to_string(),
        format!("file://{jpeg}"),
        "tests/data/testsrc.jpg".to_string(),
        svg_data.to_string(),
    ] {
        let escaped = href.replace('<', "&lt;");
        let body = format!("<image href=\"{escaped}\" width=\"10\" height=\"10\"/>");
        let (m, ..) = refuse(&body);
        assert!(
            m.contains("drawings read no files, URLs or data URLs"),
            "{href}: {m}"
        );
        // Drawing it is refused the same way: the renderer's resolver is never reached.
        let lib = library();
        let d = Drawn::new(format!("<svg {NS}>{body}</svg>"));
        let mut c = cinecut_effects::Canvas::new(32, 18);
        let e = cinecut_effects::draw(&d, &lib, FRAME, &mut c).unwrap_err();
        assert!(
            e.message.contains("drawings read no files"),
            "{}",
            e.message
        );
    }
    let (m, ..) = refuse(&format!(
        "<filter id=\"f\"><feImage href=\"{jpeg}\"/></filter>"
    ));
    assert!(m.contains("files, URLs and data URLs are not read"), "{m}");
    let (m, ..) = refuse(&format!("<use href=\"{jpeg}#a\"/>"));
    assert!(m.contains("files, URLs and data URLs are not read"), "{m}");
}

#[test]
fn fonts() {
    let (m, ..) = refuse("<text font-family=\"Arial\">a</text>");
    assert!(m.contains("\"Arial\" is not a font of this drawing (system fonts are never used)"));
    assert!(m.contains("Inter (weights 400, 500, 600, 700)"), "{m}");
    assert!(m.contains("from /fonts/Title-Bold.ttf"), "{m}");
    case(
        "<text font-family=\"sans-serif\">a</text>",
        "is a generic family and is never used",
        20,
    );
    // References of font files are plain names: quotes are not needed.
    accept(&format!(
        "<text font-family=\"{}\">a</text>",
        font_ref(&title_font())
    ));
    case(
        "<text font-family=\"Inter\" font-weight=\"300\">a</text>",
        "Inter has the weights 400, 500, 600 and 700; font-weight 300",
        45,
    );
    case(
        "<text font-family=\"Inter\" font-style=\"italic\">a</text>",
        "Inter is drawn upright only",
        47,
    );
    // The first family draws; fallbacks after a font of the drawing are never used.
    accept("<text font-family=\"Inter, sans-serif\">a</text>");
    accept("<text font-family=\"'Inter', Arial, sans-serif\">a</text>");
    accept("<text style=\"font-family: Inter, Helvetica, sans-serif\">a</text>");
    accept(&format!(
        "<text font-family=\"{}, Inter, serif\">a</text>",
        font_ref(&title_font())
    ));
    let (m, ..) = refuse("<text font-family=\"Arial, sans-serif\">a</text>");
    assert!(m.contains("\"Arial\" is not a font of this drawing"), "{m}");
    case(
        "<text font-family=\"sans-serif, Inter\">a</text>",
        "is a generic family and is never used",
        20,
    );
    // Figures cannot be made tabular; the message says what keeps a number in its place.
    for attr in [
        "font-variant-numeric=\"tabular-nums\"",
        "style=\"font-feature-settings: 'tnum'\"",
    ] {
        let (m, ..) = refuse(&format!("<text {attr}>12:00</text>"));
        assert!(m.contains("applies no OpenType features"), "{m}");
        assert!(m.contains("Centre each character on its own x"), "{m}");
    }
    let (m, line, col) = refuse("<text font-family=\"Inter\">Hello 中文 😀</text>");
    assert!(
        m.contains("has no glyph for \"中\" (U+4E2D), \"文\" (U+6587), \"😀\" (U+1F600)"),
        "{m}"
    );
    assert_eq!((line, col), (2, 27), "{m}");
}

/// The renderer's CSS reader ends a function at its first ')': a colour inside a filter
/// function is rewritten to its exact hex value, and declarations after it still apply.
#[test]
fn functions_inside_functions_in_css() {
    let lib = library();
    let render = |body: &str| {
        let svg = format!("<svg {NS}>{body}</svg>");
        let mut c = Canvas::new(FRAME.0, FRAME.1);
        if let Err(e) = draw(&Drawn::new(svg.clone()), &lib, FRAME, &mut c) {
            panic!("{}: {}\n{svg}", e.place.span.col, e.message);
        }
        c.px
    };
    let shadow = render(
        r##"<rect x="20" y="20" width="40" height="40" fill="#fff" filter="drop-shadow(4px 4px 6px rgba(0,0,0,.5))"/>"##,
    );
    for body in [
        r##"<rect x="20" y="20" width="40" height="40" fill="#fff" style="filter: drop-shadow(4px 4px 6px rgba(0,0,0,.5))"/>"##,
        r##"<rect x="20" y="20" width="40" height="40" fill="#fff" style="filter: drop-shadow(4px 4px 6px rgba(0, 0, 0, 0.5))"/>"##,
        r##"<rect x="20" y="20" width="40" height="40" fill="#fff" style="filter: drop-shadow(4px 4px 6px hsla(0, 0%, 0%, .5))"/>"##,
        r##"<rect x="20" y="20" width="40" height="40" fill="#fff" style="filter: drop-shadow(4px 4px 6px #00000080)"/>"##,
        r##"<style>.s { filter: drop-shadow(4px 4px 6px rgba(0,0,0,.5)) }</style><rect class="s" x="20" y="20" width="40" height="40" fill="#fff"/>"##,
    ] {
        assert!(render(body) == shadow, "{body}");
    }
    // A declaration after the rewritten one is not lost.
    let red = render(
        r##"<rect x="20" y="20" width="40" height="40" fill="red" filter="drop-shadow(4px 4px 6px rgba(0,0,0,.5))"/>"##,
    );
    let after = render(
        r##"<rect x="20" y="20" width="40" height="40" style="filter: drop-shadow(4px 4px 6px rgba(0,0,0,.5)); fill: red"/>"##,
    );
    assert!(after == red);
    // Colours with .5 are read like 0.5 everywhere else.
    let half = render(r##"<rect width="40" height="40" fill="#00000080"/>"##);
    for body in [
        r##"<rect width="40" height="40" fill="rgba(0,0,0,.5)"/>"##,
        r##"<rect width="40" height="40" style="fill: rgba(0,0,0,.5)"/>"##,
        r##"<rect width="40" height="40" fill="rgb(0 0 0 / .5)"/>"##,
    ] {
        assert!(render(body) == half, "{body}");
    }
    // A text where a filter value cannot be read is still an error at the value.
    case(
        "<rect width=\"9\" height=\"9\" style=\"filter: drop-shadow(calc(1px) 1px 1px black)\"/>",
        "filter takes none, url(#id) or filter functions",
        43,
    );
}

#[test]
fn style_sheets() {
    case(
        "<style>@import url(a.css);</style>",
        "rules are not applied in drawings",
        8,
    );
    case(
        "<style>rect:hover { fill: red }</style>",
        ":hover needs a viewer",
        8,
    );
    case(
        "<style>rect:nth-child(2) { fill: red }</style>",
        "only :first-child works",
        8,
    );
    case(
        "<style>rect { fill: var(--c) }</style>",
        "CSS variables (var()) are not resolved",
        21,
    );
    case(
        "<style>rect { x: 5 }</style>",
        "x is not a CSS property",
        15,
    );
    case(
        "<style>.titel { fill: red }</style><text class=\"title\">a</text>",
        "the selector \".titel\" matches no element of the drawing (did you mean .title?)",
        8,
    );
    case(
        "<style>rect, circle { fill: red }</style><rect width=\"1\" height=\"1\"/>",
        "the selector \"circle\" matches no element",
        14,
    );
    case(
        "<style>.a { fill: url(#none) }</style><rect class=\"a\" width=\"1\" height=\"1\"/>",
        "#none refers to nothing",
        19,
    );
}

#[test]
fn the_size_of_the_root() {
    accept("<rect width=\"1\" height=\"1\"/>");
    let ok = |attrs: &str| {
        let svg = format!("<svg {NS} {attrs}><rect width=\"1\" height=\"1\"/></svg>");
        check_drawing(&Drawn::new(svg), &library(), FRAME)
    };
    assert!(ok("width=\"320\" height=\"180\"").is_ok());
    assert!(ok("width=\"100%\" height=\"100%\"").is_ok());
    assert!(ok("viewBox=\"0 0 16 9\"").is_ok());
    assert!(ok("viewBox=\"0 0 16 9\" width=\"1600\" height=\"900\"").is_ok());
    assert!(ok("viewBox=\"0 0 1 1\" preserveAspectRatio=\"xMinYMid slice\"").is_ok());
    let e = ok("width=\"640\" height=\"360\"").unwrap_err();
    assert!(e.message.contains("without a viewBox"), "{}", e.message);
    let e = ok("viewBox=\"0 0 16 9\" width=\"100\" height=\"100\"").unwrap_err();
    assert!(
        e.message.contains("another shape than the viewBox"),
        "{}",
        e.message
    );
    let e = ok("viewBox=\"0 0 0 9\"").unwrap_err();
    assert!(
        e.message.contains("positive width and height"),
        "{}",
        e.message
    );
}

#[test]
fn limits_on_the_document() {
    // Nesting: refused by the check, long before the parser or renderer would recurse deeply.
    for depth in [65, 2_000] {
        let svg = format!(
            "<svg {NS}>{}{}</svg>",
            "<g>".repeat(depth),
            "</g>".repeat(depth)
        );
        let (m, ..) = refuse_doc(&svg);
        assert!(m.contains("nested more than 64 deep"), "{m}");
    }
    let ok = format!("<svg {NS}>{}{}</svg>", "<g>".repeat(60), "</g>".repeat(60));
    assert!(check_drawing(&Drawn::new(ok), &library(), FRAME).is_ok());
    // Nesting through references.
    let mut chain = String::from("<g id=\"g0\"><rect width=\"1\" height=\"1\"/></g>");
    for i in 1..40 {
        chain.push_str(&format!("<g id=\"g{i}\"><use href=\"#g{}\"/></g>", i - 1));
    }
    let (m, ..) = refuse(&chain);
    assert!(
        m.contains("counting what <use> and references repeat"),
        "{m}"
    );
    // A <use> bomb: 10 uses of 10 uses of ... is 10^9 elements.
    let mut bomb = String::from("<defs><rect id=\"u0\" width=\"1\" height=\"1\"/>");
    for i in 1..10 {
        bomb.push_str(&format!(
            "<g id=\"u{i}\">{}</g>",
            format!("<use href=\"#u{}\"/>", i - 1).repeat(10)
        ));
    }
    bomb.push_str("</defs><use href=\"#u9\"/>");
    let (m, ..) = refuse(&bomb);
    assert!(
        m.contains("expands to") && m.contains("at most 20000"),
        "{m}"
    );
    // Markers repeat at every vertex.
    let points = (0..300)
        .map(|i| format!("{i} {i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut marker = String::from("<marker id=\"m\">");
    marker.push_str(&"<circle r=\"1\"/>".repeat(100));
    marker.push_str(&format!(
        "</marker><polyline points=\"{points}\" marker-mid=\"url(#m)\"/>"
    ));
    let (m, ..) = refuse(&marker);
    assert!(m.contains("expands to"), "{m}");
    // Nodes and bytes.
    let many = "<rect/>".repeat(61_000);
    let (m, ..) = refuse(&many);
    assert!(m.contains("more than 60000 XML nodes"), "{m}");
    let big = format!("<svg {NS}><desc>{}</desc></svg>", "x".repeat(1 << 20));
    let (m, ..) = refuse_doc(&big);
    assert!(m.contains("a frame may have at most 1024 KiB"), "{m}");
    // Text.
    let long = format!("<text font-family=\"Inter\">{}</text>", "a".repeat(2_001));
    case(&long, "one text may have at most 2000", 1);
    let texts = format!(
        "<text id=\"t\" font-family=\"Inter\">{}</text>",
        "a".repeat(1_500)
    ) + &"<use href=\"#t\"/>".repeat(14);
    let (m, ..) = refuse(&texts);
    assert!(m.contains("at most 20000 are drawn"), "{m}");
}

#[test]
fn limits_on_what_is_drawn() {
    let full = "<rect width=\"320\" height=\"180\"";
    let (m, line, _) = refuse(&format!(
        "<filter id=\"wide\" x=\"-10\" y=\"-10\" width=\"20\" height=\"20\"><feFlood/></filter>{full} filter=\"url(#wide)\"/>"
    ));
    assert!(
        m.contains("the region of filter #wide covers 25.0 frames; at most 4"),
        "{m}"
    );
    assert_eq!(line, 2);
    let (m, ..) = refuse(&format!(
        "<filter id=\"b\"><feGaussianBlur stdDeviation=\"100\"/></filter>{full} filter=\"url(#b)\"/>"
    ));
    assert!(
        m.contains("the blur (stdDeviation) of filter #b is 100 pixels of the frame; at most 80"),
        "{m}"
    );
    // Measured in the frame's pixels: a viewBox that scales up scales the blur too.
    let scaled = format!(
        "<svg {NS} viewBox=\"0 0 32 18\"><filter id=\"b\"><feGaussianBlur stdDeviation=\"9\"/></filter><rect width=\"32\" height=\"18\" filter=\"url(#b)\"/></svg>"
    );
    let (m, ..) = refuse_doc(&scaled);
    assert!(m.contains("is 90 pixels"), "{m}");
    let (m, ..) = refuse(&format!(
        "<filter id=\"c\"><feConvolveMatrix order=\"10\" kernelMatrix=\"{}\"/></filter>{full} filter=\"url(#c)\"/>",
        "1 ".repeat(100)
    ));
    assert!(m.contains("the order 10x10; at most 9x9"), "{m}");
    let (m, ..) = refuse(&format!(
        "<filter id=\"t\"><feTurbulence baseFrequency=\"0.05\" numOctaves=\"11\"/></filter>{full} filter=\"url(#t)\"/>"
    ));
    assert!(m.contains("11 octaves; at most 10"), "{m}");
    let primitives = "<feOffset dx=\"1\"/>".repeat(17);
    let (m, ..) = refuse(&format!(
        "<filter id=\"p\">{primitives}</filter><rect width=\"10\" height=\"10\" filter=\"url(#p)\"/>"
    ));
    assert!(m.contains("17 primitives; at most 16"), "{m}");
    let work = "<feOffset dx=\"1\"/>".repeat(6);
    let mut doc = String::new();
    for i in 0..3 {
        doc.push_str(&format!("<filter id=\"w{i}\" x=\"0\" y=\"0\" width=\"1\" height=\"1\">{work}</filter>{full} filter=\"url(#w{i})\"/>"));
    }
    let (m, ..) = refuse(&doc);
    assert!(m.contains("would process 18 frames of pixels"), "{m}");
    // Layers inside layers.
    let layers = format!(
        "{}<rect width=\"1\" height=\"1\"/>{}",
        "<g opacity=\"0.9\">".repeat(9),
        "</g>".repeat(9)
    );
    let (m, ..) = refuse(&layers);
    assert!(m.contains("nested more than 8 deep here"), "{m}");
    accept(&format!(
        "{}<rect width=\"1\" height=\"1\"/>{}",
        "<g opacity=\"0.9\">".repeat(8),
        "</g>".repeat(8)
    ));
    // Dashes.
    let (m, ..) =
        refuse("<path id=\"d\" d=\"M0 0H300V170H0Z\" stroke=\"#fff\" stroke-dasharray=\"0.001\"/>");
    assert!(m.contains("dashes; at most 200000"), "{m}");
    // Pattern tiles.
    let (m, ..) = refuse(&format!(
        "<pattern id=\"pt\" width=\"0.001\" height=\"0.001\" patternUnits=\"userSpaceOnUse\"><rect width=\"1\" height=\"1\"/></pattern>{full} fill=\"url(#pt)\"/>"
    ));
    assert!(
        m.contains(
            "the tile of pattern #pt is 0.00x0.00 pixels of the frame and would draw nothing"
        ),
        "{m}"
    );
    let (m, ..) = refuse(&format!(
        "<pattern id=\"pt\" width=\"1000\" height=\"1000\" patternUnits=\"userSpaceOnUse\"><rect width=\"1\" height=\"1\"/></pattern>{full} fill=\"url(#pt)\"/>"
    ));
    assert!(m.contains("17.4 frames); at most 4 frames"), "{m}");
}

#[test]
fn limits_on_pictures() {
    let mut lib = Library::new();
    let big = ImageFile {
        path: "/p/big.png".into(),
        fingerprint: "00000000000000ef-3".into(),
        width: 1024,
        height: 1024,
    };
    lib.add_image(&big, png(1024, 1024)).unwrap();
    let r = image_ref(&big);
    let uses = format!("<image id=\"i\" href=\"{r}\" width=\"10\" height=\"10\"/>")
        + &"<use href=\"#i\"/>".repeat(32);
    let svg = format!("<svg {NS}>{uses}</svg>");
    let e = check_drawing(&Drawn::new(svg), &lib, FRAME).unwrap_err();
    assert!(e.message.contains("34.6 million pixels"), "{}", e.message);
    // Files themselves are bounded when they are added.
    let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    header.extend(5000u32.to_be_bytes());
    header.extend(4000u32.to_be_bytes());
    header.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    let e = cinecut_effects::image_size(&header).unwrap_err();
    assert!(e.contains("at most 16.8 million pixels"), "{e}");
}

#[test]
fn frames_that_cannot_be_drawn() {
    let svg = format!("<svg {NS}/>");
    let e = check_drawing(&Drawn::new(svg), &library(), (0, 180)).unwrap_err();
    assert!(
        e.message.contains("1 to 8192 pixels a side"),
        "{}",
        e.message
    );
}
