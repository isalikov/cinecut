//! The functions of effects: their signatures, checked when a definition is compiled, and what
//! they compute. Results do not depend on the platform: `libm` for sin, cos, exp, pow and atan2,
//! our own hash for `random` and `noise`.

use super::run::Cx;
use super::value::{MAX_LIST, MAX_TEXT, V, a, num_text};
use super::{Kind, TextMeasure};
use crate::eval::parse_color;
use cinecut_model::project::{Curve, Ease};
use cinecut_model::time::Time;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Func {
    Min,
    Max,
    Abs,
    Sign,
    Floor,
    Ceil,
    Sqrt,
    Exp,
    Sin,
    Cos,
    Round,
    Pow,
    Atan2,
    Mod,
    Clamp,
    Lerp,
    Ramp,
    Ease(Ease),
    Keys,
    Blink,
    Random,
    Noise,
    Timecode,
    Fixed,
    Pad,
    Upper,
    Lower,
    Len,
    Words,
    Chars,
    Lines,
    Slice,
    Join,
    Item,
    Range,
    TextWidth,
    Wrap,
    Mix,
}

/// What a call may be given.
pub(crate) struct Sig {
    pub name: &'static str,
    /// Parameter names, in order.
    pub params: &'static [&'static str],
    /// How many of them must be given.
    pub required: usize,
    /// Any number of values (at least `required`), by position only.
    pub many: bool,
    /// The kind of the result, when it does not depend on the arguments.
    pub result: Option<Kind>,
}

const fn sig(
    name: &'static str,
    params: &'static [&'static str],
    required: usize,
    result: Option<Kind>,
) -> Sig {
    Sig {
        name,
        params,
        required,
        many: false,
        result,
    }
}

const fn many(name: &'static str, result: Kind) -> Sig {
    Sig {
        name,
        params: &[],
        required: 1,
        many: true,
        result: Some(result),
    }
}

const NUM: Option<Kind> = Some(Kind::Number);
const TEXT: Option<Kind> = Some(Kind::Text);
const LIST: Option<Kind> = Some(Kind::List);

/// Every function, with what the compiler knows of it. `if`, `image` and `font` are read by the
/// compiler itself and listed in [`SPECIAL`].
pub(crate) const FUNCS: &[(Sig, Func)] = &[
    (many("min", Kind::Number), Func::Min),
    (many("max", Kind::Number), Func::Max),
    (sig("abs", &["x"], 1, NUM), Func::Abs),
    (sig("sign", &["x"], 1, NUM), Func::Sign),
    (sig("floor", &["x"], 1, NUM), Func::Floor),
    (sig("ceil", &["x"], 1, NUM), Func::Ceil),
    (sig("sqrt", &["x"], 1, NUM), Func::Sqrt),
    (sig("exp", &["x"], 1, NUM), Func::Exp),
    (sig("sin", &["x"], 1, NUM), Func::Sin),
    (sig("cos", &["x"], 1, NUM), Func::Cos),
    (sig("round", &["x", "digits"], 1, NUM), Func::Round),
    (sig("pow", &["x", "y"], 2, NUM), Func::Pow),
    (sig("atan2", &["y", "x"], 2, NUM), Func::Atan2),
    (sig("mod", &["a", "b"], 2, NUM), Func::Mod),
    (sig("clamp", &["x", "lo", "hi"], 1, NUM), Func::Clamp),
    (sig("lerp", &["a", "b", "k"], 3, NUM), Func::Lerp),
    (sig("ramp", &["x", "from", "to"], 3, NUM), Func::Ramp),
    (
        sig("ease", &["x", "from", "to"], 1, NUM),
        Func::Ease(Ease::Ease),
    ),
    (
        sig("ease_in", &["x", "from", "to"], 1, NUM),
        Func::Ease(Ease::EaseIn),
    ),
    (
        sig("ease_out", &["x", "from", "to"], 1, NUM),
        Func::Ease(Ease::EaseOut),
    ),
    (sig("keys", &["keys", "x"], 1, None), Func::Keys),
    (
        sig("blink", &["x", "period", "on"], 2, Some(Kind::Bool)),
        Func::Blink,
    ),
    (many("random", Kind::Number), Func::Random),
    (sig("noise", &["x", "seed"], 1, NUM), Func::Noise),
    (sig("timecode", &["x"], 1, TEXT), Func::Timecode),
    (sig("fixed", &["x", "digits"], 2, TEXT), Func::Fixed),
    (sig("pad", &["n", "width"], 2, TEXT), Func::Pad),
    (sig("upper", &["text"], 1, TEXT), Func::Upper),
    (sig("lower", &["text"], 1, TEXT), Func::Lower),
    (sig("len", &["x"], 1, NUM), Func::Len),
    (sig("words", &["text"], 1, LIST), Func::Words),
    (sig("chars", &["text"], 1, LIST), Func::Chars),
    (sig("lines", &["text"], 1, LIST), Func::Lines),
    (sig("slice", &["x", "from", "to"], 2, None), Func::Slice),
    (sig("join", &["list", "sep"], 1, TEXT), Func::Join),
    (sig("item", &["list", "i"], 2, None), Func::Item),
    (sig("range", &["a", "b"], 1, LIST), Func::Range),
    (
        sig("text_width", &["text", "size", "weight", "font"], 2, NUM),
        Func::TextWidth,
    ),
    (
        sig(
            "wrap",
            &["text", "width", "size", "weight", "font"],
            3,
            LIST,
        ),
        Func::Wrap,
    ),
    (sig("mix", &["a", "b", "k"], 3, TEXT), Func::Mix),
];

