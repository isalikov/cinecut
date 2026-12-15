use crate::ast::Span;
use std::fmt;

/// A parse or evaluation error with a source location.
#[derive(Debug, Clone, PartialEq)]
pub struct LangError {
    pub span: Span,
    pub message: String,
}

impl LangError {
    pub fn new(span: Span, message: impl Into<String>) -> LangError {
        LangError {
            span,
            message: message.into(),
        }
    }

    /// `line 3:12: message` followed by the source line and a caret.
    pub fn render(&self, src: &str) -> String {
        let mut s = format!(
            "line {}:{}: {}",
            self.span.line, self.span.col, self.message
        );
        if let Some(text) = src.lines().nth(self.span.line.saturating_sub(1) as usize) {
            let shown: String = text.chars().take(160).collect();
            s.push_str(&format!(
                "\n  {shown}\n  {}^",
                " ".repeat(self.span.col.saturating_sub(1) as usize)
            ));
        }
        s
    }
}

impl fmt::Display for LangError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "line {}:{}: {}",
            self.span.line, self.span.col, self.message
        )
    }
}

impl std::error::Error for LangError {}

/// Levenshtein distance for "did you mean" hints.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// ` (did you mean 'x'?)` when a close candidate exists.
pub fn suggest<'a>(word: &str, candidates: impl IntoIterator<Item = &'a str>) -> String {
    let best = candidates
        .into_iter()
        .map(|c| (edit_distance(&word.to_lowercase(), &c.to_lowercase()), c))
        .min();
    match best {
        Some((d, c)) if d <= 2.max(word.len() / 3) && d > 0 => format!(" (did you mean '{c}'?)"),
        _ => String::new(),
    }
}
