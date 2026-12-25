//! Lint of drawings and effects through the engine (P12.5): texts of drawings that are too small
//! or outside the title-safe area, parts that show nothing, flashes (judged by `inspect q=lint`
//! and exports, not by eval), and answers kept between calls.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq};
use cinecut_media::CancelToken;
use std::path::{Path, PathBuf};

fn dir_for(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cinecut-fx-lint-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("edit.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, src: &str) -> String {
    let r = e.eval(src, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
}

fn lint(e: &mut Engine) -> String {
    let r = e.inspect(
        &InspectReq {
            q: Some("lint".into()),
            ..InspectReq::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

/// The lines of a lint text with `code`.
fn with<'t>(text: &'t str, code: &str) -> Vec<&'t str> {
    text.lines()
        .filter(|l| l.contains(&format!(" {code} ")))
        .collect()
}

#[test]
fn a_small_text_in_a_drawing() {
    let dir = dir_for("small");
    let mut e = engine(&dir);
    let text = eval(
        &mut e,
        r##"project(fps=25, size=(640,360))
card = draw("""<svg viewBox="0 0 {w} {h}">
<rect width="{w}" height="{h}" fill="#123"/>
<text x="60" y="180" font-size="40" fill="#fff">Headline</text>
<text x="60" y="230" font-size="8" fill="#fff">fine print</text>
</svg>""", dur=2s)
timeline(card)
"##,
    );
    // Eval shows it too: texts are judged on every eval.
    assert!(text.contains("TEXT_TOO_SMALL"), "{text}");
    let l = lint(&mut e);
    let small = with(&l, "TEXT_TOO_SMALL");
    assert_eq!(small.len(), 1, "{l}");
    assert!(
        small[0].contains("text \"fine print\" (drawing, line 4:48 of its SVG)")
            && small[0].contains(
                "font height 2.2% of the shorter side of the frame (8 px at 360p) is below 3.5%"
            )
            && small[0].contains("1.58x larger")
            && small[0].contains("[00:00.000..00:02.000]")
            && !small[0].contains("overlay"),
        "{}",
        small[0]
    );
    assert!(with(&l, "TEXT_OUTSIDE_SAFE_AREA").is_empty(), "{l}");
    assert!(with(&l, "EFFECT_EMPTY").is_empty(), "{l}");
    // The policy switches it off by name, like the codes of titles.
    eval(&mut e, "lint_policy(ignore=[\"TEXT_TOO_SMALL\"])");
    assert!(with(&lint(&mut e), "TEXT_TOO_SMALL").is_empty());
}

#[test]
fn a_slide_in_is_not_outside_but_a_text_at_the_edge_is() {
    let dir = dir_for("slide");
    let mut e = engine(&dir);
    eval(
        &mut e,
        r##"project(fps=25, size=(640,360))
card = draw("""<svg viewBox="0 0 {w} {h}">
<text x="{lerp(-300, 60, ease_out(t, 0s, 0.5s))}" y="180" font-size="30" fill="#fff">Sliding in</text>
<text x="4" y="300" font-size="30" fill="#fff">At the edge</text>
</svg>""", dur=4s)
timeline(card)
"##,
    );
    let l = lint(&mut e);
    let outside = with(&l, "TEXT_OUTSIDE_SAFE_AREA");
    assert_eq!(outside.len(), 1, "{l}");
    assert!(
        outside[0].contains("text \"At the edge\" (drawing, line 3:48 of its SVG)")
            && outside[0].contains(
                "leaves the 90% title-safe area of 640x360 in 21 of the 21 sampled frames"
            ),
        "{}",
        outside[0]
    );
}

#[test]
fn an_empty_drawing_in_other_units_inside_a_sequence() {
    let dir = dir_for("empty");
    let mut e = engine(&dir);
    eval(
        &mut e,
        r##"project(fps=25, size=(640,360))
away = draw("""<svg viewBox="0 0 1920 1080"><rect x="2000" y="100" width="200" height="200" fill="#fff"/></svg>""", dur=1s)
blank = draw("""<svg viewBox="0 0 1920 1080"><rect width="1920" height="1080" fill="#fff" fill-opacity="0"/></svg>""", dur=1s)
intro = sequence(away)
timeline(intro, blank)
"##,
    );
    let l = lint(&mut e);
    let empty = with(&l, "EFFECT_EMPTY");
    assert_eq!(empty.len(), 2, "{l}");
    assert!(
        empty[0].contains("the drawing shows nothing in all 5 frames checked: what it draws lies outside the 640x360 frame, at (667, 33) size 67x67 px"),
        "{}",
        empty[0]
    );
    assert!(
        empty[1].contains("every shape is transparent, unpainted or hidden")
            && empty[1].contains("[00:01.000..00:02.000]"),
        "{}",
        empty[1]
    );
}

#[test]
fn a_frame_that_fails_only_in_the_middle_is_an_error() {
    let dir = dir_for("fails");
    let mut e = engine(&dir);
    // Frames 25..37 (1 s to 1.5 s) cannot be drawn; eval checks frames 0, 49 and 99.
    let script = r##"project(fps=25, size=(640,360))
card = draw("""<svg viewBox="0 0 {w} {h}">
<rect width="{w}" height="{h}" fill="{if(t >= 1 and t < 1.5, "nonsense", "#123")}"/>
<text x="60" y="230" font-size="8" fill="#fff">fine print</text>
</svg>""", dur=4s)
timeline(card)
"##;
    let r = e.eval(script, &EvalOpts::default(), &CancelToken::new());
    assert!(!r.ok, "a strict eval refuses it: {}", r.text);
    assert!(
        r.text.contains("ERR invalid result") && r.text.contains("BAD_EFFECT card"),
        "{}",
        r.text
    );
    let lenient = EvalOpts {
        strict: false,
        ..EvalOpts::default()
    };
    let r = e.eval(script, &lenient, &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    let l = lint(&mut e);
    let bad = with(&l, "BAD_EFFECT");
    assert_eq!(bad.len(), 1, "{l}");
    assert!(
        bad[0].starts_with("ERROR BAD_EFFECT card [00:01.160..00:01.200]: frame 29 of the clip cannot be drawn (drawing, line 2:")
            && bad[0].contains("of its SVG)")
            && bad[0].contains("nonsense")
            && bad[0].ends_with("; 2 of the 21 frames checked fail; change the expression or the drawing so that every frame can be drawn"),
        "{}",
        bad[0]
    );
    // The frames that could be read are still judged; no part is called empty.
    assert_eq!(with(&l, "TEXT_TOO_SMALL").len(), 1, "{l}");
    assert!(with(&l, "EFFECT_EMPTY").is_empty(), "{l}");
    // The answer is kept with the facts.
    let work = e.lint_work();
    assert_eq!(lint(&mut e), l);
    assert_eq!(e.lint_work().facts, work.facts);
    // An export says it before it starts.
    let out = dir.join("out.mp4");
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.to_string_lossy().into_owned()),
            ..ExportReq::default()
        },
        &CancelToken::new(),
    );
    assert!(!r.ok && r.text.contains("BAD_EFFECT card"), "{}", r.text);
    assert!(!out.exists());
}

/// `(x, y)` of "in x of the y sampled frames".
fn sampled(line: &str) -> (usize, usize) {
    let rest = line.split(" in ").last().unwrap();
    let mut words = rest.split(' ');
    let x = words.next().unwrap().parse().unwrap();
    let y = words.nth(2).unwrap().parse().unwrap();
    (x, y)
}

#[test]
fn texts_of_one_element_are_counted_in_frames() {
    let dir = dir_for("counts");
    let mut e = engine(&dir);
    // Twelve texts of one element in every frame of a clip of 30 frames, all at the edge; and
    // a countdown whose one text says READY, SET and GO, at the edge too.
    eval(
        &mut e,
        r##"project(fps=25, size=(640,360))
loop = draw("""<svg viewBox="0 0 {w} {h}">{for k in range(12)}<text x="4" y="{30 + k * 25}" font-size="20" fill="#fff">w{k}</text>{end}</svg>""", dur=30f)
count = draw("""<svg viewBox="0 0 {w} {h}"><text x="4" y="180" font-size="40" fill="#fff">{if(t < 1, "READY", if(t < 2, "SET", "GO"))}</text></svg>""", dur=3s)
timeline(loop, count)
"##,
    );
    let l = lint(&mut e);
    let outside = with(&l, "TEXT_OUTSIDE_SAFE_AREA");
    assert_eq!(outside.len(), 2, "{l}");
    let (x, y) = sampled(outside[0]);
    assert!(x == y && y <= 30, "{}", outside[0]);
    assert!(
        outside[0].contains("TEXT_OUTSIDE_SAFE_AREA loop ")
            && outside[0]
                .contains("text \"w11\" and 11 more texts of this element (drawing, line 1:"),
        "{}",
        outside[0]
    );
    let (x, y) = sampled(outside[1]);
    assert!(x == y && y <= 75, "{}", outside[1]);
    assert!(
        outside[1].contains("TEXT_OUTSIDE_SAFE_AREA count ")
            && outside[1]
                .contains("text \"GO\" and 2 more texts of this element (drawing, line 1:"),
        "{}",
        outside[1]
    );
}

#[test]
fn dust_too_small_to_see_never_stops_an_export() {
    let Some((dir, mut e)) = footage("dust") else {
        return;
    };
    // An old print's dust over 100 frames: specks of random sizes, and one of r=0.0003 every
    // third frame, far under a pixel in the lint's frames of 160 px (it stopped the export).
    let text = eval(
        &mut e,
        r##"project(fps=25, size=(640,360))
leader = draw("""<svg viewBox="0 0 {w} {h}">
<rect width="{w}" height="{h}" fill="#222"/>
<circle cx="{w / 2}" cy="{h / 2}" r="{0.0003 * mod(frame, 3)}" fill="#fff"/>
{for k in range(12)}<circle cx="{w * random(k, frame, 1)}" cy="{h * random(k, frame, 2)}" r="{h * 0.004 * random(k, frame, 3)}" fill="#fff" opacity="0.8"/>{end}
</svg>""", dur=4s)
timeline(leader)
"##,
    );
    assert!(!text.contains("BAD_EFFECT"), "{text}");
    let l = lint(&mut e);
    assert!(with(&l, "BAD_EFFECT").is_empty(), "{l}");
    assert!(with(&l, "FLASHING").is_empty(), "{l}");
    assert_eq!(
        e.lint_work().grids,
        100,
        "every frame was drawn for flashes"
    );
    let out = dir.join("out.mp4");
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.to_string_lossy().into_owned()),
            ..ExportReq::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok && !r.text.contains("BAD_EFFECT"), "{}", r.text);
    assert!(out.is_file());
}

