//! Layers over the clip's picture (P12.4): planes in, effects, planes out.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

use cinecut_effects::{Composer, Library, Picture, Planes, Rect, yuv};
use cinecut_model::effect::{Drawing, DrawingSource, EffectDef, EffectUse};
use cinecut_model::fx::LutFile;
use cinecut_model::look::{Grade, Look, Lut};
use cinecut_model::plan::{Paint, PaintInput, SourcePicture};
use cinecut_model::time::{Rate, Speed, Time};
use std::collections::BTreeMap;
use std::sync::Arc;

const FPS: Rate = Rate { num: 25, den: 1 };

/// Planes of a test picture: pseudo-random luma that includes values outside 16..235, smooth
/// chroma, and alpha when asked.
fn planes(w: u32, h: u32, alpha: bool, seed: u32) -> Vec<u8> {
    let (wu, hu) = (w as usize, h as usize);
    let (cw, ch) = (wu.div_ceil(2), hu.div_ceil(2));
    let mut out = Vec::with_capacity(yuv::frame_len(w, h, alpha));
    let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x
    };
    for _ in 0..wu * hu {
        out.push((next() % 256) as u8);
    }
    for i in 0..cw * ch {
        out.push((60 + (i * 7) % 140) as u8);
    }
    for i in 0..cw * ch {
        out.push((200 - (i * 5) % 150) as u8);
    }
    if alpha {
        for i in 0..wu * hu {
            out.push(match i % 5 {
                0 => 0,
                1 => 1,
                2 => 254,
                3 => 255,
                _ => (i % 256) as u8,
            });
        }
    }
    out
}

fn def(source: &str) -> EffectDef {
    EffectDef {
        source: source.to_string(),
        drawings: BTreeMap::new(),
        images: BTreeMap::new(),
        fonts: BTreeMap::new(),
        luts: BTreeMap::new(),
    }
}

