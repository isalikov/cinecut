//! What lint reads from the frames of a paint (P12.5): texts and what each part shows without
//! drawing, and the brightness of small frames for flashes.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

use cinecut_effects::{Composer, Facts, Library, Part, Shows};
use cinecut_model::effect::{Drawing, DrawingSource, EffectDef, EffectUse};
use cinecut_model::plan::{Paint, PaintInput, SourcePicture};
use cinecut_model::time::{Rate, Speed, Time};
use cinecut_perception::video::flashes;
use std::collections::BTreeMap;
use std::sync::Arc;

const FPS: Rate = Rate { num: 25, den: 1 };
const FRAME: (u32, u32) = (320, 180);
/// Relative luminance of the encoded grey 128 (sRGB transfer).
const GREY: f32 = 0.215_861_6;

fn def(source: &str) -> EffectDef {
    EffectDef {
        source: source.to_string(),
        drawings: BTreeMap::new(),
        images: BTreeMap::new(),
        fonts: BTreeMap::new(),
        luts: BTreeMap::new(),
    }
}

/// A footage clip of `frames` frames with these effects (name, source).
fn footage(effects: &[(&str, &str)], frames: i64) -> Paint {
    Paint {
        clip: "c1".into(),
        fps: FPS,
        frame: FRAME,
        drawing: None,
        fx: effects
            .iter()
            .map(|(n, _)| EffectUse::new(*n, BTreeMap::new()))
            .collect(),
        effects: effects
            .iter()
            .map(|(n, s)| (n.to_string(), def(s)))
            .collect(),
        src_in: Time::ZERO,
        speed: Speed::ONE,
        src_len: FPS.frames_to_time(frames),
        clip_frames: frames,
        inputs: vec![PaintInput {
            asset: "a1".into(),
            path: "/footage/a.mov".into(),
            fingerprint: "0000000000000001-1".into(),
            src_in: Time::ZERO,
            speed: Speed::ONE,
            size: FRAME,
            picture: SourcePicture::default(),
            seekable: true,
        }],
        look: None,
        crop: [0.0; 4],
    }
}

/// A drawn clip: an SVG template, with these effects after it.
fn drawn(svg: &str, effects: &[(&str, &str)], frames: i64) -> Paint {
    let mut p = footage(effects, frames);
    p.inputs.clear();
    p.drawing = Some(Drawing {
        source: DrawingSource::Svg {
            text: svg.to_string(),
            file: None,
            images: BTreeMap::new(),
            fonts: BTreeMap::new(),
        },
        args: BTreeMap::new(),
    });
    p
}

fn composer(p: &Paint, size: (u32, u32), alpha: bool) -> Composer {
    Composer::new(p, Arc::new(Library::new()), size, alpha)
        .unwrap_or_else(|e| panic!("{}: {}", e.place, e.message))
}

fn facts(c: &Composer, n: i64) -> Facts {
    c.facts(n).unwrap_or_else(|e| panic!("{e}"))
}

fn near(a: f32, b: f32, tolerance: f32) -> bool {
    (a - b).abs() <= tolerance
}