/// Functions the compiler reads itself.
pub(crate) const SPECIAL: &[Sig] = &[
    sig("if", &["cond", "then", "else"], 3, None),
    sig("image", &["file"], 1, Some(Kind::Image)),
    sig("font", &["file", "face"], 1, Some(Kind::Font)),
];

/// The signature and function of `name`.
pub(crate) fn find(name: &str) -> Option<&'static (Sig, Func)> {
    FUNCS.iter().find(|(s, _)| s.name == name)
}

/// Every function name, for hints.
pub(crate) fn names() -> impl Iterator<Item = &'static str> {
    FUNCS
        .iter()
        .map(|(s, _)| s.name)
        .chain(SPECIAL.iter().map(|s| s.name))
}

impl Func {
    /// Whether it needs a [`TextMeasure`], which defaults do not have.
    pub(crate) fn measures(self) -> bool {
        matches!(self, Func::TextWidth | Func::Wrap)
    }
}

/// A number: booleans count as 1 and 0.
fn num(v: &V, what: &str) -> Result<f64, String> {
    match v {
        V::Num(x) => Ok(*x),
        V::Bool(b) => Ok(f64::from(u8::from(*b))),
        other => Err(format!("{what} must be a number, got {}", a(other.kind()))),
    }
}

/// A whole number.
fn whole(v: &V, what: &str) -> Result<i64, String> {
    let x = num(v, what)?;
    if x.fract() != 0.0 || x.abs() > 9.0e15 {
        return Err(format!(
            "{what} must be a whole number, got {}",
            num_text(x)
        ));
    }
    Ok(x as i64)
}

fn text<'v>(v: &'v V, what: &str) -> Result<&'v str, String> {
    match v {
        V::Text(s) => Ok(s),
        other => Err(format!("{what} must be a text, got {}", a(other.kind()))),
    }
}

fn list<'v>(v: &'v V, what: &str) -> Result<&'v [V], String> {
    match v {
        V::List(items) => Ok(items),
        other => Err(format!("{what} must be a list, got {}", a(other.kind()))),
    }
}