/// A footage clip of `frames` frames with these effects (name, definition).
fn footage(effects: &[(&str, &str)], frames: i64) -> Paint {
    Paint {
        clip: "c1".into(),
        fps: FPS,
        frame: SIZE,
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
            size: (64, 36),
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
    composer_with(p, Library::new(), size, alpha)
}

/// At the frame's size: the tests set `frame` to the size they draw at.
fn composer_with(p: &Paint, lib: Library, size: (u32, u32), alpha: bool) -> Composer {
    let mut p = p.clone();
    p.frame = size;
    Composer::new(&p, Arc::new(lib), size, alpha)
        .unwrap_or_else(|e| panic!("{}: {}", e.place, e.message))
}

fn run(c: &Composer, n: i64, input: Option<(&[u8], bool, Rect)>, size: (u32, u32)) -> Vec<u8> {
    let mut out = vec![0x5a; c.frame_len()];
    let picture = input.map(|(data, alpha, inside)| Picture {
        planes: Planes {
            w: size.0,
            h: size.1,
            data,
            alpha,
        },
        inside,
    });
    c.paint(n, picture, &mut out)
        .unwrap_or_else(|e| panic!("{}: {}", e.place, e.message));
    out
}

/// Y, U and V of pixel (x, y) of yuv420p or yuva420p planes, and A when there is alpha.
fn sample(p: &[u8], (w, h): (u32, u32), alpha: bool, x: u32, y: u32) -> [u8; 4] {
    let (w, h) = (w as usize, h as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (x, y) = (x as usize, y as usize);
    let c = (y / 2) * cw + x / 2;
    let a = if alpha {
        p[w * h + 2 * cw * ch + y * w + x]
    } else {
        255
    };
    [p[y * w + x], p[w * h + c], p[w * h + cw * ch + c], a]
}

const SIZE: (u32, u32) = (64, 36);

#[test]
fn an_effect_that_shows_the_picture_is_bit_exact() {
    let input = planes(SIZE.0, SIZE.1, false, 1);
    let p = footage(&[("same", "effect same() {\n  picture\n}")], 10);
    let c = composer(&p, SIZE, false);
    let out = run(
        &c,
        3,
        Some((&input, false, Rect::full(SIZE.0, SIZE.1))),
        SIZE,
    );
    assert!(out == input, "identity on V1");
    // On an overlay, with alpha from the source.
    let input = planes(SIZE.0, SIZE.1, true, 2);
    let c = composer(&p, SIZE, true);
    let out = run(
        &c,
        3,
        Some((&input, true, Rect::full(SIZE.0, SIZE.1))),
        SIZE,
    );
    let n = (SIZE.0 * SIZE.1) as usize;
    let alpha_at = |d: &[u8], i: usize| d[d.len() - n + i];
    for i in 0..n {
        assert_eq!(alpha_at(&out, i), alpha_at(&input, i), "alpha {i}");
        if alpha_at(&input, i) > 0 {
            assert_eq!(
                out[i],
                input[i],
                "luma {i} under alpha {}",
                alpha_at(&input, i)
            );
        }
    }
}

#[test]
fn a_corner_drawing_leaves_the_rest_untouched() {
    let input = planes(SIZE.0, SIZE.1, false, 3);
    let p = footage(
        &[(
            "corner",
            r##"effect corner() {
  picture
  draw("""<svg><rect width="16" height="8" fill="#fff"/></svg>""")
}"##,
        )],
        10,
    );
    let c = composer(&p, SIZE, false);
    let out = run(
        &c,
        0,
        Some((&input, false, Rect::full(SIZE.0, SIZE.1))),
        SIZE,
    );
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            let got = sample(&out, SIZE, false, x, y);
            if x < 16 && y < 8 {
                assert_eq!(got[0], 235, "white luma at {x},{y}");
                if x < 14 && y < 8 {
                    assert_eq!((got[1], got[2]), (128, 128), "white chroma at {x},{y}");
                }
            } else if x > 17 || y > 8 {
                assert_eq!(
                    got,
                    sample(&input, SIZE, false, x, y),
                    "untouched at {x},{y}"
                );
            }
        }
    }
}

#[test]
fn letterboxed_pictures_keep_their_bars_and_are_transparent_outside() {
    let mut input = planes(SIZE.0, SIZE.1, false, 4);
    // Bars of 6 rows at the top and the bottom, black as FFmpeg pads them.
    let (w, h) = (SIZE.0 as usize, SIZE.1 as usize);
    for y in (0..6).chain(h - 6..h) {
        input[y * w..(y + 1) * w].fill(16);
    }
    let inside = Rect {
        x: 0,
        y: 6,
        w: SIZE.0,
        h: SIZE.1 - 12,
    };
    let p = footage(&[("same", "effect same() {\n  picture\n}")], 10);
    let out = run(
        &composer(&p, SIZE, false),
        0,
        Some((&input, false, inside)),
        SIZE,
    );
    assert!(out == input, "identity on V1 with bars");
    // As an overlay, the bars are transparent.
    let out = run(
        &composer(&p, SIZE, true),
        0,
        Some((&input, false, inside)),
        SIZE,
    );
    assert_eq!(sample(&out, SIZE, true, 10, 2)[3], 0);
    assert_eq!(sample(&out, SIZE, true, 10, 20)[3], 255);
    // A fill under the picture shows in the bars.
    let p = footage(
        &[(
            "under",
            "effect under() {\n  fill(\"#ff0000\")\n  picture\n}",
        )],
        10,
    );
    let out = run(
        &composer(&p, SIZE, false),
        0,
        Some((&input, false, inside)),
        SIZE,
    );
    assert_eq!(&sample(&out, SIZE, false, 10, 2)[..3], &[63, 102, 240]);
}

