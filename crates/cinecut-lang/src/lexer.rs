//! Tokenizer for Cine-Pipe.
//!
//! Newlines terminate statements except inside `(...)`/`[...]` and before a line that
//! starts with `|` (pipe continuation). `#` starts a comment.

use crate::ast::Span;
use crate::error::LangError;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    /// Numeric literal with an optional attached unit suffix (`12.4s`, `500ms`, `30f`, `-6db`).
    Num {
        text: String,
        unit: Option<String>,
    },
    /// `MM:SS(.fff)` or `HH:MM:SS(.fff)` clock literal.
    Clock(String),
    Str(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Eq,
    Pipe,
    Plus,
    Minus,
    Star,
    Slash,
    Newline,
    Eof,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(s) => format!("name '{s}'"),
            Tok::Num { text, unit } => format!("number '{text}{}'", unit.as_deref().unwrap_or("")),
            Tok::Clock(s) => format!("clock '{s}'"),
            Tok::Str(_) => "string".into(),
            Tok::LParen => "'('".into(),
            Tok::RParen => "')'".into(),
            Tok::LBracket => "'['".into(),
            Tok::RBracket => "']'".into(),
            Tok::Comma => "','".into(),
            Tok::Eq => "'='".into(),
            Tok::Pipe => "'|'".into(),
            Tok::Plus => "'+'".into(),
            Tok::Minus => "'-'".into(),
            Tok::Star => "'*'".into(),
            Tok::Slash => "'/'".into(),
            Tok::Newline => "end of line".into(),
            Tok::Eof => "end of script".into(),
        }
    }
}

pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_STRING: usize = 4096;