/// Progress of `x` from `from` to `to`, clamped to 0..1 (a jump at `to` when they are equal).
fn progress(x: f64, from: f64, to: f64) -> f64 {
    if to == from {
        return if x >= to { 1.0 } else { 0.0 };
    }
    ((x - from) / (to - from)).clamp(0.0, 1.0)
}

/// `10^n` for the digits of `round` and `fixed`, exact.
const POW10: [f64; 11] = [1.0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10];

fn digits(v: &V, what: &str, lo: i64) -> Result<i64, String> {
    let d = whole(v, what)?;
    if !(lo..=10).contains(&d) {
        return Err(format!("{what} must be {lo}..10, got {d}"));
    }
    Ok(d)
}

/// What the call `f` gives for `args` (in parameter order; `None`: not given).
pub(crate) fn apply(f: Func, args: &[Option<V>], cx: &mut Cx) -> Result<V, String> {
    let arg = |i: usize| args.get(i).and_then(Option::as_ref);
    // Required arguments were checked by the compiler.
    let req =
        |i: usize| arg(i).ok_or_else(|| "internal: a required argument is missing".to_string());
    let n = |i: usize, what: &str| req(i).and_then(|v| num(v, what));
    let x = || n(0, "x");
    let number = |v: f64| -> Result<V, String> {
        if v.is_finite() {
            Ok(V::Num(v))
        } else {
            Err("the result is not a finite number".into())
        }
    };
    match f {
        Func::Min | Func::Max => {
            let values: Vec<V> = match args {
                [Some(V::List(items))] => items.to_vec(),
                [Some(_)] => {
                    return Err(format!(
                        "{}() takes two or more numbers, or one list",
                        if f == Func::Min { "min" } else { "max" }
                    ));
                }
                _ => args.iter().flatten().cloned().collect(),
            };
            let mut best: Option<f64> = None;
            for v in &values {
                let v = num(v, "each value")?;
                best = Some(match best {
                    None => v,
                    Some(b) if f == Func::Min => b.min(v),
                    Some(b) => b.max(v),
                });
            }
            best.map(V::Num)
                .ok_or_else(|| "the list is empty".to_string())
        }
        Func::Abs => number(x()?.abs()),
        Func::Sign => {
            let v = x()?;
            number(if v > 0.0 {
                1.0
            } else if v < 0.0 {
                -1.0
            } else {
                0.0
            })
        }
        Func::Floor => number(x()?.floor()),
        Func::Ceil => number(x()?.ceil()),
        Func::Sqrt => number(x()?.sqrt()),
        Func::Exp => number(libm::exp(x()?)),
        Func::Sin => number(libm::sin(x()?)),
        Func::Cos => number(libm::cos(x()?)),
        Func::Round => {
            let v = x()?;
            let d = match arg(1) {
                Some(d) => digits(d, "digits", -10)?,
                None => 0,
            };
            let p = POW10[d.unsigned_abs() as usize];
            number(match d {
                0 => v.round(),
                d if d > 0 => (v * p).round() / p,
                _ => (v / p).round() * p,
            })
        }
        Func::Pow => number(libm::pow(x()?, n(1, "y")?)),
        Func::Atan2 => number(libm::atan2(n(0, "y")?, n(1, "x")?)),
        Func::Mod => {
            let (p, q) = (n(0, "a")?, n(1, "b")?);
            if q == 0.0 {
                return Err("mod by zero".into());
            }
            let r = p % q;
            number(if r != 0.0 && (r < 0.0) != (q < 0.0) {
                r + q
            } else {
                r
            })
        }
        Func::Clamp => {
            let lo = arg(1).map_or(Ok(0.0), |v| num(v, "lo"))?;
            let hi = arg(2).map_or(Ok(1.0), |v| num(v, "hi"))?;
            if lo > hi {
                return Err(format!(
                    "lo ({}) is above hi ({})",
                    num_text(lo),
                    num_text(hi)
                ));
            }
            number(x()?.clamp(lo, hi))
        }
        Func::Lerp => {
            let (p, q, k) = (n(0, "a")?, n(1, "b")?, n(2, "k")?);
            number(p + (q - p) * k)
        }
        Func::Ramp => number(progress(x()?, n(1, "from")?, n(2, "to")?)),
        Func::Ease(e) => {
            let u = match (arg(1), arg(2)) {
                (None, None) => x()?.clamp(0.0, 1.0),
                (Some(from), Some(to)) => progress(x()?, num(from, "from")?, num(to, "to")?),
                _ => return Err("give a progress x, or x, from and to".into()),
            };
            number(e.f(u))
        }
        Func::Keys => {
            let at = match arg(1) {
                Some(v) => num(v, "x")?,
                None => cx.t,
            };
            keys(req(0)?, at)
        }
        Func::Blink => {
            let period = n(1, "period")?;
            if period <= 0.0 {
                return Err("period must be above 0".into());
            }
            let on = arg(2).map_or(Ok(0.5), |v| num(v, "on"))?;
            let phase = x()? % period;
            let phase = if phase < 0.0 { phase + period } else { phase };
            Ok(V::Bool(phase / period < on))
        }
        Func::Random => {
            let mut h = SEED;
            for v in args.iter().flatten() {
                match v {
                    V::Num(_) | V::Bool(_) => {
                        // `+ 0.0` makes -0 and 0 alike.
                        let bits = (num(v, "")? + 0.0).to_bits();
                        h = mix64(mix64(h ^ 1) ^ bits);
                    }
                    V::Text(s) => {
                        h = mix64(mix64(h ^ 2) ^ s.len() as u64);
                        for chunk in s.as_bytes().chunks(8) {
                            let mut b = [0u8; 8];
                            b[..chunk.len()].copy_from_slice(chunk);
                            h = mix64(h ^ u64::from_le_bytes(b));
                        }
                    }
                    other => {
                        return Err(format!(
                            "random() takes numbers and texts, got {}",
                            a(other.kind())
                        ));
                    }
                }
            }
            Ok(V::Num(unit(mix64(h))))
        }
        Func::Noise => {
            let seed = arg(1).map_or(Ok(0.0), |v| num(v, "seed"))?;
            number(noise(x()?, seed))
        }
        Func::Timecode => V::text(timecode(x()?, cx)),
        Func::Fixed => {
            let d = digits(req(1)?, "digits", 0)? as usize;
            let s = format!("{:.*}", d, x()?);
            V::text(
                if s.starts_with('-') && s.bytes().all(|b| matches!(b, b'-' | b'0' | b'.')) {
                    s[1..].to_string()
                } else {
                    s
                },
            )
        }
        Func::Pad => {
            let v = whole(req(0)?, "n")?;
            let width = whole(req(1)?, "width")?;
            if !(0..=64).contains(&width) {
                return Err(format!("width must be 0..64, got {width}"));
            }
            V::text(format!("{v:0width$}", width = width as usize))
        }
        Func::Upper => V::text(text(req(0)?, "text")?.to_uppercase()),
        Func::Lower => V::text(text(req(0)?, "text")?.to_lowercase()),
        Func::Len => match req(0)? {
            V::Text(s) => Ok(V::Num(s.chars().count() as f64)),
            V::List(items) => Ok(V::Num(items.len() as f64)),
            other => Err(format!(
                "len() takes a text or a list, got {}",
                a(other.kind())
            )),
        },
        Func::Words => texts(cx, text(req(0)?, "text")?.split_whitespace()),
        Func::Chars => {
            let s = text(req(0)?, "text")?;
            texts(cx, s.char_indices().map(|(i, c)| &s[i..i + c.len_utf8()]))
        }
        Func::Lines => texts(
            cx,
            text(req(0)?, "text")?
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l)),
        ),
        Func::Slice => {
            let from = whole(req(1)?, "from")?;
            let to = arg(2).map(|v| whole(v, "to")).transpose()?;
            let bounds = |len: usize| {
                let at = |i: i64| {
                    let i = if i < 0 { len as i64 + i } else { i };
                    i.clamp(0, len as i64) as usize
                };
                let (a, b) = (at(from), to.map_or(len, at));
                (a, b.max(a))
            };
            match req(0)? {
                V::Text(s) => {
                    let chars: Vec<char> = s.chars().collect();
                    let (a, b) = bounds(chars.len());
                    V::text(chars[a..b].iter().collect())
                }
                V::List(items) => {
                    let (a, b) = bounds(items.len());
                    Ok(V::List(items[a..b].into()))
                }
                other => Err(format!(
                    "slice() takes a text or a list, got {}",
                    a(other.kind())
                )),
            }
        }
        Func::Join => {
            let items = list(req(0)?, "list")?;
            let sep = match arg(1) {
                Some(v) => text(v, "sep")?,
                None => "",
            };
            let mut out = String::new();
            for (k, v) in items.iter().enumerate() {
                cx.step()?;
                if k > 0 {
                    out.push_str(sep);
                }
                out.push_str(&v.to_text()?);
                if out.len() > MAX_TEXT {
                    return Err(format!("text longer than {MAX_TEXT} bytes"));
                }
            }
            V::text(out)
        }
        Func::Item => {
            let items = list(req(0)?, "list")?;
            let i = whole(req(1)?, "i")?;
            let at = if i < 0 { items.len() as i64 + i } else { i };
            usize::try_from(at)
                .ok()
                .and_then(|at| items.get(at))
                .cloned()
                .ok_or_else(|| format!("item {i} is outside a list of {} items", items.len()))
        }
        Func::Range => {
            let (from, to) = match arg(1) {
                None => (0, whole(req(0)?, "n")?),
                Some(b) => (whole(req(0)?, "a")?, whole(b, "b")?),
            };
            let count = (to - from).max(0);
            if count > MAX_LIST as i64 {
                return Err(format!("list longer than {MAX_LIST} items"));
            }
            for _ in 0..count {
                cx.step()?;
            }
            Ok(V::List((from..to).map(|k| V::Num(k as f64)).collect()))
        }
        Func::TextWidth => {
            // A text with line breaks is as wide as its widest line, so that the width of
            // join(wrap(...), "\n") is that of the wrapped text.
            let s = text(req(0)?, "text")?;
            let (size, weight, font) = measure_args(args, 1)?;
            let mut w: f64 = 0.0;
            for line in s.split('\n') {
                w = w.max(cx.measure(line, size, weight, font.as_deref())?);
            }
            number(w)
        }
        Func::Wrap => {
            let s = text(req(0)?, "text")?;
            let width = n(1, "width")?;
            let (size, weight, font) = measure_args(args, 2)?;
            let mut lines: Vec<V> = Vec::new();
            for para in s.split('\n') {
                let mut line = String::new();
                for word in para.split_whitespace() {
                    if line.is_empty() {
                        line.push_str(word);
                        continue;
                    }
                    let candidate = format!("{line} {word}");
                    if cx.measure(&candidate, size, weight, font.as_deref())? <= width {
                        line = candidate;
                    } else {
                        lines.push(V::text(std::mem::replace(&mut line, word.to_string()))?);
                    }
                }
                lines.push(V::text(line)?);
                if lines.len() > MAX_LIST {
                    return Err(format!("list longer than {MAX_LIST} items"));
                }
            }
            V::list(lines)
        }
        Func::Mix => {
            let ca = parse_color(text(req(0)?, "a")?)?;
            let cb = parse_color(text(req(1)?, "b")?)?;
            let k = n(2, "k")?.clamp(0.0, 1.0);
            let c: Vec<u8> = ca
                .iter()
                .zip(cb)
                .map(|(&p, q)| (f64::from(p) + (f64::from(q) - f64::from(p)) * k).round() as u8)
                .collect();
            let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
            V::text(if c[3] == 255 {
                format!("#{}", hex(&c[..3]))
            } else {
                format!("#{}", hex(&c))
            })
        }
    }
}