#[test]
fn opacity_over_time() {
    let input = planes(SIZE.0, SIZE.1, false, 5);
    let p = footage(
        &[(
            "fade",
            "effect fade() {\n  picture\n  fill(\"#000000\") | opacity(ramp(t, 0s, 1s))\n}",
        )],
        50,
    );
    let c = composer(&p, SIZE, false);
    let full = Rect::full(SIZE.0, SIZE.1);
    // At the start the fill is invisible and costs nothing: bit-exact.
    assert!(run(&c, 0, Some((&input, false, full)), SIZE) == input);
    // After a second, black.
    let end = run(&c, 25, Some((&input, false, full)), SIZE);
    assert!(end[..(SIZE.0 * SIZE.1) as usize].iter().all(|&y| y == 16));
    // At 12 frames the black is at 0.48, so the picture keeps 0.52 of its RGB and of its luma
    // above 16.
    let half = run(&c, 12, Some((&input, false, full)), SIZE);
    let mid = sample(&half, SIZE, false, 30, 20)[0];
    let src = sample(&input, SIZE, false, 30, 20)[0];
    let want = 16.0 + (f64::from(src.clamp(16, 235)) - 16.0) * 0.52;
    assert!((f64::from(mid) - want).abs() <= 3.0, "{mid} against {want}");
}

#[test]
fn two_effects_in_a_row() {
    let input = planes(SIZE.0, SIZE.1, false, 6);
    let p = footage(
        &[
            (
                "left",
                r##"effect left() {
  picture
  draw("""<svg><rect width="8" height="36" fill="#000"/></svg>""")
}"##,
            ),
            (
                "right",
                r##"effect right() {
  picture | opacity(1)
  draw("""<svg><rect x="56" width="8" height="36" fill="#fff"/></svg>""")
}"##,
            ),
        ],
        10,
    );
    let out = run(
        &composer(&p, SIZE, false),
        0,
        Some((&input, false, Rect::full(SIZE.0, SIZE.1))),
        SIZE,
    );
    assert_eq!(
        sample(&out, SIZE, false, 2, 10)[0],
        16,
        "the first effect's drawing"
    );
    assert_eq!(
        sample(&out, SIZE, false, 60, 10)[0],
        235,
        "the second effect's drawing"
    );
    assert_eq!(
        sample(&out, SIZE, false, 30, 10),
        sample(&input, SIZE, false, 30, 10),
        "the picture between them, through both effects"
    );
}

#[test]
fn a_drawn_source_gets_its_look_before_its_effects() {
    let svg = r##"<svg><rect width="64" height="36" fill="#808080"/></svg>"##;
    let mut p = drawn(svg, &[("same", "effect same() {\n  picture\n}")], 10);
    p.look = Some(Look {
        grade: Grade {
            exposure: 1.0,
            ..Grade::default()
        },
        lut: None,
    });
    let out = run(&composer(&p, SIZE, false), 0, None, SIZE);
    let graded = sample(&out, SIZE, false, 30, 20)[0];
    // Without the look the grey is luma 126; one stop brighter is clearly more.
    let plain = run(&composer(&drawn(svg, &[], 10), SIZE, false), 0, None, SIZE);
    assert_eq!(sample(&plain, SIZE, false, 30, 20)[0], 126);
    assert!(graded > 150, "{graded}");
    // A LUT that inverts, from the library.
    let text = invert_cube();
    let file = LutFile {
        path: "/luts/invert.cube".into(),
        fingerprint: "00000000000000aa-30".into(),
    };
    let mut lib = Library::new();
    lib.add_lut(&file, &text).unwrap();
    p.look = Some(Look {
        grade: Grade::default(),
        lut: Some(Lut {
            path: file.path.clone(),
            fingerprint: file.fingerprint.clone(),
            mix: 1.0,
        }),
    });
    let out = run(&composer_with(&p, lib, SIZE, false), 0, None, SIZE);
    // #808080 inverted is #7f7f7f.
    assert_eq!(sample(&out, SIZE, false, 30, 20)[0], 125);
}