#[test]
fn a_cancelled_lint_keeps_no_answer() {
    let dir = dir_for("cancel");
    let mut e = engine(&dir);
    eval(
        &mut e,
        r##"project(fps=25, size=(320,180))
strobe = draw("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h}" fill="{if(blink(t, 0.2s), "#fff", "#000")}"/></svg>""", dur=2s)
timeline(strobe)
"##,
    );
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let req = InspectReq {
        q: Some("lint".into()),
        ..InspectReq::default()
    };
    let r = e.inspect(&req, &cancelled);
    assert!(!r.ok && r.text == "ERR cancelled", "{}", r.text);
    assert_eq!(e.lint_work().grids, 0);
    let out = dir.join("out.mp4");
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.to_string_lossy().into_owned()),
            ..ExportReq::default()
        },
        &cancelled,
    );
    assert!(
        !r.ok
            && r.text
                .starts_with("ERR cancelled\n(no file was written to "),
        "{}",
        r.text
    );
    assert!(!out.exists());
    // Nothing was kept: the next lint draws the frames and finds the flashes.
    let l = lint(&mut e);
    assert_eq!(with(&l, "FLASHING").len(), 1, "{l}");
    assert_eq!(e.lint_work().grids, 50);
}

#[test]
fn the_size_advice_removes_the_warning() {
    let dir = dir_for("advice");
    let mut e = engine(&dir);
    let script = |size: &str| {
        format!(
            r##"project(fps=25, size=(640,360))
card = draw("""<svg viewBox="0 0 {{w}} {{h}}"><text x="60" y="200" font-size="{size}" fill="#fff">almost large enough</text></svg>""", dur=1s)
timeline(card)
"##
        )
    };
    // 12.6 px is 3.5% of 360; 12 px is 5% short of it.
    eval(&mut e, &script("12"));
    let l = lint(&mut e);
    let small = with(&l, "TEXT_TOO_SMALL");
    assert_eq!(small.len(), 1, "{l}");
    assert!(
        small[0].ends_with("make its font-size 1.05x larger"),
        "{}",
        small[0]
    );
    // 12 x 1.05
    eval(&mut e, &script("12.6"));
    let l = lint(&mut e);
    assert!(with(&l, "TEXT_TOO_SMALL").is_empty(), "{l}");
    // A factor that is not round is rounded up: 12.6 / 12.2 = 1.033 -> 1.04.
    eval(&mut e, &script("12.2"));
    let l = lint(&mut e);
    let small = with(&l, "TEXT_TOO_SMALL");
    assert!(
        small.len() == 1 && small[0].ends_with("make its font-size 1.04x larger"),
        "{l}"
    );
    eval(&mut e, &script("12.688"));
    let l = lint(&mut e);
    assert!(with(&l, "TEXT_TOO_SMALL").is_empty(), "{l}");
}