#[test]
fn texts_are_measured_in_the_pixels_of_the_frame() {
    // A viewBox twice the frame, a scaled group, and a composer at half the frame's size: the
    // boxes and sizes are those of the frame, whatever size the frames are drawn at.
    let source = r##"effect titles() {
  picture
  draw("""<svg viewBox="0 0 640 360">
<text x="40" y="300" font-size="40" fill="#fff">Big title</text>
<g transform="translate(400 40) scale(2)"><text id="small" font-size="10" stroke="#000">small</text></g>
<filter id="shadow"><feDropShadow dx="2" dy="2" stdDeviation="2"/></filter>
<g filter="url(#shadow)"><text x="40" y="100" font-size="30" fill="#fff">Shadowed</text></g>
</svg>""")
}"##;
    let p = footage(&[("titles", source)], 50);
    let f = facts(&composer(&p, (160, 90), false), 0);
    assert_eq!(f.texts.len(), 3, "{:?}", f.texts);
    assert_eq!(
        (f.texts[2].text.as_str(), f.texts[2].font_px),
        ("Shadowed", 15.0)
    );
    let big = &f.texts[0];
    assert_eq!(big.text, "Big title");
    assert_eq!(big.effect, Some(0));
    assert!(near(big.font_px, 20.0, 1e-4), "{}", big.font_px);
    // The box of the letters drawn: "B" starts a little right of x, "g" goes below the
    // baseline (y 150), "B", "t" and "l" reach about 0.73 em above it.
    let [x, y, w, h] = big.rect;
    assert!(x > 20.0 && x < 23.0, "{:?}", big.rect);
    assert!(near(y, 150.0 - 0.73 * 20.0, 1.0), "{:?}", big.rect);
    assert!(y + h > 152.0 && y + h < 156.0, "{:?}", big.rect);
    assert!(w > 50.0 && w < 90.0, "{:?}", big.rect);
    // Found in the effect's source: the line of its characters.
    assert_eq!(big.place.span.line, 4, "{:?}", big.place);
    let small = &f.texts[1];
    assert!(near(small.font_px, 10.0, 1e-4), "{}", small.font_px);
    assert!(near(small.rect[0], 200.0, 1.5), "{:?}", small.rect);
    assert_eq!(
        small.place.span.line, 5,
        "found by its id: {:?}",
        small.place
    );
    assert_eq!(
        f.effects,
        vec![Part {
            shows: Shows::Something,
            outside: None
        }]
    );
    assert_eq!(f.source, None);
}

#[test]
fn a_drawn_source_is_measured_where_its_crop_places_it() {
    // The right half cut: the left half is fitted (scale 1) and centred, at x 80..240.
    let svg = r##"<svg viewBox="0 0 320 180">
<text x="20" y="100" font-size="20" fill="#fff">Kept</text>
<rect x="200" y="20" width="100" height="20" fill="#fff"/>
</svg>"##;
    let mut p = drawn(svg, &[("same", "effect same() {\n  picture\n}")], 25);
    p.crop = [0.0, 0.0, 0.5, 0.0];
    let f = facts(&composer(&p, FRAME, false), 0);
    assert_eq!(f.texts.len(), 1);
    assert!(
        near(f.texts[0].rect[0], 101.5, 1.5),
        "{:?}",
        f.texts[0].rect
    );
    assert_eq!(f.texts[0].effect, None);
    assert_eq!(
        f.source,
        Some(Part {
            shows: Shows::Something,
            outside: Some([280.0, 20.0, 100.0, 20.0]),
        })
    );
    assert_eq!(f.effects[0].shows, Shows::PictureOnly);
    // Without effects a drawn clip is the frame, uncropped here (the overlay is placed later).
    let p = drawn(svg, &[], 25);
    let f = facts(&composer(&p, FRAME, true), 0);
    assert!(near(f.texts[0].rect[0], 21.5, 1.5), "{:?}", f.texts[0].rect);
    assert_eq!(f.source.unwrap().outside, None);
    assert!(f.effects.is_empty());
}

#[test]
fn hidden_and_faded_texts_are_not_seen() {
    let source = r##"effect hidden() {
  k = ease_out(t, 0s, 0.5s)
  picture
  draw("""<svg viewBox="0 0 320 180">
<text x="10" y="20" font-size="20" fill="none">no paint</text>
<text x="10" y="40" font-size="20" fill="#fff" fill-opacity="0">clear</text>
<text x="10" y="60" font-size="20" fill="#fff" visibility="hidden">hidden</text>
<g opacity="0"><text x="10" y="80" font-size="20" fill="#fff">group</text></g>
<text x="10" y="100" font-size="20" fill="#fff">seen</text>
</svg>""")
  draw("""<svg viewBox="0 0 320 180"><text x="10" y="150" font-size="20" fill="#fff">fading in</text></svg>""") | opacity(k)
}"##;
    let p = footage(&[("hidden", source)], 50);
    let c = composer(&p, FRAME, false);
    let texts = |n| -> Vec<String> { facts(&c, n).texts.into_iter().map(|t| t.text).collect() };
    assert_eq!(texts(0), vec!["seen"]);
    assert_eq!(texts(25), vec!["seen", "fading in"]);
    // A text of mixed sizes is as small as its smallest visible piece.
    let source = r##"effect mixed() {
  draw("""<svg viewBox="0 0 320 180"><text x="10" y="50" font-size="30" fill="#fff">Big <tspan font-size="8">small</tspan><tspan font-size="4" fill="none">gone</tspan></text></svg>""")
}"##;
    let f = facts(
        &composer(&footage(&[("mixed", source)], 10), FRAME, false),
        0,
    );
    assert_eq!(f.texts[0].font_px, 8.0);
    assert_eq!(f.texts[0].text, "Big smallgone");
}