#[test]
fn a_drawn_source_is_cropped_and_fitted_before_its_effects() {
    // A white left half: cropping away the left half leaves black, fitted into the frame.
    let svg = r##"<svg><rect width="64" height="36" fill="#000"/><rect width="32" height="36" fill="#fff"/></svg>"##;
    let mut p = drawn(svg, &[("same", "effect same() {\n  picture\n}")], 10);
    p.crop = [0.5, 0.0, 0.0, 0.0];
    let out = run(&composer(&p, SIZE, true), 0, None, SIZE);
    let r = p.picture_rect(SIZE).unwrap();
    let (x, y) = (
        (r.x + i64::from(r.w) / 2) as u32,
        (r.y + i64::from(r.h) / 2) as u32,
    );
    assert_eq!(
        sample(&out, SIZE, true, x, y)[0],
        16,
        "only the black half is left"
    );
    assert_eq!(sample(&out, SIZE, true, x, y)[3], 255);
    // Half the width, fitted by height: 32x36 in the middle, transparent at both sides.
    assert_eq!((r.x, r.y, r.w, r.h), (16, 0, 32, 36));
    assert_eq!(sample(&out, SIZE, true, 15, 18)[3], 0, "transparent around");
    assert_eq!(sample(&out, SIZE, true, 48, 18)[3], 0, "transparent around");
    assert_eq!(sample(&out, SIZE, true, 16, 18)[3], 255);
    assert_eq!(sample(&out, SIZE, true, 47, 18)[3], 255);
}

/// Straight alpha in and out: a translucent source under a translucent layer.
#[test]
fn alpha_sources_combine_with_layers() {
    let (w, h) = SIZE;
    let n = (w * h) as usize;
    let c = (w as usize).div_ceil(2) * (h as usize).div_ceil(2);
    // Grey at alpha 128 on the left half, transparent on the right.
    let mut input = vec![126u8; n];
    input.extend(std::iter::repeat_n(128u8, 2 * c));
    input.extend((0..n).map(|i| if (i % w as usize) < 32 { 128 } else { 0 }));
    let p = footage(
        &[(
            "band",
            r##"effect band() {
  picture
  draw("""<svg><rect y="10" width="64" height="10" fill="#fff"/></svg>""") | opacity(0.5)
}"##,
        )],
        10,
    );
    let out = run(
        &composer(&p, SIZE, true),
        0,
        Some((&input, true, Rect::full(w, h))),
        SIZE,
    );
    // Untouched: copied.
    assert_eq!(sample(&out, SIZE, true, 10, 2), [126, 128, 128, 128]);
    assert_eq!(sample(&out, SIZE, true, 50, 2)[3], 0);
    // White at 0.5 (alpha 128) over alpha 128: 128 + 128 * 127 / 255 = 191.75 -> 192.
    assert_eq!(sample(&out, SIZE, true, 10, 14)[3], 192);
    // Over nothing: alpha 128, white.
    assert_eq!(sample(&out, SIZE, true, 50, 14), [235, 128, 128, 128]);
}

/// `lut(...)` on the clip's picture, from the library.
#[test]
fn a_lut_on_the_picture() {
    let (w, h) = SIZE;
    let n = (w * h) as usize;
    let c = (w as usize).div_ceil(2) * (h as usize).div_ceil(2);
    let mut input = vec![126u8; n];
    input.extend(std::iter::repeat_n(128u8, 2 * c));
    let file = LutFile {
        path: "/luts/invert.cube".into(),
        fingerprint: "00000000000000aa-30".into(),
    };
    let mut p = footage(
        &[("inv", "effect inv() {\n  picture | lut(\"invert.cube\")\n}")],
        10,
    );
    p.effects
        .get_mut("inv")
        .unwrap()
        .luts
        .insert("invert.cube".into(), file.clone());
    let mut lib = Library::new();
    lib.add_lut(&file, &invert_cube()).unwrap();
    let out = run(
        &composer_with(&p, lib, SIZE, false),
        0,
        Some((&input, false, Rect::full(w, h))),
        SIZE,
    );
    // Luma 126 is RGB 128 (limited range); inverted 127, luma 125.
    assert_eq!(sample(&out, SIZE, false, 5, 5), [125, 128, 128, 255]);
}