#[test]
fn one_definition_on_many_clips_is_one_finding() {
    let dir = dir_for("group");
    let mut e = engine(&dir);
    let text = eval(
        &mut e,
        r##"project(fps=25, size=(640,360))
effect tag(name) {
  draw("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h}" fill="#123"/><text x="60" y="200" font-size="8" fill="#fff">{name}</text></svg>""")
}
timeline(tag("Ann", dur=1s), tag("Bob", dur=1s), tag("Cy", dur=1s), tag("Di", dur=1s), tag("Ed", dur=1s), tag("Flo", dur=1s))
gus = place(tag("Gus", dur=2s) | transform(scale=0.5), at=0.5s)
card = draw("""<svg viewBox="0 0 {w} {h}"><text x="60" y="200" font-size="8" fill="#fff">own card</text></svg>""", dur=1s)
again = draw("""<svg viewBox="0 0 {w} {h}"><text x="60" y="200" font-size="8" fill="#fff">own card</text></svg>""", dur=1s)
place(card, at=3s)
place(again, at=4.5s)
"##,
    );
    // Eval shows one line for the six clips of one definition.
    assert_eq!(with(&text, "TEXT_TOO_SMALL").len(), 4, "{text}");
    let l = lint(&mut e);
    let small = with(&l, "TEXT_TOO_SMALL");
    assert_eq!(small.len(), 4, "{l}");
    let tags: Vec<&&str> = small
        .iter()
        .filter(|l| l.contains("(drawing tag,"))
        .collect();
    assert_eq!(tags.len(), 2, "{l}");
    assert!(
        tags[0].starts_with(
            "WARN TEXT_TOO_SMALL clip_1 [00:00.000..00:01.000]: text \"Ann\" (drawing tag, line 2:"
        ) && tags[0].ends_with(
            "make its font-size 1.58x larger; also on 5 more clips: clip_2, clip_3, clip_4, …"
        ),
        "{}",
        tags[0]
    );
    // The tag shown at half its size has its own finding: its fix differs.
    assert!(
        tags[1].contains("text \"Gus\"")
            && tags[1].ends_with(
                "make its font-size 3.15x larger, or show the overlay larger (scale 0.50)"
            ),
        "{}",
        tags[1]
    );
    // Inline drawings keep a finding each, even with the same text.
    let own: Vec<&&str> = small
        .iter()
        .filter(|l| l.contains("\"own card\""))
        .collect();
    assert_eq!(own.len(), 2, "{l}");
    assert!(own.iter().all(|l| !l.contains("also on")), "{l}");
}

#[test]
fn an_effect_empty_on_some_clips_names_them() {
    let Some((_dir, mut e)) = footage("some") else {
        return;
    };
    let wash = r##"effect wash(amount) {
  picture
  fill("#ffffff") | opacity(amount)
}
"##;
    let script = format!(
        "project(fps=25, size=(320,180))\n{wash}{SAME}a = load(\"red25.mp4\")\ntimeline(a | trim(0s, 1s) | wash(0), a | trim(1s, 2s) | wash(0.5), a | trim(2s, 3s) | wash(0), a | trim(0s, 1s) | same(), a | trim(1s, 2s) | same())\n"
    );
    eval(&mut e, &script);
    let l = lint(&mut e);
    let empty = with(&l, "EFFECT_EMPTY");
    assert_eq!(empty.len(), 2, "{l}");
    // Where it works on another clip, the clips where it does not are named.
    assert!(
        empty[0].starts_with("WARN EFFECT_EMPTY clip_1 [00:00.000..00:01.000]: effect wash changes nothing")
            && empty[0].ends_with("; also on 1 more clip: clip_3; it works on 1 other clip that uses it, so look at the arguments of these uses"),
        "{}",
        empty[0]
    );
    // Empty on every clip that uses it: one finding about the definition.
    assert!(
        empty[1].starts_with(
            "WARN EFFECT_EMPTY clip_4 [00:03.000..00:04.000]: effect same changes nothing"
        ) && empty[1].ends_with(
            "(opacity, conditions; inspect q=effects id=same); also on 1 more clip: clip_5"
        ),
        "{}",
        empty[1]
    );
}

/// Footage under drawings and effects: FFmpeg is needed.
fn footage(tag: &str) -> Option<(PathBuf, Engine)> {
    if !common::ffmpeg_available() {
        return None;
    }
    let dir = common::workdir(&format!("fx-lint-{tag}"));
    let e = engine(&dir);
    Some((dir, e))
}

#[test]
fn an_overlay_shown_small_makes_its_text_too_small() {
    let Some((_dir, mut e)) = footage("overlay") else {
        return;
    };
    let script = |scale: &str| {
        format!(
            r##"project(fps=25, size=(640,360))
a = load("red25.mp4")
timeline(a | trim(0s, 3s))
strap = draw("""<svg viewBox="0 0 {{w}} {{h}}"><rect x="100" y="140" width="440" height="80" fill="#036"/><text x="120" y="190" font-size="24" fill="#fff">Ann Lee, director</text></svg>""", dur=2s)
s = place(strap | transform(scale={scale}), at=0.5s)
"##
        )
    };
    eval(&mut e, &script("1"));
    let l = lint(&mut e);
    assert!(with(&l, "TEXT_TOO_SMALL").is_empty(), "{l}");
    eval(&mut e, &script("0.4"));
    let l = lint(&mut e);
    let small = with(&l, "TEXT_TOO_SMALL");
    assert_eq!(small.len(), 1, "{l}");
    assert!(
        small[0].contains("text \"Ann Lee, director\" (drawing, line 1:136 of its SVG)")
            && small[0]
                .contains("font height 2.7% of the shorter side of the frame (10 px at 360p)")
            && small[0].contains(
                "make its font-size 1.32x larger, or show the overlay larger (scale 0.40)"
            )
            && small[0].contains("[00:00.480..00:02.480]"),
        "{}",
        small[0]
    );
}

const FLICKER: &str = r##"effect flicker() {
  picture
  fill("#ffffff") | opacity(if(blink(t, 0.2s), 1, 0))
}
"##;

const DOT: &str = r##"effect dot() {
  picture
  draw("""<svg viewBox="0 0 {w} {h}"><circle cx="{w * 0.09}" cy="{h * 0.15}" r="{h * 0.02}" fill="red" opacity="{if(blink(t, 1s), 1, 0)}"/></svg>""")
}
"##;

const SAME: &str = "effect same() {\n  picture\n}\n";

#[test]
fn effects_over_footage() {
    let Some((dir, mut e)) = footage("effects") else {
        return;
    };
    let script = format!(
        "project(fps=25, size=(320,180))\n{FLICKER}{DOT}{SAME}a = load(\"red25.mp4\")\nb = load(\"blue.mp4\")\nc = load(\"red.mp4\")\ntimeline(a | trim(0s, 3s) | flicker(), b | trim(0s, 2s) | dot(), c | trim(0s, 1s) | same())\n"
    );
    let text = eval(&mut e, &script);
    // Eval judges no flashes.
    assert!(!text.contains("FLASHING"), "{text}");
    let l = lint(&mut e);
    // The flicker flashes; the dot that blinks once a second does not.
    let flashing = with(&l, "FLASHING");
    assert_eq!(flashing.len(), 1, "{l}");
    assert!(
        flashing[0].contains("FLASHING clip_1 ")
            && flashing[0].contains("flash up to 5 times in one second")
            // From the first change of brightness (frame 3) to the last.
            && flashing[0].contains("[00:00.120..00:02.960]")
            && flashing[0].contains("the footage itself, what lies under an overlay and saturated red flashes are not judged"),
        "{}",
        flashing[0]
    );
    let empty = with(&l, "EFFECT_EMPTY");
    assert_eq!(empty.len(), 1, "{l}");
    assert!(
        empty[0].contains("effect same changes nothing: it shows the clip's picture as it is in all 5 frames checked")
            && empty[0].contains("inspect q=effects id=same")
            && empty[0].contains("[00:05.000..00:06.000]"),
        "{}",
        empty[0]
    );
    // The answers are kept: a second lint of the same project composes nothing.
    let before = e.lint_work();
    assert!(before.composers >= 3 && before.grids > 0, "{before:?}");
    let again = lint(&mut e);
    let after = e.lint_work();
    assert_eq!(again, l);
    assert_eq!(
        (after.composers, after.facts, after.grids),
        (before.composers, before.facts, before.grids)
    );
    // An export warns and goes on.
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(dir.join("out.mp4").to_string_lossy().into_owned()),
            ..ExportReq::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    assert!(dir.join("out.mp4").is_file());
    let flashing = with(&r.text, "FLASHING");
    assert_eq!(flashing.len(), 1, "{}", r.text);
    assert_eq!(
        e.lint_work().grids,
        after.grids,
        "the export used the kept answer"
    );
}

#[test]
fn projects_without_drawings_and_effects_cost_nothing() {
    let Some((_dir, mut e)) = footage("plain") else {
        return;
    };
    eval(
        &mut e,
        "project(fps=25, size=(320,180))\na = load(\"red25.mp4\")\ntimeline(a | trim(0s, 2s))\nt = title(\"tiny\", at=0s, dur=1s, size=0.02)\n",
    );
    let l = lint(&mut e);
    let expected = cinecut_engine::lint::lint(
        e.project(),
        e.cache(),
        None,
        e.backend().map(|b| b.caps.tonemap),
    );
    let lines: Vec<String> = expected.iter().map(|d| d.to_string()).collect();
    assert!(l.ends_with(&lines.join("\n")), "{l}\n---\n{lines:?}");
    assert_eq!(with(&l, "TEXT_TOO_SMALL").len(), 1, "{l}");
    assert_eq!(e.lint_work(), cinecut_engine::fx_lint::LintWork::default());
}

/// The time lint adds to eval with 20 painted clips of 10 s (half drawn cards with texts, half
/// footage-free drawings under a lower third that fades), first and second run, and of the first
/// and second `inspect q=lint` with flashes. Run with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn time_of_lint_on_eval() {
    let dir = dir_for("time");
    let mut e = engine(&dir);
    let mut script = String::from(
        r##"project(fps=25, size=(1280,720))
effect strap(name="") {
  k = ease_out(t, 0s, 0.5s) * (1 - ease_in(t, dur - 0.5s, dur))
  picture
  draw("""<svg viewBox="0 0 {w} {h}"><rect x="{w * 0.05}" y="{h * 0.72}" width="{w * 0.45}" height="{h * 0.14}" fill="#1d3557"/><text x="{w * 0.07}" y="{h * 0.81}" font-size="{h * 0.06}" fill="#f1faee">{name}</text></svg>""") | opacity(k)
}
"##,
    );
    let mut names = Vec::new();
    for i in 0..20 {
        let name = format!("c{i}");
        if i % 2 == 0 {
            script.push_str(&format!(
                "{name} = draw(\"\"\"<svg viewBox=\"0 0 {{w}} {{h}}\"><rect width=\"{{w}}\" height=\"{{h}}\" fill=\"#123\"/><text x=\"100\" y=\"360\" font-size=\"60\" fill=\"#fff\">Chapter {i}</text><text x=\"100\" y=\"420\" font-size=\"30\" fill=\"#fc0\">{{timecode(t)}}</text></svg>\"\"\", dur=10s)\n"
            ));
        } else {
            script.push_str(&format!(
                "{name} = draw(\"\"\"<svg viewBox=\"0 0 {{w}} {{h}}\"><rect width=\"{{w}}\" height=\"{{h}}\" fill=\"#345\"/><circle cx=\"{{w * p}}\" cy=\"200\" r=\"40\" fill=\"#fff\"/></svg>\"\"\", dur=10s) | strap(name=\"Person {i}\")\n"
            ));
        }
        names.push(name);
    }
    script.push_str(&format!("timeline({})\n", names.join(", ")));
    let opts = |replace| EvalOpts {
        replace,
        ..EvalOpts::default()
    };
    for (what, replace) in [("first eval", false), ("second eval", true)] {
        let before = e.lint_work();
        let t = std::time::Instant::now();
        let r = e.eval(&script, &opts(replace), &CancelToken::new());
        assert!(r.ok, "{}", r.text);
        let total = t.elapsed();
        let w = e.lint_work();
        println!(
            "{what}: {:.0} ms in all, lint of drawings and effects {:.0} ms ({} composers, {} frames read)",
            total.as_secs_f64() * 1000.0,
            (w.time - before.time).as_secs_f64() * 1000.0,
            w.composers - before.composers,
            w.facts - before.facts
        );
    }
    for what in ["first lint", "second lint"] {
        let before = e.lint_work();
        let t = std::time::Instant::now();
        let text = lint(&mut e);
        let total = t.elapsed();
        let w = e.lint_work();
        println!(
            "{what}: {:.0} ms in all, drawings and effects {:.0} ms ({} composers, {} grids); {}",
            total.as_secs_f64() * 1000.0,
            (w.time - before.time).as_secs_f64() * 1000.0,
            w.composers - before.composers,
            w.grids - before.grids,
            text.lines().next().unwrap_or("")
        );
    }
}
