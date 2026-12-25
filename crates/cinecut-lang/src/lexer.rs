//! Tokenizer for Cine-Pipe.
//!
//! Newlines terminate statements except inside `(...)`/`[...]` and before a line that
//! starts with `|` (pipe continuation). `#` starts a comment. A text in `"""` keeps its
//! newlines and has no escapes.

use crate::ast::Span;
use crate::error::LangError;
use std::ops::Range;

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
    LBrace,
    RBrace,
    Comma,
    Colon,
    Eq,
    Pipe,
    Plus,
    Minus,
    Star,
    Slash,
    /// `<`, `<=`, `>`, `>=`, `==`, `!=` (used only inside effects).
    Lt,
    Le,
    Gt,
    Ge,
    EqEq,
    Ne,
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
            Tok::LBrace => "'{'".into(),
            Tok::RBrace => "'}'".into(),
            Tok::Comma => "','".into(),
            Tok::Colon => "':'".into(),
            Tok::Eq => "'='".into(),
            Tok::Pipe => "'|'".into(),
            Tok::Plus => "'+'".into(),
            Tok::Minus => "'-'".into(),
            Tok::Star => "'*'".into(),
            Tok::Slash => "'/'".into(),
            Tok::Lt => "'<'".into(),
            Tok::Le => "'<='".into(),
            Tok::Gt => "'>'".into(),
            Tok::Ge => "'>='".into(),
            Tok::EqEq => "'=='".into(),
            Tok::Ne => "'!='".into(),
            Tok::Newline => "end of line".into(),
            Tok::Eof => "end of script".into(),
        }
    }
}

/// A token, where it starts, and the bytes of the source it was read from.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
    pub bytes: Range<usize>,
}

pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_STRING: usize = 4096;
/// The longest text in `"""`.
pub const MAX_LONG_STRING: usize = 64 * 1024;

pub fn tokenize(src: &str) -> Result<Vec<Token>, LangError> {
    let mut out = Vec::new();
    lex(src, &mut out)?;
    Ok(out)
}

/// The tokens before the first lexical error, ended by `Eof` at the error, and the error: the
/// parser looks at them to report whichever error comes first.
pub(crate) fn tokenize_prefix(src: &str) -> (Vec<Token>, Option<LangError>) {
    let mut out = Vec::new();
    match lex(src, &mut out) {
        Ok(()) => (out, None),
        Err(e) => {
            let at = out.last().map_or(0, |t| t.bytes.end);
            out.push(Token {
                tok: Tok::Eof,
                span: e.span,
                bytes: at..at,
            });
            (out, Some(e))
        }
    }
}

