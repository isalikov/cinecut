//! Tests of effects: every function and operator, templates, errors with their places, limits,
//! binding and determinism.

use super::*;
use crate::parser::parse_fx_expr;
use cinecut_model::project::{Curve, Ease, Key, key_value};

/// Widths of a monospaced font: half the size per character (bold: 0.6, a font file: 0.55).
struct Mono;

impl TextMeasure for Mono {
    fn width(
        &self,
        text: &str,
        size: f64,
        weight: u16,
        font: Option<&FontFile>,
    ) -> Result<f64, String> {
        let per = match (font, weight) {
            (Some(_), _) => 0.55,
            (None, 700) => 0.6,
            _ => 0.5,
        };
        Ok(text.chars().count() as f64 * size * per)
    }
}

fn stage() -> Stage {
    Stage {
        width: 1920,
        height: 1080,
        fps: Rate::fps(25),
        frames: 51,
    }
}

fn secs(s: f64) -> Time {
    Time::from_secs_f64(s).unwrap()
}

/// A value as the tables write it.
fn show(v: &V) -> String {
    match v {
        V::Num(x) => value::num_text(*x),
        V::Bool(b) => b.to_string(),
        V::Text(s) => format!("{s:?}"),
        V::List(items) => format!(
            "[{}]",
            items.iter().map(show).collect::<Vec<_>>().join(", ")
        ),
        V::Image(f) => image_ref(f),
        V::Font(f) => font_ref(f),
    }
}

fn files_with<'a>(
    drawings: &'a BTreeMap<String, String>,
    images: &'a BTreeMap<String, ImageFile>,
    fonts: &'a BTreeMap<String, FontFile>,
    luts: &'a BTreeMap<String, LutFile>,
) -> Files<'a> {
    Files {
        drawings,
        images,
        fonts,
        luts,
    }
}

/// The value of `expr` at time `t` (no parameters), or the error with its place.
fn eval_at(expr: &str, t: f64) -> Result<String, String> {
    let ast = parse_fx_expr(expr).map_err(|e| format!("{}: {}", e.span, e.message))?;
    let files = Files::default();
    let mut c = compile::Compiler::new(expr, &files, None);
    let node = c
        .expr(&ast)
        .map_err(|f| format!("{}: {}", f.pos.span, f.msg))?;
    let inner = ir::Inner {
        name: "e".into(),
        params: Vec::new(),
        defaults: Vec::new(),
        kinds: Vec::new(),
        items: Vec::new(),
        slots: 0,
        uses_picture: false,
        files: vec![None],
        images: Vec::new(),
        fonts: Vec::new(),
        luts: Vec::new(),
    };
    let mut cx = context(&inner, stage(), secs(t), Some(&Mono));
    cx.eval(&node)
        .map(|v| show(&v))
        .map_err(|f| format!("{}: {}", f.pos.span, f.msg))
}

fn eval(expr: &str) -> String {
    eval_at(expr, 0.0).unwrap_or_else(|e| panic!("{expr}: {e}"))
}

fn eval_err(expr: &str) -> String {
    match eval_at(expr, 0.0) {
        Ok(v) => panic!("{expr} gave {v}"),
        Err(e) => e,
    }
}

fn compile(src: &str) -> Effect {
    Effect::compile(src, &Files::default())
        .unwrap_or_else(|e| panic!("{}", e.render(src, &Files::default())))
}

fn compile_err(src: &str) -> String {
    match Effect::compile(src, &Files::default()) {
        Ok(_) => panic!("compiled: {src}"),
        Err(e) => e.to_string(),
    }
}

fn bind(fx: &Effect) -> Bound {
    fx.bind(&BTreeMap::new(), stage()).unwrap()
}

/// The SVG of the only drawing of the first frame layer.
fn svg_at(fx: &Effect, args: &[(&str, FxValue)], t: f64) -> Result<String, String> {
    let args: BTreeMap<String, FxValue> = args
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    let b = fx.bind(&args, stage()).map_err(|e| e.to_string())?;
    let layers = b.frame(secs(t), &Mono).map_err(|e| e.to_string())?;
    layers
        .into_iter()
        .find_map(|l| match l.kind {
            LayerKind::Drawing(d) => Some(d.svg),
            _ => None,
        })
        .ok_or_else(|| "no drawing".to_string())
}

/// A template rendered at `t`, inside `<t>…</t>` in a one-layer effect without parameters: the
/// template starts at 2:14.
fn render(template: &str, t: f64) -> Result<String, String> {
    let src = format!("effect e() {{\n  draw(\"\"\"<t>{template}</t>\"\"\")\n}}");
    let fx = Effect::compile(&src, &Files::default()).map_err(|e| e.to_string())?;
    let svg = svg_at(&fx, &[], t)?;
    Ok(svg[3..svg.len() - 4].to_string())
}

#[test]
fn operators_and_literals() {
    for (expr, want) in [
        ("1 + 2", "3"),
        ("7 / 2", "3.5"),
        ("2 * 3 - 1", "5"),
        ("1 + 2 * 3", "7"),
        ("(1 + 2) * 3", "9"),
        ("-2 + 5", "3"),
        ("- -2", "2"),
        ("0.35s", "0.35"),
        ("500ms", "0.5"),
        ("10f", "0.4"),
        ("50%", "0.5"),
        ("1.5min", "90"),
        ("01:15.5", "75.5"),
        ("1:00:01", "3601"),
        ("-6db", "-6"),
        ("true + 1", "2"),
        ("-true", "-1"),
        ("1 < 2", "true"),
        ("2 <= 2", "true"),
        ("3 > 4", "false"),
        ("3 >= 4", "false"),
        ("1 == 1", "true"),
        ("1 != 1", "false"),
        ("\"a\" == \"a\"", "true"),
        ("\"a\" != \"b\"", "true"),
        ("true == false", "false"),
        ("[1, \"a\"] == [1, \"a\"]", "true"),
        ("[1, 2] == [1, 3]", "false"),
        ("not true", "false"),
        ("not not true", "true"),
        ("true and false", "false"),
        ("false or true", "true"),
        ("1 < 2 and 2 < 3", "true"),
        ("not 1 > 2", "true"),
        ("1 + 2 == 3", "true"),
        ("false and true or true", "true"),
        ("not false and false", "false"),
        ("false and 1 / 0 > 1", "false"),
        ("true or 1 / 0 > 1", "true"),
        ("\"a\" + 1", "\"a1\""),
        ("1 + \"a\"", "\"1a\""),
        ("\"x\" + 1.5", "\"x1.5\""),
        ("\"v\" + true", "\"v1\""),
        ("\"n\" + 1 / 3", "\"n0.3333\""),
        ("\"\" + -0.00001", "\"0\""),
        ("[1, 2 + 3, \"a\"]", "[1, 5, \"a\"]"),
        ("(1, 2)", "[1, 2]"),
        ("\"\"\"two\nlines\"\"\"", "\"two\\nlines\""),
        ("pi", "3.1416"),
        ("w", "1920"),
        ("h", "1080"),
        ("fps", "25"),
        ("dur", "2.04"),
    ] {
        assert_eq!(eval(expr), want, "{expr}");
    }
}