fn invert_cube() -> String {
    let mut text = String::from("LUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                text.push_str(&format!("{} {} {}\n", 1 - r, 1 - g, 1 - b));
            }
        }
    }
    text
}

/// Small frames computed by hand: red over black at half opacity, and 25 % white over grey.
#[test]
fn exact_values_of_small_frames() {
    let p = drawn(
        r##"<svg><rect width="4" height="2" fill="#000"/></svg>"##,
        &[(
            "red",
            "effect red() {\n  picture\n  fill(\"#ff0000\") | opacity(0.5)\n}",
        )],
        1,
    );
    let size = (4, 2);
    let out = run(&composer(&p, size, false), 0, None, size);
    // Premultiplied red at 0.5: 128 over black gives RGB (128, 0, 0), R' = 0.502. In BT.709
    // limited range: Y = 16 + 219 * 0.2126 R' = 39.37, U = 128 + 224 * (-0.2126 R' / 1.8556)
    // = 115.12, V = 128 + 224 * (0.7874 R' / 1.5748) = 184.22.
    assert_eq!(sample(&out, size, false, 0, 0)[..3], [39, 115, 184]);
    let p = drawn(
        r##"<svg><rect width="4" height="2" fill="#808080"/></svg>"##,
        &[(
            "white",
            "effect white() {\n  picture\n  fill(\"#ffffff40\")\n}",
        )],
        1,
    );
    let out = run(&composer(&p, size, true), 0, None, size);
    // 64/255 white over 128: 64 + 128 * 191/255 = 159.87 -> 160; Y = 16 + 219 * 160/255 = 153.4.
    assert_eq!(sample(&out, size, true, 1, 1), [153, 128, 128, 255]);
}

#[test]
fn a_composer_is_shared_by_threads() {
    fn shared<T: Send + Sync>() {}
    shared::<Composer>();
}

#[test]
fn threads_give_the_same_bytes() {
    let p = footage(
        &[(
            "moving",
            r##"effect moving() {
  picture | grade(saturation=0.5)
  draw("""<svg><circle cx="{8 + 48 * p}" cy="18" r="6" fill="#ffcc00"/></svg>""") | opacity(0.8)
}"##,
        )],
        12,
    );
    let c = composer(&p, SIZE, true);
    let inputs: Vec<Vec<u8>> = (0..12)
        .map(|i| planes(SIZE.0, SIZE.1, true, 10 + i))
        .collect();
    let full = Rect::full(SIZE.0, SIZE.1);
    let alone: Vec<Vec<u8>> = (0..12)
        .map(|n| run(&c, n as i64, Some((&inputs[n], true, full)), SIZE))
        .collect();
    std::thread::scope(|s| {
        for t in 0..4 {
            let (c, inputs, alone) = (&c, &inputs, &alone);
            s.spawn(move || {
                for n in (0..12).filter(|n| n % 4 == t).rev() {
                    let out = run(c, n as i64, Some((&inputs[n], true, full)), SIZE);
                    assert!(out == alone[n], "frame {n}");
                }
            });
        }
    });
    // And the clock: the circle moves.
    assert!(alone[0] != alone[11]);
}