fn lex(src: &str, out: &mut Vec<Token>) -> Result<(), LangError> {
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
    let mut i = 0usize;
    let mut byte = 0usize;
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
            byte += chars[i].len_utf8();
            i += 1;
        }};
    }
    // A token of `$n` characters from here.
    macro_rules! single {
        ($tok:expr, $n:expr) => {{
            let (span, from) = (Span::new(line, col), byte);
            for _ in 0..$n {
                advance!();
            }
            out.push(Token {
                tok: $tok,
                span,
                bytes: from..byte,
            });
        }};
    }

    while i < chars.len() {
        let c = chars[i];
        let span = Span::new(line, col);
        let from = byte;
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
                if !matches!(
                    out.last(),
                    Some(Token {
                        tok: Tok::Newline,
                        ..
                    }) | None
                ) {
                    out.push(Token {
                        tok: Tok::Newline,
                        span,
                        bytes: from..from + 1,
                    });
                }
            }
            '(' => {
                depth += 1;
                single!(Tok::LParen, 1);
            }
            ')' => {
                depth -= 1;
                single!(Tok::RParen, 1);
            }
            '[' => {
                depth += 1;
                single!(Tok::LBracket, 1);
            }
            ']' => {
                depth -= 1;
                single!(Tok::RBracket, 1);
            }
            // Braces hold the lines of an effect: newlines inside them still end statements.
            '{' => single!(Tok::LBrace, 1),
            '}' => single!(Tok::RBrace, 1),
            ',' => single!(Tok::Comma, 1),
            ':' => single!(Tok::Colon, 1),
            '=' if chars.get(i + 1) == Some(&'=') => single!(Tok::EqEq, 2),
            '=' => single!(Tok::Eq, 1),
            '<' if chars.get(i + 1) == Some(&'=') => single!(Tok::Le, 2),
            '<' => single!(Tok::Lt, 1),
            '>' if chars.get(i + 1) == Some(&'=') => single!(Tok::Ge, 2),
            '>' => single!(Tok::Gt, 1),
            '!' if chars.get(i + 1) == Some(&'=') => single!(Tok::Ne, 2),
            '!' => {
                return Err(LangError::new(
                    span,
                    "unexpected character '!' (inside effects, write not x)",
                ));
            }
            '%' => {
                return Err(LangError::new(
                    span,
                    "'%' is not an operator: 10% is the number 0.1; for a remainder use mod(a, b)",
                ));
            }
            '|' => single!(Tok::Pipe, 1),
            '+' => single!(Tok::Plus, 1),
            '-' => single!(Tok::Minus, 1),
            '*' => single!(Tok::Star, 1),
            '/' => {
                if chars.get(i + 1) == Some(&'/') {
                    return Err(LangError::new(
                        span,
                        "'//' is not a comment in Cine-Pipe; use '#'",
                    ));
                }
                single!(Tok::Slash, 1);
            }
            '"' if chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"') => {
                for _ in 0..3 {
                    advance!();
                }
                let start = i;
                // The text ends at the first `"""`; quotes right before it belong to the text.
                let mut end = None;
                let mut k = i;
                while k + 2 < chars.len() {
                    if chars[k] == '"' && chars[k + 1] == '"' && chars[k + 2] == '"' {
                        let mut e = k;
                        while chars.get(e + 3) == Some(&'"') {
                            e += 1;
                        }
                        end = Some(e);
                        break;
                    }
                    k += 1;
                }
                let Some(end) = end else {
                    return Err(LangError::new(
                        span,
                        "unterminated string: \"\"\" without a closing \"\"\"",
                    ));
                };
                let text: String = chars[start..end].iter().collect();
                if text.len() > MAX_LONG_STRING {
                    return Err(LangError::new(
                        span,
                        format!("string longer than {MAX_LONG_STRING} bytes"),
                    ));
                }
                while i < end + 3 {
                    advance!();
                }
                out.push(Token {
                    tok: Tok::Str(text),
                    span,
                    bytes: from..byte,
                });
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
                            format!(
                                "string longer than {MAX_STRING} bytes (\"\"\"...\"\"\" holds up to {MAX_LONG_STRING})"
                            ),
                        ));
                    }
                }
                out.push(Token {
                    tok: Tok::Str(s),
                    span,
                    bytes: from..byte,
                });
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
                    out.push(Token {
                        tok: Tok::Clock(text),
                        span,
                        bytes: from..byte,
                    });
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
                out.push(Token {
                    tok: Tok::Num {
                        text,
                        unit: (!unit.is_empty()).then_some(unit),
                    },
                    span,
                    bytes: from..byte,
                });
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut s = String::new();
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    s.push(chars[i]);
                    advance!();
                }
                out.push(Token {
                    tok: Tok::Ident(s),
                    span,
                    bytes: from..byte,
                });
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
    let end = Span::new(line, col);
    if !matches!(
        out.last(),
        Some(Token {
            tok: Tok::Newline,
            ..
        }) | None
    ) {
        out.push(Token {
            tok: Tok::Newline,
            span: end,
            bytes: byte..byte,
        });
    }
    out.push(Token {
        tok: Tok::Eof,
        span: end,
        bytes: byte..byte,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<Tok> {
        tokenize(src).unwrap().into_iter().map(|t| t.tok).collect()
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
