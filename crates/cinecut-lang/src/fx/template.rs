//! Templates: SVG text with `{expr}`, `{for x in list}…{end}`, `{for i, x in list}…{end}`,
//! `{if c}…{else}…{end}`; `{{` and `}}` are literal braces. Read into pieces whose expressions
//! carry places in the definition or the drawing file.

use super::text::{TextMap, byte_at};
use crate::ast::{Expr, ExprKind, Span};
use crate::error::LangError;
use crate::parser::{MAX_DEPTH, parse_fx_expr};

/// A part of a template.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Piece {
    /// Bytes `from..to` of the template, as they are.
    Text { from: usize, to: usize },
    /// `{{` or `}}` at byte `at`: one brace.
    Brace { brace: char, at: usize },
    /// `{expr}`; `at` is the place of the `{`.
    Put { expr: Expr, at: Span },
    For {
        index: Option<(String, Span)>,
        item: (String, Span),
        list: Expr,
        body: Vec<Piece>,
        at: Span,
    },
    If {
        cond: Expr,
        then: Vec<Piece>,
        other: Vec<Piece>,
        at: Span,
    },
}

/// What a `{…}` holds.
enum Tag {
    Put(Expr),
    For {
        index: Option<(String, Span)>,
        item: (String, Span),
        list: Expr,
    },
    If(Expr),
    Else,
    End,
}

/// A block that is open while reading.
struct Open {
    tag: OpenTag,
    at: Span,
    pieces: Vec<Piece>,
    /// The pieces before `{else}`.
    then: Option<Vec<Piece>>,
}

enum OpenTag {
    For {
        index: Option<(String, Span)>,
        item: (String, Span),
        list: Expr,
    },
    If(Expr),
}

/// Reads `text`; `map` gives the places of its bytes.
pub(crate) fn parse(text: &str, map: &TextMap) -> Result<Vec<Piece>, LangError> {
    let at = |byte: usize| map.span(text, byte);
    let mut stack: Vec<Open> = Vec::new();
    let mut top: Vec<Piece> = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut lit = 0;
    macro_rules! out {
        () => {
            stack.last_mut().map_or(&mut top, |o| &mut o.pieces)
        };
    }
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'{' && b != b'}' {
            i += 1;
            continue;
        }
        if lit < i {
            out!().push(Piece::Text { from: lit, to: i });
        }
        if bytes.get(i + 1) == Some(&b) {
            out!().push(Piece::Brace {
                brace: b as char,
                at: i,
            });
            i += 2;
            lit = i;
            continue;
        }
        if b == b'}' {
            return Err(LangError::new(
                at(i),
                "'}' without '{' (a literal brace is written }})",
            ));
        }
        let open = at(i);
        let end = closing(bytes, i + 1).map_err(|e| match e {
            Some(b) => LangError::new(
                at(b),
                "a backslash before a quote in {…}: write a plain quote, {image(\"logo.png\")}; nothing is escaped in a \"\"\"…\"\"\" text or a drawing file",
            ),
            None => LangError::new(open, "'{' without '}' (a literal brace is written {{)"),
        })?;
        let inner = &text[i + 1..end];
        let place = |b: usize| map.span(text, i + 1 + b);
        match tag(inner, &place).map_err(|e| css_hint(e, inner))? {
            Tag::Put(expr) => out!().push(Piece::Put { expr, at: open }),
            Tag::For { index, item, list } => {
                if stack.len() >= MAX_DEPTH {
                    return Err(LangError::new(
                        open,
                        format!("blocks nested deeper than {MAX_DEPTH}"),
                    ));
                }
                stack.push(Open {
                    tag: OpenTag::For { index, item, list },
                    at: open,
                    pieces: Vec::new(),
                    then: None,
                });
            }
            Tag::If(cond) => {
                if stack.len() >= MAX_DEPTH {
                    return Err(LangError::new(
                        open,
                        format!("blocks nested deeper than {MAX_DEPTH}"),
                    ));
                }
                stack.push(Open {
                    tag: OpenTag::If(cond),
                    at: open,
                    pieces: Vec::new(),
                    then: None,
                });
            }
            Tag::Else => match stack.last_mut() {
                Some(o) if matches!(o.tag, OpenTag::If(_)) && o.then.is_none() => {
                    o.then = Some(std::mem::take(&mut o.pieces));
                }
                Some(o) if matches!(o.tag, OpenTag::If(_)) => {
                    return Err(LangError::new(open, "a second {else} in one {if}"));
                }
                _ => return Err(LangError::new(open, "{else} without {if}")),
            },
            Tag::End => {
                let Some(o) = stack.pop() else {
                    return Err(LangError::new(open, "{end} without {for} or {if}"));
                };
                let piece = match o.tag {
                    OpenTag::For { index, item, list } => Piece::For {
                        index,
                        item,
                        list,
                        body: o.pieces,
                        at: o.at,
                    },
                    OpenTag::If(cond) => match o.then {
                        Some(then) => Piece::If {
                            cond,
                            then,
                            other: o.pieces,
                            at: o.at,
                        },
                        None => Piece::If {
                            cond,
                            then: o.pieces,
                            other: Vec::new(),
                            at: o.at,
                        },
                    },
                };
                out!().push(piece);
            }
        }
        i = end + 1;
        lit = i;
    }
    if let Some(o) = stack.last() {
        let what = match o.tag {
            OpenTag::For { .. } => "{for}",
            OpenTag::If(_) => "{if}",
        };
        return Err(LangError::new(o.at, format!("{what} without {{end}}")));
    }
    if lit < bytes.len() {
        top.push(Piece::Text {
            from: lit,
            to: bytes.len(),
        });
    }
    Ok(top)
}