#[test]
fn errors_say_what_is_missing() {
    let p = footage(&[("same", "effect same() {\n  picture\n}")], 10);
    let c = composer(&p, SIZE, false);
    let mut out = vec![0; c.frame_len()];
    let e = c.paint(0, None, &mut out).unwrap_err();
    assert!(e.message.contains("need its picture"), "{}", e.message);
    let mut p2 = p.clone();
    p2.fx[0].effect = "nothing".into();
    let e = Composer::new(&p2, Arc::new(Library::new()), SIZE, false).unwrap_err();
    assert!(e.message.contains("not defined"), "{}", e.message);
    let p3 = footage(
        &[(
            "graded",
            "effect graded() {\n  picture | lut(\"x.cube\")\n}",
        )],
        10,
    );
    let mut p3 = p3;
    p3.effects.get_mut("graded").unwrap().luts.insert(
        "x.cube".into(),
        LutFile {
            path: "/luts/x.cube".into(),
            fingerprint: "00000000000000bb-1".into(),
        },
    );
    let c = composer(&p3, SIZE, false);
    let input = planes(SIZE.0, SIZE.1, false, 7);
    let mut out = vec![0; c.frame_len()];
    let pic = Picture {
        planes: Planes {
            w: SIZE.0,
            h: SIZE.1,
            data: &input,
            alpha: false,
        },
        inside: Rect::full(SIZE.0, SIZE.1),
    };
    let e = c.paint(0, Some(pic), &mut out).unwrap_err();
    assert!(
        e.message.contains("the LUT /luts/x.cube is not loaded"),
        "{}",
        e.message
    );
}

/// Milliseconds per 1080p frame on one thread, median of 15 (run with `--release --ignored`).
#[test]
#[ignore = "a measurement"]
fn time_of_a_1080p_frame() {
    let size = (1920, 1080);
    let input = planes(size.0, size.1, false, 9);
    let full = Rect::full(size.0, size.1);
    let viewfinder = r##"effect vf() {
  picture
  draw("""<svg viewBox="0 0 1920 1080"><g fill="none" stroke="#fff" stroke-width="6">
<path d="M60 160V60h100M1760 60h100v100M1860 920v100h-100M160 1020H60V920"/></g>
<circle cx="110" cy="110" r="14" fill="#e00"/></svg>""")
}"##;
    let mut text = String::from("LUT_3D_SIZE 33\n");
    for b in 0..33 {
        for g in 0..33 {
            for r in 0..33 {
                let v = |x: i32| (f64::from(x) / 32.0).powf(0.8);
                text.push_str(&format!("{} {} {}\n", v(r), v(g), v(b)));
            }
        }
    }
    let file = LutFile {
        path: "/luts/soft.cube".into(),
        fingerprint: "00000000000000cc-1".into(),
    };
    let cases: [(&str, &str); 5] = [
        ("identity", "effect e() {\n  picture\n}"),
        ("viewfinder", viewfinder),
        ("opacity 0.5", "effect e() {\n  picture | opacity(0.5)\n}"),
        (
            "grade",
            "effect e() {\n  picture | grade(saturation=0.5)\n}",
        ),
        ("lut 33", "effect e() {\n  picture | lut(\"soft.cube\")\n}"),
    ];
    for alpha in [false, true] {
        for (name, source) in cases {
            let mut p = footage(&[("e", source)], 100);
            p.frame = size;
            p.effects
                .get_mut("e")
                .unwrap()
                .luts
                .insert("soft.cube".into(), file.clone());
            let mut lib = Library::new();
            lib.add_lut(&file, &text).unwrap();
            let c = Composer::new(&p, Arc::new(lib), size, alpha).unwrap();
            let mut out = vec![0; c.frame_len()];
            let mut times: Vec<f64> = (0..15)
                .map(|n| {
                    let pic = Picture {
                        planes: Planes {
                            w: size.0,
                            h: size.1,
                            data: &input,
                            alpha: false,
                        },
                        inside: full,
                    };
                    let t = std::time::Instant::now();
                    c.paint(n, Some(pic), &mut out).unwrap();
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            times.sort_by(f64::total_cmp);
            let out_kind = if alpha { "yuva420p" } else { "yuv420p" };
            println!("{name:>12} -> {out_kind}: {:.2} ms", times[7]);
        }
    }
}