#[test]
fn errors_of_values_have_places() {
    for (expr, want) in [
        ("1 / 0", "1:3: division by zero"),
        ("sqrt(-1)", "1:1: the result is not a finite number"),
        ("pow(10, 400)", "1:1: the result is not a finite number"),
        ("\"a\" - 1", "1:5: '-' cannot combine a text and a number"),
        (
            "1 < \"a\"",
            "1:3: '<' compares numbers, not a number and a text",
        ),
        (
            "true < false",
            "1:6: '<' compares numbers, not a boolean and a boolean",
        ),
        (
            "1 == \"1\"",
            "1:3: '==' compares values of one kind, not a number and a text",
        ),
        (
            "1 == true",
            "1:3: '==' compares values of one kind, not a number and a boolean",
        ),
        ("not 1", "1:1: not takes a boolean, got a number"),
        (
            "1 and true",
            "1:1: and needs a boolean (a comparison such as x > 0), got a number",
        ),
        (
            "if(1, 2, 3)",
            "1:4: if() needs a boolean (a comparison such as x > 0), got a number",
        ),
        (
            "[1] + \"a\"",
            "1:5: '+' cannot join a list to a text (join(list, sep) makes a text)",
        ),
        (
            "1 % 2",
            "1:3: '%' is not an operator: 10% is the number 0.1; for a remainder use mod(a, b)",
        ),
        (
            "1 < 2 < 3",
            "1:7: comparisons do not chain: write a < b and b < c",
        ),
        ("x", "1:1: unknown name 'x'"),
        ("fram", "1:1: unknown name 'fram' (did you mean 'frame'?)"),
        ("b", "1:1: unknown name 'b'"),
        (
            "sin",
            "1:1: unknown name 'sin' ('sin' is a function: call it as sin(...))",
        ),
        (
            "picture",
            "1:1: 'picture' is a layer, not a value: write it on a line of its own",
        ),
        (
            "sqrtt(1)",
            "1:1: unknown function 'sqrtt' (did you mean 'sqrt'?)",
        ),
        (
            "opacity(1)",
            "1:1: opacity(…) is an operation on a layer: picture | opacity(…)",
        ),
        (
            "draw(\"<svg/>\")",
            "1:1: draw(…) makes a layer: write it on a line of its own",
        ),
        (
            "1 | upper",
            "1:5: '|' gives operations to layers; a value cannot be piped",
        ),
        (
            "3x",
            "1:1: unknown unit 'x' (use s, ms, f (frames), min or %)",
        ),
        (
            "1.5f",
            "1:1: frame counts must be whole numbers, got '1.5f'",
        ),
        (
            "round(1, 2, 3)",
            "1:13: round() takes at most 2 arguments, got 3",
        ),
        (
            "clamp(1, low=0)",
            "1:10: clamp() has no argument 'low' (did you mean 'lo'?); it takes x, lo, hi",
        ),
        ("lerp(1, 2)", "1:1: lerp() needs the argument 'k'"),
        ("clamp(1, x=2)", "1:10: clamp(): 'x' is given twice"),
        (
            "ease(t, 1)",
            "1:1: ease() takes a progress x, or x, from and to",
        ),
        ("min(a=1)", "1:5: min() takes its values by position"),
        ("min()", "1:1: min() needs at least one value"),
        (
            "image(x)",
            "1:7: image() needs the file name as a literal text, e.g. \"name.ext\"",
        ),
        (
            "image(\"logo.png\")",
            "1:7: the image 'logo.png' is not loaded",
        ),
        (
            "font(\"x.ttf\", face=\"Bold\")",
            "1:6: the font 'x.ttf face=\"Bold\"' is not loaded",
        ),
        ("not", "1:1: expected a value, found the word 'not'"),
        ("1 and", "1:6: expected a value, found end of script"),
    ] {
        assert_eq!(eval_err(expr), want, "{expr}");
    }
}

#[test]
fn numbers() {
    for (expr, want) in [
        ("min(3, 1, 2)", "1"),
        ("max(3, 1, 2)", "3"),
        ("min([4, 5])", "4"),
        ("max([4, -5])", "4"),
        ("abs(-2.5)", "2.5"),
        ("sign(-3)", "-1"),
        ("sign(0)", "0"),
        ("sign(0.1)", "1"),
        ("floor(-1.5)", "-2"),
        ("ceil(1.2)", "2"),
        ("sqrt(16)", "4"),
        ("exp(0)", "1"),
        ("sin(0)", "0"),
        ("cos(0)", "1"),
        ("sin(pi / 2)", "1"),
        ("round(2.5)", "3"),
        ("round(-2.5)", "-3"),
        ("round(1.23456, 2)", "1.23"),
        ("round(1234, -2)", "1200"),
        ("round(1.005, digits=1)", "1"),
        ("pow(2, 10)", "1024"),
        ("pow(9, 0.5)", "3"),
        ("atan2(1, 1)", "0.7854"),
        ("mod(7, 3)", "1"),
        ("mod(-7, 3)", "2"),
        ("mod(7, -3)", "-2"),
        ("mod(7.5, 2)", "1.5"),
        ("clamp(1.5)", "1"),
        ("clamp(-1)", "0"),
        ("clamp(5, 2, 4)", "4"),
        ("clamp(5, hi=10)", "5"),
        ("lerp(10, 20, 0.25)", "12.5"),
        ("lerp(10, 20, 2)", "30"),
        ("ramp(5, 0, 10)", "0.5"),
        ("ramp(-5, 0, 10)", "0"),
        ("ramp(15, 0, 10)", "1"),
        ("ramp(1, 1, 1)", "1"),
        ("ramp(0.5, 1, 1)", "0"),
        ("ramp(5, 10, 0)", "0.5"),
    ] {
        assert_eq!(eval(expr), want, "{expr}");
    }
    for (expr, want) in [
        ("mod(1, 0)", "1:1: mod by zero"),
        ("clamp(1, 2, 1)", "1:1: lo (2) is above hi (1)"),
        ("round(1, 11)", "1:1: digits must be -10..10, got 11"),
        (
            "round(1, 0.5)",
            "1:1: digits must be a whole number, got 0.5",
        ),
        (
            "min(1)",
            "1:1: min() takes two or more numbers, or one list",
        ),
        ("min([])", "1:1: the list is empty"),
        (
            "max(1, \"a\")",
            "1:1: each value must be a number, got a text",
        ),
        ("abs(\"a\")", "1:1: x must be a number, got a text"),
    ] {
        assert_eq!(eval_err(expr), want, "{expr}");
    }
}

#[test]
fn eases_follow_the_curves_of_keyframes() {
    for (name, e) in [
        ("ease", Ease::Ease),
        ("ease_in", Ease::EaseIn),
        ("ease_out", Ease::EaseOut),
    ] {
        for k in -2..=22 {
            let x = k as f64 / 20.0;
            let ast = format!("{name}({x})");
            let want = e.f(x.clamp(0.0, 1.0));
            assert_eq!(eval(&ast), value::num_text(want), "{ast}");
            // Bit for bit, not only as text.
            let src =
                format!("effect e() {{\n  v = {name}({x})\n  fill(\"black\") | opacity(v)\n}}");
            let layers = bind(&compile(&src)).frame(Time::ZERO, &Mono).unwrap();
            assert_eq!(layers[0].ops, vec![LayerOp::Opacity(want)], "{ast}");
            // With from and to: progress of t between them.
            let at = 1.0 + x * 2.0;
            let ast = format!("{name}(t, 1s, 3s)");
            assert_eq!(
                eval_at(&ast, at).unwrap(),
                value::num_text(e.f(((at - 1.0) / 2.0).clamp(0.0, 1.0))),
                "{ast} at {at}"
            );
        }
    }
}

#[test]
fn keys_mean_what_keyframes_mean() {
    let keys = "[(0s, 0), (1s, 10, \"ease_out\"), (2s, 20, \"hold\"), (3s, 30)]";
    let core = [
        Key::new(Time::ZERO, 0.0),
        Key {
            at: Time::from_secs(1),
            v: 10.0,
            curve: Curve::of(Ease::EaseOut),
        },
        Key {
            at: Time::from_secs(2),
            v: 20.0,
            curve: Curve::of(Ease::Hold),
        },
        Key::new(Time::from_secs(3), 30.0),
    ];
    for k in -4..=16 {
        let t = k as f64 / 4.0;
        let got = eval_at(&format!("keys({keys})"), t).unwrap();
        let want = key_value(&core, secs(t)).unwrap();
        assert_eq!(got, value::num_text(want), "at {t}");
        let got = eval(&format!("keys({keys}, x={t})"));
        assert_eq!(got, value::num_text(want), "x={t}");
    }
    assert_eq!(
        eval_at("keys([(0, (0, 100)), (2, (10, 0))])", 0.5).unwrap(),
        "[2.5, 75]"
    );
    assert_eq!(eval("keys([(1, 5)])"), "5");
    for (expr, want) in [
        (
            "keys([])",
            "1:1: keys must be a list of (time, value) pairs, e.g. [(0s, 0), (1s, 1, \"ease_out\")]",
        ),
        (
            "keys([1, 2])",
            "1:1: keys must be a list of (time, value) pairs, e.g. [(0s, 0), (1s, 1, \"ease_out\")]",
        ),
        (
            "keys([(1, 0), (0, 1)])",
            "1:1: key times must not go back: 0 after 1",
        ),
        (
            "keys([(0, 0, \"bounce\")])",
            "1:1: unknown ease 'bounce': linear, ease, ease_in, ease_out or hold",
        ),
        (
            "keys([(0, 0), (1, (1, 2))])",
            "1:1: key values must all be numbers, or all lists of the same length",
        ),
        (
            "keys([(0, \"a\"), (1, \"b\")], 0.5)",
            "1:1: a key value must be a number, got a text",
        ),
        ("keys(3)", "1:1: keys must be a list, got a number"),
    ] {
        assert_eq!(eval_err(expr), want, "{expr}");
    }
}