/// Size, weight and font of `text_width` and `wrap`, from argument `at` on.
#[allow(clippy::type_complexity)]
fn measure_args(
    args: &[Option<V>],
    at: usize,
) -> Result<
    (
        f64,
        u16,
        Option<std::sync::Arc<cinecut_model::text::FontFile>>,
    ),
    String,
> {
    let size = match args.get(at).and_then(Option::as_ref) {
        Some(v) => num(v, "size")?,
        None => return Err("internal: size is missing".into()),
    };
    if size <= 0.0 {
        return Err(format!("size must be above 0, got {}", num_text(size)));
    }
    let weight = args.get(at + 1).and_then(Option::as_ref);
    let font = match args.get(at + 2).and_then(Option::as_ref) {
        None => None,
        Some(V::Font(f)) => Some(f.clone()),
        Some(other) => {
            return Err(format!(
                "font must be a font, from font(\"file.ttf\"), got {}",
                a(other.kind())
            ));
        }
    };
    let weight = match (weight, &font) {
        (Some(_), Some(_)) => {
            return Err("give weight= or font=, not both: a font file has its own weight".into());
        }
        (Some(w), None) => {
            let w = whole(w, "weight")?;
            if ![400, 500, 600, 700].contains(&w) {
                return Err(format!(
                    "weight must be 400, 500, 600 or 700 (the bundled Inter), got {w}"
                ));
            }
            w as u16
        }
        (None, _) => 400,
    };
    Ok((size, weight, font))
}