pub fn tokenize(src: &str) -> Result<Vec<(Tok, Span)>, LangError> {
    if src.len() > MAX_SOURCE_BYTES {
        return Err(LangError::new(
            Span::new(1, 1),
            format!(
                "script is {} bytes; the limit is {MAX_SOURCE_BYTES}",
                src.len()
            ),
        ));
    }
    let chars: Vec<char> = src.chars().collect();
    let mut out: Vec<(Tok, Span)> = Vec::new();
    let mut i = 0usize;
    let mut line = 1u32;
    let mut col = 1u32;
    let mut depth: i32 = 0;

    macro_rules! advance {
        () => {{
            if chars[i] == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
            i += 1;
        }};
    }

    while i < chars.len() {
        let c = chars[i];
        let span = Span::new(line, col);
        match c {
            ' ' | '\t' | '\r' => advance!(),
            '#' => {
                while i < chars.len() && chars[i] != '\n' {
                    advance!();
                }
            }
            '\n' => {
                advance!();
                if depth > 0 {
                    continue;
                }
                // Pipe continuation: next non-blank, non-comment line starts with '|'.
                let mut j = i;
                loop {
                    while j < chars.len() && matches!(chars[j], ' ' | '\t' | '\r' | '\n') {
                        j += 1;
                    }
                    if j < chars.len() && chars[j] == '#' {
                        while j < chars.len() && chars[j] != '\n' {
                            j += 1;
                        }
                        continue;
                    }
                    break;
                }
                if j < chars.len() && chars[j] == '|' {
                    continue;
                }
                if !matches!(out.last(), Some((Tok::Newline, _)) | None) {
                    out.push((Tok::Newline, span));
                }
            }
            '(' => {
                depth += 1;
                out.push((Tok::LParen, span));
                advance!();
            }
            ')' => {
                depth -= 1;
                out.push((Tok::RParen, span));
                advance!();
            }
            '[' => {
                depth += 1;
                out.push((Tok::LBracket, span));
                advance!();
            }
            ']' => {
                depth -= 1;
                out.push((Tok::RBracket, span));
                advance!();
            }
            ',' => {
                out.push((Tok::Comma, span));
                advance!();
            }
            '=' => {
                if chars.get(i + 1) == Some(&'=') {
                    return Err(LangError::new(
                        span,
                        "'==' is not supported (Cine-Pipe has no comparisons)",
                    ));
                }
                out.push((Tok::Eq, span));
                advance!();
            }
            '|' => {
                out.push((Tok::Pipe, span));
                advance!();
            }
            '+' => {
                out.push((Tok::Plus, span));
                advance!();
            }
            '-' => {
                out.push((Tok::Minus, span));
                advance!();
            }
            '*' => {
                out.push((Tok::Star, span));
                advance!();
            }
            '/' => {
                if chars.get(i + 1) == Some(&'/') {
                    return Err(LangError::new(
                        span,
                        "'//' is not a comment in Cine-Pipe; use '#'",
                    ));
                }
                out.push((Tok::Slash, span));
                advance!();
            }
            '"' | '\'' => {
                let quote = c;
                advance!();
                let mut s = String::new();
                loop {
                    if i >= chars.len() || chars[i] == '\n' {
                        return Err(LangError::new(span, "unterminated string"));
                    }
                    let ch = chars[i];
                    if ch == quote {
                        advance!();
                        break;
                    }
                    if ch == '\\' {
                        advance!();
                        if i >= chars.len() {
                            return Err(LangError::new(span, "unterminated string"));
                        }
                        let esc = chars[i];
                        s.push(match esc {
                            'n' => '\n',
                            't' => '\t',
                            '\\' => '\\',
                            '"' => '"',
                            '\'' => '\'',
                            other => {
                                return Err(LangError::new(
                                    Span::new(line, col),
                                    format!("unknown escape '\\{other}'"),
                                ));
                            }
                        });
                        advance!();
                        continue;
                    }
                    s.push(ch);
                    advance!();
                    if s.len() > MAX_STRING {
                        return Err(LangError::new(
                            span,
                            format!("string longer than {MAX_STRING} bytes"),
                        ));
                    }
                }
                out.push((Tok::Str(s), span));
            }
            c if c.is_ascii_digit()
                || (c == '.' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit())) =>
            {
                let mut text = String::new();
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    text.push(chars[i]);
                    advance!();
                }
                // Clock literal: 01:15.500 or 1:02:03
                if i < chars.len()
                    && chars[i] == ':'
                    && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit())
                {
                    while i < chars.len()
                        && (chars[i].is_ascii_digit() || chars[i] == '.' || chars[i] == ':')
                    {
                        text.push(chars[i]);
                        advance!();
                    }
                    out.push((Tok::Clock(text), span));
                    continue;
                }
                if text.matches('.').count() > 1 {
                    return Err(LangError::new(span, format!("invalid number '{text}'")));
                }
                let mut unit = String::new();
                while i < chars.len() && (chars[i].is_ascii_alphabetic() || chars[i] == '%') {
                    unit.push(chars[i].to_ascii_lowercase());
                    advance!();
                }
                out.push((
                    Tok::Num {
                        text,
                        unit: (!unit.is_empty()).then_some(unit),
                    },
                    span,
                ));
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut s = String::new();
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    s.push(chars[i]);
                    advance!();
                }
                out.push((Tok::Ident(s), span));
            }
            other => {
                return Err(LangError::new(
                    span,
                    format!("unexpected character '{other}'"),
                ));
            }
        }
        if depth < 0 {
            return Err(LangError::new(span, "unbalanced closing bracket"));
        }
    }
    if depth > 0 {
        return Err(LangError::new(
            Span::new(line, col),
            "unclosed '(' or '[' at end of script",
        ));
    }
    if !matches!(out.last(), Some((Tok::Newline, _)) | None) {
        out.push((Tok::Newline, Span::new(line, col)));
    }
    out.push((Tok::Eof, Span::new(line, col)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<Tok> {
        tokenize(src).unwrap().into_iter().map(|t| t.0).collect()
    }

    #[test]
    fn numbers_units_clocks() {
        assert_eq!(
            kinds("12.4s 500ms 30f -6dB 01:15.5"),
            vec![
                Tok::Num {
                    text: "12.4".into(),
                    unit: Some("s".into())
                },
                Tok::Num {
                    text: "500".into(),
                    unit: Some("ms".into())
                },
                Tok::Num {
                    text: "30".into(),
                    unit: Some("f".into())
                },
                Tok::Minus,
                Tok::Num {
                    text: "6".into(),
                    unit: Some("db".into())
                },
                Tok::Clock("01:15.5".into()),
                Tok::Newline,
                Tok::Eof
            ]
        );
    }

    #[test]
    fn pipe_continuation_and_brackets_join_lines() {
        let t = kinds("a = b\n  # note\n  | trim(1s,\n 2s)\nc = d\n");
        let newlines = t.iter().filter(|x| **x == Tok::Newline).count();
        assert_eq!(newlines, 2, "{t:?}");
    }

    #[test]
    fn errors_have_positions() {
        let e = tokenize("a = 1\nb = \"open").unwrap_err();
        assert_eq!((e.span.line, e.span.col), (2, 5));
        assert!(
            tokenize("x = (1, 2")
                .unwrap_err()
                .message
                .contains("unclosed")
        );
        assert!(
            tokenize("x = 1 // c")
                .unwrap_err()
                .message
                .contains("use '#'")
        );
        assert!(
            tokenize("x = $")
                .unwrap_err()
                .message
                .contains("unexpected character")
        );
    }
}