#[test]
fn time_names_and_chance() {
    // 25 fps, 51 frames: the last frame is at 2 s.
    assert_eq!(eval_at("t", 0.4).unwrap(), "0.4");
    assert_eq!(eval_at("frame", 0.4).unwrap(), "10");
    assert_eq!(eval_at("frame", 0.39).unwrap(), "9");
    assert_eq!(eval_at("p", 0.0).unwrap(), "0");
    assert_eq!(eval_at("p", 1.0).unwrap(), "0.5");
    assert_eq!(eval_at("p == 1", 2.0).unwrap(), "true");
    let fx = compile("effect e() {\n  fill(\"black\") | opacity(p)\n}");
    let one = fx
        .bind(
            &BTreeMap::new(),
            Stage {
                frames: 1,
                ..stage()
            },
        )
        .unwrap();
    assert_eq!(
        one.frame(Time::ZERO, &Mono).unwrap()[0].ops,
        vec![LayerOp::Opacity(0.0)]
    );
    // At 30000/1001 frame times are not whole flicks.
    let ntsc = Stage {
        fps: Rate::new(30000, 1001).unwrap(),
        frames: 100,
        ..stage()
    };
    let fx = compile("effect e() {\n  draw(\"\"\"<t>{frame} {timecode(t)} {p}</t>\"\"\")\n}");
    let b = fx.bind(&BTreeMap::new(), ntsc).unwrap();
    for n in [0, 1, 29, 30, 99] {
        let layers = b.frame(ntsc.fps.frames_to_time(n), &Mono).unwrap();
        let LayerKind::Drawing(d) = &layers[0].kind else {
            panic!()
        };
        let tc = format!("00:00:{:02}:{:02}", n / 30, n % 30);
        let p = if n == 99 {
            "1".to_string()
        } else {
            value::num_text(n as f64 / 99.0)
        };
        assert_eq!(d.svg, format!("<t>{n} {tc} {p}</t>"));
    }

    assert_eq!(eval("random(1)"), eval("random(1)"));
    assert_eq!(eval("random(0)"), eval("random(-0)"));
    assert_ne!(eval("random(1)"), eval("random(2)"));
    assert_ne!(eval("random(1, 2)"), eval("random(2, 1)"));
    assert_ne!(eval("random(\"a\")"), eval("random(\"b\")"));
    assert_eq!(eval("random(\"seed\", 3)"), "0.2885");
    let mut sum = 0.0;
    for i in 0..400 {
        let r: f64 = eval(&format!("random({i})")).parse().unwrap();
        assert!((0.0..1.0).contains(&r));
        sum += r;
    }
    assert!((sum / 400.0 - 0.5).abs() < 0.05, "mean {}", sum / 400.0);
    assert_eq!(eval("noise(3)"), "0");
    let mut prev: Option<f64> = None;
    for i in 0..500 {
        let x = i as f64 * 0.01;
        let n: f64 = eval(&format!("noise({x}, seed=7)")).parse().unwrap();
        assert!((-1.0..=1.0).contains(&n));
        if let Some(p) = prev {
            assert!((n - p).abs() < 0.05, "jump at {x}");
        }
        prev = Some(n);
    }
    assert_ne!(eval("noise(0.5)"), eval("noise(0.5, 1)"));
    assert_eq!(
        eval_err("random([1])"),
        "1:1: random() takes numbers and texts, got a list"
    );
    assert_eq!(eval_err("blink(t, 0)"), "1:1: period must be above 0");
    for (t, want) in [
        (0.0, "true"),
        (0.24, "true"),
        (0.25, "false"),
        (0.5, "true"),
        (0.9, "false"),
    ] {
        assert_eq!(eval_at("blink(t, 0.5)", t).unwrap(), want, "{t}");
    }
    assert_eq!(eval_at("blink(t, 1, on=0.1)", 0.15).unwrap(), "false");
}

#[test]
fn texts_and_lists() {
    for (expr, want) in [
        ("timecode(0)", "\"00:00:00:00\""),
        ("timecode(61.4)", "\"00:01:01:10\""),
        ("timecode(3600)", "\"01:00:00:00\""),
        ("timecode(-1)", "\"-00:00:01:00\""),
        ("fixed(1.5, 2)", "\"1.50\""),
        ("fixed(2.345, 0)", "\"2\""),
        ("fixed(-0.001, 2)", "\"0.00\""),
        ("pad(7, 3)", "\"007\""),
        ("pad(-7, 3)", "\"-07\""),
        ("pad(1234, 2)", "\"1234\""),
        ("upper(\"straße\")", "\"STRASSE\""),
        ("lower(\"ДЕНЬ\")", "\"день\""),
        ("len(\"день\")", "4"),
        ("len([1, 2, 3])", "3"),
        ("words(\" a  b\\nc \")", "[\"a\", \"b\", \"c\"]"),
        ("chars(\"дa\")", "[\"д\", \"a\"]"),
        ("lines(\"a\\n\\nb\")", "[\"a\", \"\", \"b\"]"),
        ("slice(\"hello\", 1, 3)", "\"el\""),
        ("slice(\"hello\", -3)", "\"llo\""),
        ("slice(\"hello\", 3, 1)", "\"\""),
        ("slice(\"hello\", 0, 99)", "\"hello\""),
        ("slice([1, 2, 3], 1)", "[2, 3]"),
        ("join([1, \"a\", true], \"-\")", "\"1-a-1\""),
        ("join(words(\"a b\"))", "\"ab\""),
        ("item([\"a\", \"b\"], 1)", "\"b\""),
        ("item([\"a\", \"b\"], -1)", "\"b\""),
        ("range(3)", "[0, 1, 2]"),
        ("range(2, 5)", "[2, 3, 4]"),
        ("range(5, 2)", "[]"),
        ("text_width(\"abcd\", 10)", "20"),
        ("text_width(\"ab\", 10, weight=700)", "12"),
        ("text_width(\"ab\\ncdef\\nx\", 10)", "20"),
        ("text_width(\"abc\\n\", 10)", "15"),
        ("text_width(\"\", 10)", "0"),
        (
            "text_width(join(wrap(\"one two three four\", 40, 10), \"\\n\"), 10)",
            "35",
        ),
        (
            "wrap(\"one two three four\", 40, 10)",
            "[\"one two\", \"three\", \"four\"]",
        ),
        ("wrap(\"a\\n\\nbb\", 100, 10)", "[\"a\", \"\", \"bb\"]"),
        (
            "wrap(\"extraordinary a\", 20, 10)",
            "[\"extraordinary\", \"a\"]",
        ),
        ("mix(\"#000000\", \"#ffffff\", 0.5)", "\"#808080\""),
        ("mix(\"black\", \"#ff000000\", 0.25)", "\"#400000bf\""),
        ("mix(\"white\", \"red\", 2)", "\"#e62828\""),
    ] {
        assert_eq!(eval(expr), want, "{expr}");
    }
    for (expr, want) in [
        ("upper(1)", "1:1: text must be a text, got a number"),
        ("item([1], 1)", "1:1: item 1 is outside a list of 1 items"),
        ("pad(1, 65)", "1:1: width must be 0..64, got 65"),
        ("range(2001)", "1:1: list longer than 2000 items"),
        ("[1] + 1", "1:5: '+' cannot combine a list and a number"),
        ("len(1)", "1:1: len() takes a text or a list, got a number"),
        ("text_width(\"a\", 0)", "1:1: size must be above 0, got 0"),
        (
            "text_width(\"a\", 10, weight=450)",
            "1:1: weight must be 400, 500, 600 or 700 (the bundled Inter), got 450",
        ),
        (
            "mix(\"#12\", \"white\", 0)",
            "1:1: invalid color '#12' (use \"#rrggbb\", \"#rrggbbaa\" or white/black/yellow/red/green/blue/gray)",
        ),
    ] {
        assert_eq!(eval_err(expr), want, "{expr}");
    }
}