#[test]
fn what_each_part_shows() {
    let shows = |effects: &[(&str, &str)]| -> Vec<Part> {
        facts(&composer(&footage(effects, 10), FRAME, false), 0).effects
    };
    let part = |shows| Part {
        shows,
        outside: None,
    };
    assert_eq!(
        shows(&[("same", "effect same() {\n  picture\n}")]),
        vec![part(Shows::PictureOnly)]
    );
    assert_eq!(
        shows(&[("faded", "effect faded() {\n  picture | opacity(0.5)\n}")]),
        vec![part(Shows::Something)]
    );
    assert_eq!(
        shows(&[(
            "grey",
            "effect grey() {\n  picture | grade(saturation=0)\n}"
        )]),
        vec![part(Shows::Something)]
    );
    assert_eq!(
        shows(&[("none", "effect none() {\n  fill(\"#00000000\")\n}")]),
        vec![part(Shows::Nothing)]
    );
    // Drawn only outside the frame: nothing, and where it went.
    let away = r##"effect away() {
  draw("""<svg viewBox="0 0 320 180"><rect x="400" y="10" width="20" height="20" fill="#fff"/><rect x="-50" y="200" width="10" height="10" fill="#fff"/></svg>""")
}"##;
    assert_eq!(
        shows(&[("away", away)]),
        vec![Part {
            shows: Shows::Nothing,
            outside: Some([-50.0, 10.0, 470.0, 200.0]),
        }]
    );
    // A filter can draw from nothing: its region counts.
    let flood = r##"effect flood() {
  draw("""<svg viewBox="0 0 320 180"><filter id="f" x="0" y="0" width="1" height="1"><feFlood flood-color="#fff"/></filter><g filter="url(#f)"><rect width="50" height="50" fill="none" stroke="#000" stroke-opacity="0"/></g></svg>""")
}"##;
    assert_eq!(shows(&[("flood", flood)]), vec![part(Shows::Something)]);
    // An effect over a picture that shows nothing shows nothing unless it draws.
    let blank = drawn(
        r##"<svg viewBox="0 0 320 180"></svg>"##,
        &[("same", "effect same() {\n  picture\n}")],
        10,
    );
    let f = facts(&composer(&blank, FRAME, false), 0);
    assert_eq!(f.source, Some(part(Shows::Nothing)));
    assert_eq!(f.effects, vec![part(Shows::Nothing)]);
    let hidden = drawn(
        r##"<svg viewBox="0 0 320 180"><rect width="320" height="180" fill="#fff" opacity="0"/></svg>"##,
        &[],
        10,
    );
    assert_eq!(
        facts(&composer(&hidden, FRAME, false), 0).source,
        Some(part(Shows::Nothing))
    );
}

#[test]
fn a_frame_that_cannot_be_drawn_names_its_frame_and_part() {
    let bad = r##"effect bad() {
  picture
  draw("""<svg viewBox="0 0 320 180"><rect width="10" height="10" fill="{if(t >= 1 and t < 1.5, "nonsense", "#fff")}"/></svg>""")
}"##;
    let p = footage(
        &[("same", "effect same() {\n  picture\n}"), ("bad", bad)],
        50,
    );
    let c = composer(&p, (64, 36), false);
    assert!(c.facts(24).is_ok());
    let e = c.facts(30).unwrap_err();
    assert_eq!((e.frame, e.part), (30, Some(1)));
    assert!(e.error.message.contains("nonsense"), "{e}");
    assert!(e.to_string().starts_with("frame 30: line 3:"), "{e}");
    // Drawing for flashes stops at the first frame that fails.
    let e = c.luminance(0..50).unwrap_err();
    assert_eq!((e.frame, e.part), (25, Some(1)));
    // The layers themselves can be computed: only the drawing fails.
    assert!(c.changes(0..50).is_ok());
}