/// A list of texts, each a step.
fn texts<'s>(cx: &mut Cx, parts: impl Iterator<Item = &'s str>) -> Result<V, String> {
    let mut out = Vec::new();
    for p in parts {
        cx.step()?;
        if out.len() >= MAX_LIST {
            return Err(format!("list longer than {MAX_LIST} items"));
        }
        out.push(V::Text(p.into()));
    }
    Ok(V::List(out.into()))
}

/// `keys([(t0, v0), (t1, v1, "ease_out")], x)`: values held before the first key and after the
/// last; between keys the curve named at the earlier key, as everywhere in Cine-Pipe.
fn keys(v: &V, x: f64) -> Result<V, String> {
    let shape = || {
        "keys must be a list of (time, value) pairs, e.g. [(0s, 0), (1s, 1, \"ease_out\")]"
            .to_string()
    };
    let items = list(v, "keys")?;
    if items.is_empty() {
        return Err(shape());
    }
    let mut parsed: Vec<(f64, &V, Curve)> = Vec::with_capacity(items.len());
    for it in items {
        let V::List(pair) = it else {
            return Err(shape());
        };
        let (at, val, ease) = match &pair[..] {
            [at, val] => (at, val, Ease::Linear),
            [at, val, V::Text(name)] => (
                at,
                val,
                Ease::parse(name).ok_or_else(|| {
                    format!("unknown ease '{name}': linear, ease, ease_in, ease_out or hold")
                })?,
            ),
            _ => return Err(shape()),
        };
        let at = num(at, "a key time")?;
        if let Some((prev, _, _)) = parsed.last()
            && at < *prev
        {
            return Err(format!(
                "key times must not go back: {} after {}",
                num_text(at),
                num_text(*prev)
            ));
        }
        parsed.push((at, val, Curve::of(ease)));
    }
    let width = |v: &V| match v {
        V::List(xs) => Some(xs.len()),
        _ => None,
    };
    let w0 = width(parsed[0].1);
    for (_, v, _) in &parsed {
        if width(v) != w0 {
            return Err("key values must all be numbers, or all lists of the same length".into());
        }
    }
    let (first, last) = (parsed[0], parsed[parsed.len() - 1]);
    let pick = |v: &V| -> Result<V, String> {
        match v {
            V::List(xs) => {
                for x in xs.iter() {
                    num(x, "a key value")?;
                }
                Ok(v.clone())
            }
            other => Ok(V::Num(num(other, "a key value")?)),
        }
    };
    if x <= first.0 {
        return pick(first.1);
    }
    if x >= last.0 {
        return pick(last.1);
    }
    let i = parsed.iter().position(|k| k.0 > x).ok_or_else(shape)?;
    let (ka, kb) = (parsed[i - 1], parsed[i]);
    let f = ka.2.at((x - ka.0) / (kb.0 - ka.0));
    let blend = |p: &V, q: &V| -> Result<f64, String> {
        let (p, q) = (num(p, "a key value")?, num(q, "a key value")?);
        Ok(p + (q - p) * f)
    };
    match (ka.1, kb.1) {
        (V::List(p), V::List(q)) => Ok(V::List(
            p.iter()
                .zip(q.iter())
                .map(|(p, q)| blend(p, q).map(V::Num))
                .collect::<Result<Vec<_>, _>>()?
                .into(),
        )),
        (p, q) => Ok(V::Num(blend(p, q)?)),
    }
}

const SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// SplitMix64's finaliser.
fn mix64(z: u64) -> u64 {
    let z = z.wrapping_add(SEED);
    let z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A hash as a number in [0, 1).
fn unit(h: u64) -> f64 {
    (h >> 11) as f64 / (1u64 << 53) as f64
}

/// Smooth noise in -1..1: gradients from a hash at whole numbers, blended with a quintic.
fn noise(x: f64, seed: f64) -> f64 {
    let grad = |i: f64| {
        let h = mix64(mix64(SEED ^ seed.to_bits()) ^ i.to_bits());
        unit(mix64(h)) * 2.0 - 1.0
    };
    let i0 = x.floor();
    let f = x - i0;
    let (n0, n1) = (grad(i0) * f, grad(i0 + 1.0) * (f - 1.0));
    let s = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    ((n0 + (n1 - n0) * s) * 2.0).clamp(-1.0, 1.0)
}

/// `HH:MM:SS:FF` of `secs` at the stage's rate (non-drop, at the rounded whole rate).
fn timecode(secs: f64, cx: &Cx) -> String {
    let rate = cx.fps;
    let t = Time::from_secs_f64(secs.abs()).unwrap_or(Time::ZERO);
    // One flick of slack: frame times are rounded to the nearest flick.
    let frames = rate
        .time_to_frames_floor(Time(t.0.saturating_add(1)))
        .max(0);
    let base = ((rate.num as f64 / rate.den as f64).round() as i64).max(1);
    let w = (base - 1).to_string().len().max(2);
    let (h, m, s, f) = (
        frames / (3600 * base),
        frames / (60 * base) % 60,
        frames / base % 60,
        frames % base,
    );
    let sign = if secs < 0.0 && frames > 0 { "-" } else { "" };
    format!("{sign}{h:02}:{m:02}:{s:02}:{f:0w$}")
}

/// Seconds of `frames` at the stage's rate: what `10f` means inside an effect.
pub(crate) fn frames_secs(frames: f64, cx: &Cx) -> f64 {
    frames * cx.fps.den as f64 / cx.fps.num as f64
}

/// The width of `text` as the renderer draws it, checked.
pub(crate) fn measured(
    m: &dyn TextMeasure,
    text: &str,
    size: f64,
    weight: u16,
    font: Option<&cinecut_model::text::FontFile>,
) -> Result<f64, String> {
    let w = m.width(text, size, weight, font)?;
    if !w.is_finite() || w < 0.0 {
        return Err(format!("the width of the text is {w}"));
    }
    Ok(w)
}