#[test]
fn templates() {
    for (tpl, want) in [
        ("<t>{1 + 1}</t>", "<t>2</t>"),
        ("{\"<&>\\\"'\"}", "&lt;&amp;&gt;&quot;&apos;"),
        (
            "<style>.a {{ fill: red }}</style>",
            "<style>.a { fill: red }</style>",
        ),
        (
            "<g>{for i, x in [\"a\", \"b\"]}<t i=\"{i}\">{x}</t>{end}</g>",
            "<g><t i=\"0\">a</t><t i=\"1\">b</t></g>",
        ),
        ("{for x in range(3)}.{end}", "..."),
        ("{if 1 > 0}yes{else}no{end}", "yes"),
        ("{if 1 < 0}yes{else}no{end}", "no"),
        ("{if 1 < 0}yes{end}", ""),
        ("{if(t > 1, \"late\", \"early\")}", "early"),
        ("{if (1 > 0)}a{end}", "a"),
        (
            "{for r in range(2)}{for c in range(2)}{if r == c}x{else}.{end}{end};{end}",
            "x.;.x;",
        ),
        ("{ for  i , x in words(\"a b\") }{i}{x}{ end }", "0a1b"),
        ("{true}{false}", "10"),
        ("{\n  1 +\n  2\n}", "3"),
        ("{join(chars(\"ab\"), \"}\")}", "a}b"),
        ("{len(\"a\\\"b\")}", "3"),
    ] {
        assert_eq!(render(tpl, 0.0).unwrap(), want, "{tpl}");
    }
    // Places are places in the definition: the template starts at 2:14.
    for (tpl, want) in [
        ("<t>{x}</t>", "line 2:18: unknown name 'x'"),
        (
            "<t>{for x in 3}{end}</t>",
            "line 2:27: {for} needs a list, got a number (words(s), chars(s), lines(s) and range(n) make lists)",
        ),
        (
            "<t>{[1, 2]}</t>",
            "line 2:18: a list cannot be put into a drawing: join(list, sep) makes a text, {for x in list}…{end} repeats a part",
        ),
        (
            "{if 1}a{end}",
            "line 2:18: {if} needs a boolean (a comparison such as x > 0), got a number",
        ),
        ("<t>{for x in range(2)}", "line 2:17: {for} without {end}"),
        (
            "{if true}{else}{else}{end}",
            "line 2:29: a second {else} in one {if}",
        ),
        ("a{end}", "line 2:15: {end} without {for} or {if}"),
        ("{else}", "line 2:14: {else} without {if}"),
        (
            "{if true}a{else if false}b{end}",
            "line 2:25: there is no {else if}: write {else}{if c}…{end}{end}",
        ),
        (
            "{if}",
            "line 2:15: {if} needs a condition: {if x > 0}…{end}",
        ),
        (
            "{for x range(3)}{end}",
            "line 2:21: a loop is written {for x in list} or {for i, x in list}",
        ),
        (
            "{ }",
            "line 2:15: nothing between the braces (literal braces are written {{ and }})",
        ),
        ("<a {b}", "line 2:18: unknown name 'b'"),
        (
            "<a {",
            "line 2:17: '{' without '}' (a literal brace is written {{)",
        ),
        (
            "<image href=\"{image(\\\"a.png\\\")}\"/>",
            "line 2:34: a backslash before a quote in {…}: write a plain quote, {image(\"logo.png\")}; nothing is escaped in a \"\"\"…\"\"\" text or a drawing file",
        ),
        (
            "a}",
            "line 2:15: '}' without '{' (a literal brace is written }})",
        ),
        (
            "<style>.a { fill: red }</style>",
            "line 2:30: unexpected ':' after the value (a literal brace, as in CSS, is written {{ and }})",
        ),
        (
            "{for t in range(2)}{end}",
            "line 2:19: 't' is a name every effect has; choose another loop name",
        ),
        (
            "{for i, i in range(2)}{end}",
            "line 2:22: 'i' is already a name here; give the loop variable another name",
        ),
    ] {
        assert_eq!(render(tpl, 0.0).unwrap_err(), want, "{tpl}");
    }
}

const VIEWFINDER: &str = r#"effect viewfinder(label="REC", color="white") {
  k = ease_out(t, 0s, 0.35s)                 # a local value
  picture | grade(saturation=0)              # a layer
  draw("""<svg viewBox="0 0 {w} {h}"><text fill="{color}">{label} {timecode(t)}</text>{if blink(t, 1)}<circle r="8"/>{end}</svg>""") | opacity(k)
}"#;

#[test]
fn the_viewfinder() {
    let fx = compile(VIEWFINDER);
    assert_eq!(fx.name(), "viewfinder");
    assert!(fx.uses_picture());
    assert_eq!(
        fx.params(),
        &[
            Param {
                name: "label".into(),
                default: Some("\"REC\"".into()),
                kind: Some(Kind::Text),
            },
            Param {
                name: "color".into(),
                default: Some("\"white\"".into()),
                kind: Some(Kind::Text),
            },
        ]
    );
    let b = fx
        .bind(
            &BTreeMap::from([("label".to_string(), FxValue::Text("CAM <2>".into()))]),
            stage(),
        )
        .unwrap();
    let layers = b.frame(secs(0.6), &Mono).unwrap();
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].kind, LayerKind::Picture(0));
    assert_eq!(
        layers[0].ops,
        vec![LayerOp::Grade(Grade {
            saturation: 0.0,
            ..Grade::default()
        })]
    );
    assert_eq!(
        layers[0].place,
        Place {
            file: None,
            span: Span::new(3, 3)
        }
    );
    let LayerKind::Drawing(d) = &layers[1].kind else {
        panic!("{:?}", layers[1]);
    };
    assert_eq!(
        d.svg,
        r#"<svg viewBox="0 0 1920 1080"><text fill="white">CAM &lt;2&gt; 00:00:00:15</text></svg>"#
    );
    assert_eq!(layers[1].ops, vec![LayerOp::Opacity(1.0)]);
    // Fading in at the start, the circle blinks.
    let first = b.frame(Time::ZERO, &Mono).unwrap();
    assert_eq!(first[1].ops, vec![LayerOp::Opacity(0.0)]);
    let LayerKind::Drawing(d) = &first[1].kind else {
        panic!()
    };
    assert!(d.svg.ends_with("<circle r=\"8\"/></svg>"), "{}", d.svg);
}