#[test]
fn samples_cost_the_same_for_every_length() {
    let p = footage(&[("same", "effect same() {\n  picture\n}")], 250);
    let s = composer(&p, FRAME, false).samples();
    assert_eq!((s.len(), s[0], s[19], s[38]), (39, 0, 124, 249));
    let p = footage(&[("same", "effect same() {\n  picture\n}")], 3000);
    let s = composer(&p, FRAME, false).samples();
    assert_eq!((s.len(), s[19], s[38]), (39, 1499, 2999));
}

#[test]
fn luminance_of_known_frames() {
    let lum = |p: &Paint, alpha: bool| {
        composer(p, (64, 36), alpha)
            .luminance(0..2)
            .unwrap_or_else(|e| panic!("{e}"))
    };
    // Footage is a neutral grey.
    let g = lum(
        &footage(&[("same", "effect same() {\n  picture\n}")], 10),
        false,
    );
    assert_eq!(g.len(), 2);
    assert!(g[1].iter().all(|&v| near(v, GREY, 1e-5)), "{:?}", g[1]);
    // White over the left half of a drawn clip, over black on V1.
    let half = r##"<svg viewBox="0 0 320 180"><rect width="160" height="180" fill="#fff"/></svg>"##;
    let g = lum(&drawn(half, &[], 10), false);
    for (i, v) in g[0].iter().enumerate() {
        let want = if i % 8 < 4 { 1.0 } else { 0.0 };
        assert!(near(*v, want, 1e-5), "cell {i}: {v}");
    }
    // ...and over grey on an overlay.
    let g = lum(&drawn(half, &[], 10), true);
    assert!(near(g[0][7], GREY, 1e-5), "{}", g[0][7]);
    // Half-transparent black over the grey footage on V1.
    let dim = "effect dim() {\n  picture\n  fill(\"#000000\") | opacity(0.5)\n}";
    let g = lum(&footage(&[("dim", dim)], 10), false);
    let half_grey = cinecut_grey(64);
    assert!(near(g[0][0], half_grey, 0.003), "{} {half_grey}", g[0][0]);
}

/// Relative luminance of an encoded grey value (sRGB transfer).
fn cinecut_grey(v: u8) -> f32 {
    let c = f64::from(v) / 255.0;
    (if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }) as f32
}

const VIEWFINDER: &str = r##"effect viewfinder(label="REC", color="white") {
  k = ease_out(t, 0s, 0.35s)
  picture | grade(saturation=0)
  draw("""<svg viewBox="0 0 {w} {h}">
    <rect x="{w * 0.05}" y="{h * 0.07}" width="{w * 0.9}" height="{h * 0.86}" fill="none" stroke="{color}" stroke-width="3" opacity="{k}"/>
    <circle cx="{w * 0.09}" cy="{h * 0.15}" r="{h * 0.02}" fill="red" opacity="{if(blink(t, 1s), 1, 0)}"/>
    <text x="{w * 0.12}" y="{h * 0.17}" font-size="{h * 0.05}" fill="{color}">{label} {timecode(t)}</text>
  </svg>""")
}"##;

const LOWER_THIRD: &str = r##"effect lower(name="Анна Петрова") {
  k = ease_out(t, 0s, 0.5s) * (1 - ease_in(t, dur - 0.5s, dur))
  picture
  draw("""<svg viewBox="0 0 {w} {h}">
<rect x="{w * 0.05}" y="{h * 0.72}" width="{w * 0.45}" height="{h * 0.14}" rx="6" fill="#1d3557"/>
<text x="{w * 0.07}" y="{h * 0.81}" font-size="{h * 0.06}" font-weight="600" fill="#f1faee">{name}</text>
</svg>""") | opacity(k)
}"##;

/// The whole frame white four times a second: eight changes a second.
const BLINK: &str = r##"effect blink() {
  picture
  fill("#ffffff") | opacity(mod(floor(t * 8), 2))
}"##;