/// The byte of the `}` that closes the brace opened just before `from`: strings and brackets in
/// between are skipped.
/// The `}` that closes the `{` before `from`. `Err(Some(at))`: a backslash before a quote outside
/// a string (an escape where nothing is escaped); `Err(None)`: no `}`.
fn closing(bytes: &[u8], from: usize) -> Result<usize, Option<usize>> {
    let mut depth = 0usize;
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if matches!(bytes.get(i + 1), Some(b'"' | b'\'')) => return Err(Some(i)),
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < bytes.len() && bytes[i] != q && bytes[i] != b'\n' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b'}' if depth == 0 => return Ok(i),
            b'}' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    Err(None)
}

/// Reads what a `{…}` holds; `place` gives the place of a byte of `inner`.
fn tag(inner: &str, place: &dyn Fn(usize) -> Span) -> Result<Tag, LangError> {
    let trimmed = inner.trim_start();
    let lead = inner.len() - trimmed.len();
    let word_end = trimmed
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(trimmed.len());
    let (word, rest) = trimmed.split_at(word_end);
    // `text` is the part of `inner` from byte `offset`.
    let expr = |text: &str, offset: usize| -> Result<Expr, LangError> {
        let at = |s: Span| place(offset + byte_at(text, s));
        let mut e = parse_fx_expr(text).map_err(|e| LangError::new(at(e.span), e.message))?;
        shift(&mut e, &at);
        Ok(e)
    };
    let whole = |text: &str| text.trim().is_empty();
    match word {
        "end" if whole(rest) => Ok(Tag::End),
        "else" if whole(rest) => Ok(Tag::Else),
        "else" if rest.trim_start().starts_with("if") => Err(LangError::new(
            place(lead),
            "there is no {else if}: write {else}{if c}…{end}{end}",
        )),
        "for" if rest.starts_with(char::is_whitespace) => {
            for_tag(inner, lead + word_end, place, &expr)
        }
        "if" if rest.starts_with('(') => {
            // `{if(c, a, b)}` is the function; anything else after `{if` is a block.
            match parse_fx_expr(inner) {
                Ok(e) if matches!(&e.kind, ExprKind::Call(c) if c.args.len() == 3) => {
                    Ok(Tag::Put(expr(inner, 0)?))
                }
                _ => Ok(Tag::If(expr(rest, lead + word_end)?)),
            }
        }
        "if" if rest.starts_with(char::is_whitespace) => Ok(Tag::If(expr(rest, lead + word_end)?)),
        "if" if whole(rest) => Err(LangError::new(
            place(lead),
            "{if} needs a condition: {if x > 0}…{end}",
        )),
        _ if whole(inner) => Err(LangError::new(
            place(0),
            "nothing between the braces (literal braces are written {{ and }})",
        )),
        _ => Ok(Tag::Put(expr(inner, 0)?)),
    }
}

/// `for x in list` or `for i, x in list`; `start` is the byte of `inner` after `for`.
fn for_tag(
    inner: &str,
    start: usize,
    place: &dyn Fn(usize) -> Span,
    expr: &dyn Fn(&str, usize) -> Result<Expr, LangError>,
) -> Result<Tag, LangError> {
    let form = |at: usize| {
        LangError::new(
            place(at),
            "a loop is written {for x in list} or {for i, x in list}",
        )
    };
    let mut at = start;
    let name = |at: &mut usize| -> Option<(String, Span)> {
        let rest = &inner[*at..];
        let skip = rest.len() - rest.trim_start().len();
        let from = *at + skip;
        let len = inner[from..]
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(inner.len() - from);
        let word = &inner[from..from + len];
        if len == 0 || word.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        *at = from + len;
        Some((word.to_string(), place(from)))
    };
    let first = name(&mut at).ok_or_else(|| form(at))?;
    let rest = inner[at..].trim_start();
    let (index, item) = if let Some(after) = rest.strip_prefix(',') {
        at = inner.len() - after.len();
        let second = name(&mut at).ok_or_else(|| form(at))?;
        (Some(first), second)
    } else {
        (None, first)
    };
    let before = at;
    match name(&mut at) {
        Some((word, _)) if word == "in" => {}
        Some((_, span)) => {
            return Err(LangError::new(
                span,
                "a loop is written {for x in list} or {for i, x in list}",
            ));
        }
        None => return Err(form(before)),
    }
    if inner[at..].trim().is_empty() {
        return Err(form(at));
    }
    let list = expr(&inner[at..], at)?;
    Ok(Tag::For { index, item, list })
}

/// A failed `{…}` that looks like CSS gets a hint about literal braces.
fn css_hint(mut e: LangError, inner: &str) -> LangError {
    if inner.contains(':') || inner.contains(';') {
        e.message
            .push_str(" (a literal brace, as in CSS, is written {{ and }})");
    }
    e
}

/// Moves every place in `e` by `f`.
pub(crate) fn shift(e: &mut Expr, f: &dyn Fn(Span) -> Span) {
    e.span = f(e.span);
    match &mut e.kind {
        ExprKind::List(items) => items.iter_mut().for_each(|x| shift(x, f)),
        ExprKind::Call(c) => {
            c.span = f(c.span);
            for a in &mut c.args {
                a.span = f(a.span);
                shift(&mut a.value, f);
            }
        }
        ExprKind::Pipe { base, op } => {
            shift(base, f);
            op.span = f(op.span);
            for a in &mut op.args {
                a.span = f(a.span);
                shift(&mut a.value, f);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            shift(lhs, f);
            shift(rhs, f);
        }
        ExprKind::Neg(x) | ExprKind::Not(x) => shift(x, f),
        ExprKind::Num { .. }
        | ExprKind::Clock(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Ident(_) => {}
    }
}