#[test]
fn definitions_are_checked_with_places() {
    for (src, want) in [
        (
            "effect e(label=\"REC\") {\n  draw(\"\"\"<t>{lable}</t>\"\"\")\n}",
            "line 2:15: unknown name 'lable' (did you mean 'label'?)",
        ),
        (
            "effect e() { fill(colr) }",
            "line 1:19: unknown name 'colr'",
        ),
        (
            "effect e(a=t) { fill(\"white\") | opacity(a) }",
            "line 1:12: the default of 'a' cannot use 't': defaults are computed once, before the first frame",
        ),
        (
            "effect e(a=k) {\n  k = 1\n  fill(\"white\") | opacity(a * k)\n}",
            "line 1:12: the default of 'a' cannot use the local 'k'",
        ),
        (
            "effect e(a=b, b=1) { fill(\"white\") | opacity(a * b) }",
            "line 1:12: unknown name 'b'",
        ),
        (
            "effect e(a=text_width(\"x\", 10)) { fill(\"white\") | opacity(a) }",
            "line 1:12: a default cannot measure text with text_width(): defaults are computed without fonts",
        ),
        (
            "effect e(color) { fill(\"white\") }",
            "line 1:10: parameter 'color' is not used",
        ),
        (
            "effect e() {\n  k = 1\n  picture\n}",
            "line 2:3: 'k' is set but not used",
        ),
        (
            "effect e(t) { picture }",
            "line 1:10: 't' is a name every effect has; choose another parameter name",
        ),
        (
            "effect e(not) { picture }",
            "line 1:10: 'not' is a word of the language; choose another parameter name",
        ),
        (
            "effect e { picture }",
            "line 1:10: expected '(' after effect e, found '{'; the form is effect name(a, b=1) { picture | opacity(b) }",
        ),
        (
            "effect e(a, a) { picture }",
            "line 1:13: parameter 'a' is given twice",
        ),
        (
            "effect e(a=1) {\n  a = 2\n  picture | opacity(a)\n}",
            "line 2:3: 'a' is already a parameter",
        ),
        (
            "effect e() {\n  k = 1\n  k = 2\n  picture | opacity(k)\n}",
            "line 3:3: 'k' is already set (line 2:3); a name is set once",
        ),
        (
            "effect e() {\n  picture | opacity(k)\n  k = 1\n}",
            "line 2:21: 'k' is used before it is set (line 3:3)",
        ),
        (
            "effect e() {\n  k = k + 1\n  picture\n}",
            "line 2:7: 'k' is used before it is set (line 2:3)",
        ),
        (
            "effect e() {\n  bg = fill(\"black\")\n}",
            "line 2:3: a layer cannot be given a name: write picture, draw(…) or fill(…) on a line of its own",
        ),
        (
            "effect e() {\n  1 + 2\n}",
            "line 2:3: this line is not a layer: a line in an effect is picture, draw(…) or fill(…), each with | operations, or name = value",
        ),
        (
            "effect e() {\n  picture | blur(3)\n}",
            "line 2:13: unknown operation 'blur' on a layer; layers take opacity, grade, lut",
        ),
        (
            "effect e() {\n  picture | opacty(1)\n}",
            "line 2:13: unknown operation 'opacty' on a layer (did you mean 'opacity'?); layers take opacity, grade, lut",
        ),
        (
            "effect e() {\n  picture | grade(saturaton=0)\n}",
            "line 2:19: grade() has no argument 'saturaton' (did you mean 'saturation'?); it takes exposure, contrast, saturation, temp, tint",
        ),
        (
            "effect e() {\n  k = 1\n}",
            "line 1:8: effect e has no layer: add a line with picture, draw(…) or fill(…)",
        ),
        (
            "effect e() {}",
            "line 1:8: effect e has no layer: add a line with picture, draw(…) or fill(…)",
        ),
        (
            "effect e() { picture(0) }",
            "line 1:14: picture takes no arguments",
        ),
        (
            "effect e() { fill() }",
            "line 1:14: fill() needs the argument 'color'",
        ),
        (
            "effect e() { picture | lut(name) }",
            "line 1:28: lut() needs the .cube file as a literal text, e.g. \"name.ext\"",
        ),
        (
            "effect e() { picture | lut(\"a.cube\") }",
            "line 1:28: the LUT file 'a.cube' is not loaded",
        ),
        (
            "effect e() { draw(svg) }",
            "line 1:19: draw() takes the drawing (inline SVG that starts with '<', or the path of an SVG file) and then named values: draw(\"card.svg\", title=label)",
        ),
        (
            "effect e() { draw(\"<svg/>\", 1) }",
            "line 1:29: draw() takes the drawing (inline SVG that starts with '<', or the path of an SVG file) and then named values: draw(\"card.svg\", title=label)",
        ),
        (
            "effect e() { draw(\"card.svg\") }",
            "line 1:19: the drawing file 'card.svg' is not loaded",
        ),
        (
            "effect e() { draw(\"<svg/>\", x=1) }",
            "line 1:29: the drawing does not use 'x'",
        ),
        (
            "effect e(x=1) { draw(\"<svg>{x}</svg>\", x=1) }",
            "line 1:10: parameter 'x' is not used",
        ),
        (
            "effect e() { draw(\"<svg>{x}</svg>\", x=1, x=2) }",
            "line 1:42: draw(): 'x' is given twice",
        ),
        (
            "effect e() { draw(\"<svg>\") | opacity(\"a\") }",
            "line 1:38: opacity must be a number, got a text",
        ),
        (
            "effect e() {\n  effect f() { picture }\n  picture\n}",
            "line 2:3: an effect cannot be defined inside another effect",
        ),
        (
            "effect e():\n  picture\n",
            "line 1:11: expected '{' to start the body of effect e, found ':'; the form is effect name(a, b=1) { picture | opacity(b) }",
        ),
        (
            "effect e()\n  picture\n",
            "line 1:11: expected '{' to start the body of effect e, found end of line; the form is effect name(a, b=1) { picture | opacity(b) }",
        ),
        (
            "effect e() {\n  picture\n",
            "line 1:12: the '{' of effect e is never closed with '}'",
        ),
        (
            "effect e() { picture picture }",
            "line 1:22: unexpected name 'picture' after statement (statements are one per line; did you forget a ',' or '|'?)",
        ),
        (
            "effect e() { picture }\neffect f() { picture }",
            "line 2:1: unexpected name 'effect' after the definition: one effect per text",
        ),
        (
            "x = 1",
            "line 1:1: expected an effect definition, found name 'x'; the form is effect name(a, b=1) { picture | opacity(b) }",
        ),
        (
            "effect e() { picture | opacity(1 < 2 < 3) }",
            "line 1:38: comparisons do not chain: write a < b and b < c",
        ),
    ] {
        assert_eq!(compile_err(src), want, "{src}");
    }
    // The second line of a definition, rendered with its caret.
    let src = "effect e() {\n  fill(colr)\n}";
    let e = Effect::compile(src, &Files::default()).unwrap_err();
    assert_eq!(
        e.render(src, &Files::default()),
        "line 2:8: unknown name 'colr'\n    fill(colr)\n         ^"
    );
}

#[test]
fn drawing_files_name_their_places() {
    let drawings = BTreeMap::from([(
        "cards/title.svg".to_string(),
        "<svg>\n  <text>{titl}</text>\n</svg>".to_string(),
    )]);
    let (images, fonts, luts) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let files = files_with(&drawings, &images, &fonts, &luts);
    let src = "effect card(label=\"Day two\") {\n  draw(\"cards/title.svg\", title=label)\n}";
    let e = Effect::compile(src, &files).unwrap_err();
    assert_eq!(
        e.to_string(),
        "cards/title.svg line 2:10: unknown name 'titl' (did you mean 'title'?)"
    );
    assert_eq!(
        e.render(src, &files),
        "cards/title.svg line 2:10: unknown name 'titl' (did you mean 'title'?)\n    <text>{titl}</text>\n           ^"
    );
    // The same text as a drawing of its own: places in the file, arguments named.
    let svg = &drawings["cards/title.svg"];
    let e = Effect::drawing(svg, Some("cards/title.svg"), &["title"], &files).unwrap_err();
    assert_eq!(
        e.to_string(),
        "cards/title.svg line 2:10: unknown name 'titl' (did you mean 'title'?)"
    );
    let e = Effect::drawing("<svg/>", None, &["title"], &files).unwrap_err();
    assert_eq!(e.to_string(), "line 1:1: the drawing does not use 'title'");
    assert_eq!(e.arg.as_deref(), Some("title"));
    let e = Effect::drawing("<svg>{w}</svg>", None, &["w"], &files).unwrap_err();
    assert_eq!(
        e.to_string(),
        "line 1:1: 'w' is a name every effect has; choose another argument name"
    );
    assert_eq!(e.arg.as_deref(), Some("w"));

    let ok = Effect::drawing(
        "<svg>\n<text>{upper(title)} {fixed(t, 1)}</text></svg>",
        Some("t.svg"),
        &["title"],
        &files,
    )
    .unwrap();
    assert_eq!(ok.name(), "t.svg");
    assert!(!ok.uses_picture());
    let b = ok
        .bind(
            &BTreeMap::from([("title".to_string(), FxValue::Text("day".into()))]),
            stage(),
        )
        .unwrap();
    let layers = b.frame(secs(1.0), &Mono).unwrap();
    let LayerKind::Drawing(d) = &layers[0].kind else {
        panic!()
    };
    assert_eq!(d.svg, "<svg>\n<text>DAY 1.0</text></svg>");
    // Bytes of the template text and of inserted values, back to the file.
    let at = |s: &str| d.svg.find(s).unwrap();
    assert_eq!(
        d.locate(0),
        Place {
            file: Some("t.svg".into()),
            span: Span::new(1, 1)
        }
    );
    assert_eq!(
        d.locate(at("<text>") + 1),
        Place {
            file: Some("t.svg".into()),
            span: Span::new(2, 2)
        }
    );
    assert_eq!(
        d.locate(at("DAY") + 2),
        Place {
            file: Some("t.svg".into()),
            span: Span::new(2, 7)
        }
    );
    assert_eq!(
        d.locate(at("1.0")),
        Place {
            file: Some("t.svg".into()),
            span: Span::new(2, 22)
        }
    );
    assert_eq!(
        d.locate(at("</text>")),
        Place {
            file: Some("t.svg".into()),
            span: Span::new(2, 35)
        }
    );

    // An inline drawing: places in the definition, also after escapes in a quoted string.
    let src = "effect e() {\n  draw(\"<a b=\\\"c\\\">{1 / 0}</a>\")\n}";
    assert_eq!(
        compile_err_files(src, &files),
        "line 2:23: division by zero"
    );
    let src = "effect e() {\n  draw(\"<a b=\\\"c\\\">{t}</a>\")\n}";
    let fx = Effect::compile(src, &files).unwrap();
    let layers = bind(&fx).frame(secs(0.5), &Mono).unwrap();
    let LayerKind::Drawing(d) = &layers[0].kind else {
        panic!()
    };
    assert_eq!(d.svg, "<a b=\"c\">0.5</a>");
    assert_eq!(d.locate(d.svg.find("0.5").unwrap()).span, Span::new(2, 20));
    assert_eq!(d.locate(d.svg.find("</a>").unwrap()).span, Span::new(2, 23));
    assert_eq!(
        Drawn::new("<a>\n<b/>".into()).locate(5).span,
        Span::new(2, 2)
    );
}