#[test]
fn only_frames_whose_layers_change_are_drawn() {
    let still = r##"effect still() {
  picture
  draw("""<svg viewBox="0 0 320 180"><rect width="20" height="20" fill="#fff"/></svg>""")
}"##;
    let c = composer(&footage(&[("still", still)], 250), (64, 36), false);
    assert_eq!(c.changes(0..250).unwrap(), vec![0]);
    let c = composer(&footage(&[("blink", BLINK)], 50), (64, 36), false);
    let changes = c.changes(0..50).unwrap();
    // floor(t * 8) changes at frames 0, 4 (0.16 s), 7, 10, 13, 16, 19, 22, 25, ...
    assert_eq!(&changes[..6], &[0, 4, 7, 10, 13, 16]);
    assert_eq!(changes.len(), 16);
}

#[test]
fn the_blink_flashes_and_the_viewfinder_and_lower_third_do_not() {
    let run = |source: &str, frames: i64| {
        let c = composer(&footage(&[("e", source)], frames), (64, 36), false);
        let grids = c.luminance(0..frames).unwrap();
        flashes(&grids, FPS)
    };
    let found = run(BLINK, 75);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].flashes, 4);
    assert!(run(VIEWFINDER, 75).is_empty());
    assert!(run(LOWER_THIRD, 75).is_empty());
}

#[test]
fn threads_give_the_same_answers() {
    let c = composer(&footage(&[("vf", VIEWFINDER)], 100), (64, 36), true);
    let alone = c.luminance(0..100).unwrap();
    let facts: Vec<Facts> = (0..100).step_by(10).map(|n| c.facts(n).unwrap()).collect();
    std::thread::scope(|s| {
        for t in 0..4i64 {
            let (c, alone, facts) = (&c, &alone, &facts);
            s.spawn(move || {
                let from = t * 25;
                let part = c.luminance(from..from + 25).unwrap();
                // A block's first frame is drawn, not reused: the same grid.
                assert!(
                    part == alone[from as usize..from as usize + 25],
                    "from {from}"
                );
                for i in (0..10).rev() {
                    let n = i as i64 * 10;
                    assert!(c.facts(n).unwrap() == facts[i], "frame {n}");
                }
            });
        }
    });
}

/// Milliseconds of lint's work on one thread for three effects at 10 s and 120 s, 25 fps, a
/// 1080p frame (run with `--release --ignored --nocapture`).
#[test]
#[ignore = "a measurement"]
fn time_of_lint() {
    let cases = [
        ("viewfinder", VIEWFINDER),
        ("lower third", LOWER_THIRD),
        ("blink", BLINK),
    ];
    for (name, source) in cases {
        for seconds in [10, 120] {
            let frames = seconds * 25;
            let mut p = footage(&[("e", source)], frames);
            p.frame = (1920, 1080);
            let t = std::time::Instant::now();
            let c = Composer::new(&p, Arc::new(Library::new()), (160, 90), false).unwrap();
            let samples = c.samples();
            let texts: usize = samples
                .iter()
                .map(|&n| c.facts(n).unwrap().texts.len())
                .sum();
            let facts_ms = t.elapsed().as_secs_f64() * 1000.0;
            let t = std::time::Instant::now();
            let changes = c.changes(0..frames).unwrap();
            let changes_ms = t.elapsed().as_secs_f64() * 1000.0;
            let t = std::time::Instant::now();
            let grids = c.luminance(0..frames).unwrap();
            let luminance_ms = t.elapsed().as_secs_f64() * 1000.0;
            let t = std::time::Instant::now();
            let found = flashes(&grids, FPS);
            let flashes_ms = t.elapsed().as_secs_f64() * 1000.0;
            println!(
                "{name:>12} {seconds:>4} s: facts of {} samples {facts_ms:.1} ms ({texts} texts); \
                 changes {changes_ms:.1} ms ({} of {frames}); luminance {luminance_ms:.1} ms; \
                 flashes {flashes_ms:.1} ms ({} runs)",
                samples.len(),
                changes.len(),
                found.len()
            );
        }
    }
}
