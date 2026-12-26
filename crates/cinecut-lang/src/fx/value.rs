//! Values inside effects: one kind of number (f64; times are seconds), text, boolean, list,
//! image, font. Cheap to clone: texts and lists are shared.

use super::{Kind, font_ref, image_ref};
use cinecut_model::fx::{FxValue, ImageFile};
use cinecut_model::text::FontFile;
use std::sync::Arc;

/// The longest text.
pub(crate) const MAX_TEXT: usize = 64 * 1024;
/// The longest list.
pub(crate) const MAX_LIST: usize = 2_000;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum V {
    Num(f64),
    Bool(bool),
    Text(Arc<str>),
    List(Arc<[V]>),
    Image(Arc<ImageFile>),
    Font(Arc<FontFile>),
}

impl V {
    pub(crate) fn kind(&self) -> Kind {
        match self {
            V::Num(_) => Kind::Number,
            V::Bool(_) => Kind::Bool,
            V::Text(_) => Kind::Text,
            V::List(_) => Kind::List,
            V::Image(_) => Kind::Image,
            V::Font(_) => Kind::Font,
        }
    }

    /// A text, checked against the limit.
    pub(crate) fn text(s: String) -> Result<V, String> {
        if s.len() > MAX_TEXT {
            return Err(format!("text longer than {MAX_TEXT} bytes"));
        }
        Ok(V::Text(s.into()))
    }

    /// A list, checked against the limit.
    pub(crate) fn list(items: Vec<V>) -> Result<V, String> {
        if items.len() > MAX_LIST {
            return Err(format!("list longer than {MAX_LIST} items"));
        }
        Ok(V::List(items.into()))
    }

    /// The value from a project's argument; times become seconds.
    pub(crate) fn from_fx(v: &FxValue) -> Result<V, String> {
        Ok(match v {
            FxValue::Time(t) => V::Num(t.as_secs_f64()),
            FxValue::Number(n) if n.is_finite() => V::Num(*n),
            FxValue::Number(n) => return Err(format!("{n} is not a finite number")),
            FxValue::Text(s) => V::text(s.clone())?,
            FxValue::Bool(b) => V::Bool(*b),
            FxValue::List(items) => V::list(
                items
                    .iter()
                    .map(V::from_fx)
                    .collect::<Result<Vec<_>, _>>()?,
            )?,
            FxValue::Image(f) => V::Image(Arc::new(f.clone())),
            FxValue::Font(f) => V::Font(Arc::new(f.clone())),
        })
    }

    /// The value as text: numbers with at most 4 decimals, booleans as 1 and 0, images and fonts
    /// as the references that drawings use. Lists have no text.
    pub(crate) fn to_text(&self) -> Result<String, String> {
        Ok(match self {
            V::Num(x) => num_text(*x),
            V::Bool(b) => if *b { "1" } else { "0" }.to_string(),
            V::Text(s) => s.to_string(),
            V::Image(f) => image_ref(f),
            V::Font(f) => font_ref(f),
            V::List(_) => {
                return Err("a list has no text: join(list, sep) makes one".into());
            }
        })
    }
}

/// A kind with its article, for messages.
pub(crate) fn a(kind: Kind) -> &'static str {
    match kind {
        Kind::Number => "a number",
        Kind::Text => "a text",
        Kind::Bool => "a boolean",
        Kind::List => "a list",
        Kind::Image => "an image",
        Kind::Font => "a font",
    }
}

/// A number as text: at most 4 decimals, no trailing zeros, no exponent, never "-0".
pub(crate) fn num_text(x: f64) -> String {
    let mut s = format!("{x:.4}");
    if s.contains('.') {
        let keep = s.trim_end_matches('0').trim_end_matches('.').len();
        s.truncate(keep);
    }
    if s == "-0" { "0".to_string() } else { s }
}

/// `text` with `& < > " '` written as XML entities.
pub(crate) fn push_escaped(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_as_text() {
        for (x, s) in [
            (0.0, "0"),
            (-0.0, "0"),
            (-0.00001, "0"),
            (1.5, "1.5"),
            (2.0, "2"),
            (0.123456, "0.1235"),
            (-3.25, "-3.25"),
            (1e20, "100000000000000000000"),
            (1e-9, "0"),
            (1920.0, "1920"),
        ] {
            assert_eq!(num_text(x), s, "{x}");
        }
        let mut out = String::new();
        push_escaped(&mut out, "a<b & \"c\" 'd'>");
        assert_eq!(out, "a&lt;b &amp; &quot;c&quot; &apos;d&apos;&gt;");
    }
}