/// The error of the first frame of `src`.
fn compile_err_files(src: &str, files: &Files) -> String {
    let fx = Effect::compile(src, files).unwrap_or_else(|e| panic!("{e}"));
    match bind(&fx).frame(Time::ZERO, &Mono) {
        Ok(l) => panic!("{l:?}"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn files_of_a_definition() {
    let src = r#"effect card(logo=image("a/logo.png"), f=font("x.ttc", face="Medium")) {
  draw("cards/c.svg", logo=logo, f=f)
  draw("""<svg>{image("b.png")} {font("y.ttf")} {font("y.ttf", face=2)}</svg>""")
  picture | lut("looks/film.cube", mix=0.5)
}"#;
    let refs = files_of(src).unwrap();
    assert_eq!(refs.drawings, BTreeSet::from(["cards/c.svg".to_string()]));
    assert_eq!(
        refs.images,
        BTreeSet::from(["a/logo.png".to_string(), "b.png".to_string()])
    );
    assert_eq!(
        refs.fonts.keys().cloned().collect::<Vec<_>>(),
        vec!["x.ttc face=\"Medium\"", "y.ttf", "y.ttf face=2"]
    );
    assert_eq!(
        refs.fonts["y.ttf face=2"],
        FontRef {
            path: "y.ttf".into(),
            face: Some(FaceChoice::Index(2))
        }
    );
    assert_eq!(refs.luts, BTreeSet::from(["looks/film.cube".to_string()]));
    let inside = files_of_drawing("<svg>\n{image(\"c.jpg\")}</svg>", Some("cards/c.svg")).unwrap();
    assert_eq!(inside.images, BTreeSet::from(["c.jpg".to_string()]));
    assert_eq!(
        files_of_drawing("<svg>\n{image(x)}</svg>", Some("cards/c.svg"))
            .unwrap_err()
            .to_string(),
        "cards/c.svg line 2:8: image() needs the file name as a literal text, e.g. \"name.ext\""
    );
    assert_eq!(
        files_of("effect e() { picture").unwrap_err().to_string(),
        "line 1:12: the '{' of effect e is never closed with '}'"
    );

    // Compiled against the files: references in the drawing, files listed with it.
    let logo = ImageFile {
        path: "/p/a/logo.png".into(),
        fingerprint: "f1".into(),
        width: 10,
        height: 5,
    };
    let b_png = ImageFile {
        path: "/p/b.png".into(),
        fingerprint: "f2".into(),
        width: 1,
        height: 1,
    };
    let font = |face: u32| FontFile {
        path: "/p/y.ttf".into(),
        fingerprint: "f3".into(),
        face,
        name: "Y".into(),
    };
    let drawings = BTreeMap::from([(
        "cards/c.svg".to_string(),
        "<svg><image href=\"{logo}\"/><text font-family=\"{f}\">x</text></svg>".to_string(),
    )]);
    let images = BTreeMap::from([
        ("a/logo.png".to_string(), logo.clone()),
        ("b.png".to_string(), b_png.clone()),
    ]);
    let fonts = BTreeMap::from([
        ("x.ttc face=\"Medium\"".to_string(), font(1)),
        ("y.ttf".to_string(), font(0)),
        ("y.ttf face=2".to_string(), font(2)),
    ]);
    let luts = BTreeMap::from([(
        "looks/film.cube".to_string(),
        LutFile {
            path: "/p/looks/film.cube".into(),
            fingerprint: "f4".into(),
        },
    )]);
    let files = files_with(&drawings, &images, &fonts, &luts);
    let fx = Effect::compile(src, &files).unwrap();
    assert_eq!(fx.params()[0].kind, Some(Kind::Image));
    assert_eq!(fx.params()[1].kind, Some(Kind::Font));
    let layers = bind(&fx).frame(Time::ZERO, &Mono).unwrap();
    let LayerKind::Drawing(d) = &layers[0].kind else {
        panic!()
    };
    assert_eq!(
        d.svg,
        "<svg><image href=\"image:f1\"/><text font-family=\"font-f3-1\">x</text></svg>"
    );
    assert_eq!(d.images, vec![logo]);
    assert_eq!(d.fonts, vec![font(1)]);
    assert_eq!(d.locate(15).file.as_deref(), Some("cards/c.svg"));
    let LayerKind::Drawing(d) = &layers[1].kind else {
        panic!()
    };
    assert_eq!(d.svg, "<svg>image:f2 font-f3-0 font-f3-2</svg>");
    assert_eq!(d.images, vec![b_png]);
    assert_eq!(d.fonts, vec![font(0), font(2)]);
    assert_eq!(
        layers[2].ops,
        vec![LayerOp::Lut(Lut {
            path: "/p/looks/film.cube".into(),
            fingerprint: "f4".into(),
            mix: 0.5
        })]
    );
}

#[test]
fn binding_checks_arguments_and_computes_defaults() {
    let fx = compile(
        "effect e(size, half=w / 2, label=\"x\", on=true, at=0.5s) {\n  draw(\"\"\"<t>{size} {half} {label} {on} {at}</t>\"\"\")\n}",
    );
    assert_eq!(
        fx.params().iter().map(|p| p.kind).collect::<Vec<_>>(),
        vec![
            None,
            Some(Kind::Number),
            Some(Kind::Text),
            Some(Kind::Bool),
            Some(Kind::Number)
        ]
    );
    assert_eq!(fx.params()[1].default.as_deref(), Some("w / 2"));
    let ok = svg_at(
        &fx,
        &[
            ("size", FxValue::Time(Time::from_millis(250))),
            ("at", FxValue::Time(Time::from_secs(2))),
        ],
        0.0,
    );
    assert_eq!(ok.unwrap(), "<t>0.25 960 x 1 2</t>");
    let err = |args: &[(&str, FxValue)]| {
        let args: BTreeMap<String, FxValue> = args
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        let e = fx.bind(&args, stage()).unwrap_err();
        (e.to_string(), e.arg)
    };
    assert_eq!(
        err(&[]),
        ("line 0:0: e needs the argument size".to_string(), None)
    );
    assert_eq!(
        err(&[("size", FxValue::Number(1.0)), ("lable", FxValue::Text("y".into()))]),
        (
            "line 0:0: e has no parameter 'lable' (did you mean 'label'?); it takes size, half, label, on, at"
                .to_string(),
            Some("lable".to_string())
        )
    );
    assert_eq!(
        err(&[
            ("size", FxValue::Number(1.0)),
            ("label", FxValue::Number(2.0))
        ]),
        (
            "line 0:0: label takes a text, got a number".to_string(),
            Some("label".to_string())
        )
    );
    assert_eq!(
        err(&[("size", FxValue::Number(f64::NAN))]),
        (
            "line 0:0: size: NaN is not a finite number".to_string(),
            Some("size".to_string())
        )
    );
    // A default that fails at bind time names its place.
    let fx = compile("effect e(a=1 / 0) { fill(\"white\") | opacity(a) }");
    assert_eq!(
        fx.bind(&BTreeMap::new(), stage()).unwrap_err().to_string(),
        "line 1:14: division by zero"
    );
}

#[test]
fn layers_and_operations() {
    let fx = compile(
        "effect e(c=\"#ff000080\") {\n  fill(c)\n  picture | grade(exposure=1, tint=-0.5) | opacity(0.5)\n  picture | grade(saturation=p * 8)\n}",
    );
    let b = bind(&fx);
    let l = b.frame(Time::ZERO, &Mono).unwrap();
    assert_eq!(l[0].kind, LayerKind::Fill([255, 0, 0, 128]));
    assert_eq!(l[0].place.span, Span::new(2, 3));
    assert_eq!(
        l[1].ops,
        vec![
            LayerOp::Grade(Grade {
                exposure: 1.0,
                tint: -0.5,
                ..Grade::default()
            }),
            LayerOp::Opacity(0.5)
        ]
    );
    assert_eq!(
        b.frame(secs(2.0), &Mono).unwrap_err().to_string(),
        "line 4:19: grade: saturation 8 is outside 0..4"
    );
    let fx = compile("effect e() { fill(\"pink\") }");
    assert_eq!(
        bind(&fx).frame(Time::ZERO, &Mono).unwrap_err().to_string(),
        "line 1:19: invalid color 'pink' (use \"#rrggbb\", \"#rrggbbaa\" or white/black/yellow/red/green/blue/gray)"
    );
    let fx = compile("effect e() { picture | opacity(t) }");
    assert_eq!(
        bind(&fx).frame(secs(1.5), &Mono).unwrap_err().to_string(),
        "line 1:32: opacity must be 0..1, got 1.5"
    );
}

#[test]
fn limits() {
    // Steps: a loop of loops.
    let e = render(
        "{for a in range(2000)}{for b in range(2000)}{end}{end}",
        0.0,
    )
    .unwrap_err();
    assert_eq!(
        e,
        "line 2:46: the effect needs more than 200000 evaluation steps for one frame"
    );
    // SVG per frame.
    let e = render(
        "{for a in range(2000)}{for b in range(30)}0123456789012345678901234{end}{end}",
        0.0,
    )
    .unwrap_err();
    assert_eq!(
        e,
        "line 2:56: the drawings of this frame are larger than 1048576 bytes"
    );
    // Texts.
    let e = eval_err("join(range(2000), \"0123456789012345678901234567890123456789\")");
    assert_eq!(e, "1:1: text longer than 65536 bytes");
    let big = "x".repeat(40_000);
    let e = eval_err(&format!("\"\"\"{big}\"\"\" + \"\"\"{big}\"\"\""));
    assert_eq!(e, "1:40008: text longer than 65536 bytes");
    let e = eval_err(&format!("\"\"\"{}\"\"\"", "y".repeat(65_537)));
    assert_eq!(e, "1:1: string longer than 65536 bytes");
    // Lists.
    let items = vec!["1"; 2001].join(", ");
    assert_eq!(
        eval_err(&format!("[{items}]")),
        "1:1: list longer than 2000 items"
    );
    // Definitions.
    let long = format!(
        "effect e() {{\n  draw(\"\"\"<svg>{}</svg>\"\"\")\n}}",
        "z".repeat(300 * 1024)
    );
    assert_eq!(
        compile_err(&long),
        format!(
            "line 0:0: the definition is {} bytes; the limit is 262144",
            long.len()
        )
    );
    // Nesting: well below what the stack holds.
    let deep = format!("{}1{}", "(".repeat(70), ")".repeat(70));
    assert!(eval_err(&deep).contains("expression nested deeper than 64"));
    let chain = vec!["1"; 70].join(" + ");
    assert_eq!(eval_err(&chain), "1:257: expression nested deeper than 64");
    let blocks = format!("{}{}", "{if true}".repeat(65), "{end}".repeat(65));
    assert_eq!(
        render(&blocks, 0.0).unwrap_err(),
        "line 2:590: blocks nested deeper than 64"
    );
}

#[test]
fn frames_are_the_same_on_every_thread() {
    fn shared<T: Send + Sync>() {}
    shared::<Effect>();
    shared::<Bound>();
    shared::<Layer>();
    let fx = compile(
        "effect e(n=12) {\n  draw(\"\"\"<g>{for i in range(n)}<r x=\"{noise(t + i, seed=i) * 100}\" y=\"{random(i, frame)}\" o=\"{sin(t * i)}\"/>{end}</g>\"\"\")\n}",
    );
    let b = bind(&fx);
    let run = |b: Bound| {
        (0..50)
            .map(|k| {
                format!(
                    "{:?}",
                    b.frame(stage().fps.frames_to_time(k), &Mono).unwrap()
                )
            })
            .collect::<Vec<_>>()
    };
    let (b1, b2) = (b.clone(), b.clone());
    let t1 = std::thread::spawn(move || run(b1));
    let t2 = std::thread::spawn(move || run(b2));
    let (r1, r2) = (t1.join().unwrap(), t2.join().unwrap());
    assert_eq!(r1, r2);
    assert_eq!(r1, run(b));
    // Recorded once: the same input gives the same bytes on every platform.
    let layers = bind(&fx)
        .frame(stage().fps.frames_to_time(7), &Mono)
        .unwrap();
    let LayerKind::Drawing(d) = &layers[0].kind else {
        panic!()
    };
    assert_eq!(
        d.svg,
        concat!(
            r#"<g><r x="1.3957" y="0.6542" o="0"/><r x="7.1453" y="0.4703" o="0.2764"/>"#,
            r#"<r x="-20.5597" y="0.4704" o="0.5312"/><r x="28.6477" y="0.3573" o="0.7446"/>"#,
            r#"<r x="-12.0133" y="0.9145" o="0.9001"/><r x="21.7911" y="0.4597" o="0.9854"/>"#,
            r#"<r x="-44.3512" y="0.4541" o="0.994"/><r x="-29.0145" y="0.3157" o="0.9252"/>"#,
            r#"<r x="-43.0477" y="0.0535" o="0.7843"/><r x="2.7397" y="0.8212" o="0.5823"/>"#,
            r#"<r x="36.4814" y="0.2176" o="0.335"/><r x="35.1203" y="0.2531" o="0.0616"/></g>"#
        )
    );
}

#[test]
fn scripts_keep_their_meaning() {
    use crate::parser::parse;
    // `effect`, `and`, `or`, `not` stay names where they can be nothing else.
    assert!(parse("effect = 1\nx = effect + 1\nand = 2\nnot(3)\ny = not\n").is_ok());
    for (src, want) in [
        (
            "x = 1 < 2",
            "line 1:7: '<' works only inside effect definitions and drawings; scripts have no comparisons or conditions",
        ),
        (
            "x = a and b",
            "line 1:7: 'and' works only inside effect definitions and drawings; scripts have no comparisons or conditions",
        ),
        (
            "x = not a",
            "line 1:5: 'not' works only inside effect definitions and drawings; scripts have no comparisons or conditions",
        ),
        (
            "x = 1 == 1",
            "line 1:7: '==' works only inside effect definitions and drawings; scripts have no comparisons or conditions",
        ),
        (
            "x = 1 % 2",
            "line 1:7: '%' is not an operator: 10% is the number 0.1; for a remainder use mod(a, b)",
        ),
        (
            "x = a ! b",
            "line 1:7: unexpected character '!' (inside effects, write not x)",
        ),
        // The first error wins, from the parser or from the lexer.
        (
            "x = {a: 1}\ny = 2 ? 3",
            "line 1:5: expected a value, found '{'",
        ),
        (
            "x = 2 ? 3\ny = {a: 1}",
            "line 1:7: unexpected character '?'",
        ),
        ("x = (1,\n 2 ? 3)", "line 2:4: unexpected character '?'"),
        ("<?xml?>", "line 1:1: expected a value, found '<'"),
        (
            "def f():\n  return 1;",
            "line 1:5: unexpected name 'f' after statement (statements are one per line; did you forget a ',' or '|'?)",
        ),
    ] {
        assert_eq!(parse(src).unwrap_err().to_string(), want, "{src}");
    }
    assert_eq!(
        crate::parser::parse_effect("effect e() {\n  picture | opacity(1 ? 2)\n}")
            .unwrap_err()
            .to_string(),
        "line 2:23: unexpected character '?'"
    );
    // A definition in a script keeps its text and its places in the script.
    let p = parse("a = 1\n  effect v(x=1) {\n  picture | opacity(x)  # c\n}  # after\n").unwrap();
    let crate::ast::StmtKind::Effect(def) = &p.stmts[1].kind else {
        panic!("{p:?}")
    };
    assert_eq!(
        def.source,
        "effect v(x=1) {\n  picture | opacity(x)  # c\n}"
    );
    assert_eq!(p.stmts[1].span, Span::new(2, 3));
    assert_eq!(def.name_span, Span::new(2, 10));
    assert_eq!(
        def.params[0].default.as_ref().map(|d| d.1.as_str()),
        Some("1")
    );
    // Triple-quoted texts work wherever a text does.
    let p = parse("t = \"\"\"two\n\"lines\"\"\"\"\n").unwrap();
    let crate::ast::StmtKind::Assign { expr, .. } = &p.stmts[0].kind else {
        panic!()
    };
    assert_eq!(
        expr.kind,
        crate::ast::ExprKind::Str("two\n\"lines\"".into())
    );
}

#[test]
fn lut_files_are_found_however_the_arguments_are_written() {
    let luts = BTreeMap::from([(
        "x.cube".to_string(),
        LutFile {
            path: "/p/x.cube".into(),
            fingerprint: "f".into(),
        },
    )]);
    let (drawings, images, fonts) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let files = files_with(&drawings, &images, &fonts, &luts);
    for src in [
        "effect e() { picture | lut(\"x.cube\", mix=0.5) }",
        "effect e() { picture | lut(mix=0.5, file=\"x.cube\") }",
        "effect e() { picture | lut(file=\"x.cube\", mix=0.5) | opacity(1) }",
    ] {
        assert_eq!(
            files_of(src).unwrap().luts,
            BTreeSet::from(["x.cube".to_string()]),
            "{src}"
        );
        let fx = Effect::compile(src, &files).unwrap();
        let layers = bind(&fx).frame(Time::ZERO, &Mono).unwrap();
        assert_eq!(
            layers[0].ops[0],
            LayerOp::Lut(Lut {
                path: "/p/x.cube".into(),
                fingerprint: "f".into(),
                mix: 0.5
            }),
            "{src}"
        );
        assert_eq!(bind(&fx).luts(), &[luts["x.cube"].clone()][..], "{src}");
    }
    // A bound effect lists its LUTs, each once, in order of first use, for every binding.
    let mut two = luts.clone();
    let y = LutFile {
        path: "/p/y.cube".into(),
        fingerprint: "g".into(),
    };
    two.insert("y.cube".to_string(), y.clone());
    let files = files_with(&drawings, &images, &fonts, &two);
    let src = "effect e(k=1) {\n  picture | lut(\"y.cube\") | lut(\"x.cube\", mix=0.5)\n  fill(\"red\") | lut(\"y.cube\", mix=k)\n}";
    let fx = Effect::compile(src, &files).unwrap();
    let args = BTreeMap::from([("k".to_string(), FxValue::Number(0.25))]);
    assert_eq!(bind(&fx).luts(), &[y.clone(), luts["x.cube"].clone()][..]);
    assert_eq!(fx.bind(&args, stage()).unwrap().luts(), bind(&fx).luts());
    assert_eq!(bind(&fx).files(), (Vec::new(), Vec::new()));
    // Wrong arguments: files_of says what compiling would say.
    for src in [
        "effect e() { picture | lut(mix=0.5) }",
        "effect e() { picture | lut(\"x.cube\", file=\"y.cube\") }",
        "effect e() { picture | lut(name) }",
    ] {
        assert_eq!(
            files_of(src).unwrap_err().to_string(),
            Effect::compile(src, &files).unwrap_err().to_string(),
            "{src}"
        );
    }
}

#[test]
fn every_round_of_a_loop_is_a_step() {
    // 2,000 rounds of 2,000 rounds of nothing: four million steps, not four thousand.
    let src = "effect e() {\n  l = range(2000)\n  draw(\"\"\"<t>{for a in l}{for b in l}{end}{end}</t>\"\"\")\n}";
    assert_eq!(
        compile_err_files(src, &Files::default()),
        "line 3:36: the effect needs more than 200000 evaluation steps for one frame"
    );
}

#[test]
fn operations_count_as_nesting() {
    let layer = |n: usize| format!("effect e() {{\n  picture{}\n}}", " | opacity(1)".repeat(n));
    let layers = bind(&compile(&layer(40))).frame(Time::ZERO, &Mono).unwrap();
    assert_eq!(layers[0].ops.len(), 40);
    // The argument of the 63rd operation is one level too deep.
    assert_eq!(
        compile_err(&layer(70)),
        "line 2:827: expression nested deeper than 64"
    );
    // A definition full of operations stops early, before it builds a deep tree.
    let full = format!(
        "effect e() {{\n  picture{}\n}}",
        "|opacity(1)".repeat(20_000)
    );
    assert!(full.len() < MAX_SOURCE);
    let e = "line 2:701: expression nested deeper than 64";
    assert_eq!(compile_err(&full), e);
    assert_eq!(files_of(&full).unwrap_err().to_string(), e);
}

#[test]
fn a_bound_effect_lists_its_files() {
    let img = |name: &str| ImageFile {
        path: format!("/p/{name}"),
        fingerprint: name.into(),
        width: 2,
        height: 2,
    };
    let font = |face: u32| FontFile {
        path: "/p/y.ttf".into(),
        fingerprint: "fy".into(),
        face,
        name: "Y".into(),
    };
    let images = BTreeMap::from([
        ("a.png".to_string(), img("a.png")),
        ("b.png".to_string(), img("b.png")),
    ]);
    let fonts = BTreeMap::from([("y.ttf".to_string(), font(0))]);
    let (drawings, luts) = (BTreeMap::new(), BTreeMap::new());
    let files = files_with(&drawings, &images, &fonts, &luts);
    let src = r#"effect e(logo=image("a.png"), more=[]) {
  draw("""<svg>{logo}{image("b.png")}{font("y.ttf")}{image("b.png")}{len(more)}</svg>""")
}"#;
    let fx = Effect::compile(src, &files).unwrap();
    let b = fx.bind(&BTreeMap::new(), stage()).unwrap();
    assert_eq!(b.files(), (vec![img("a.png"), img("b.png")], vec![font(0)]));
    // Values add theirs, inside lists too, each once.
    let args = BTreeMap::from([
        ("logo".to_string(), FxValue::Image(img("c.png"))),
        (
            "more".to_string(),
            FxValue::List(vec![
                FxValue::Image(img("b.png")),
                FxValue::Font(font(3)),
                FxValue::List(vec![FxValue::Image(img("d.png"))]),
            ]),
        ),
    ]);
    let b = fx.bind(&args, stage()).unwrap();
    assert_eq!(
        b.files(),
        (
            vec![img("a.png"), img("b.png"), img("c.png"), img("d.png")],
            vec![font(0), font(3)]
        )
    );
}
