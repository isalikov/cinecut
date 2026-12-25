//! Where the bytes of a text stand in the source it was read from: the text of a string
//! literal (also after escapes), of a drawing file, or of the braces in a template.

use crate::ast::Span;

/// Places of a text in its source, by byte of the text. Between two marks the text stands in
/// the source as it is, so a place is found by walking from the mark before it.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct TextMap {
    marks: Vec<(usize, Span)>,
}

impl TextMap {
    /// Walks from a mark at most this far in a long line.
    const STEP: usize = 256;

    /// A text that begins at `start` and stands in the source as it is.
    pub(crate) fn plain(text: &str, start: Span) -> TextMap {
        let mut map = TextMap {
            marks: vec![(0, start)],
        };
        let mut at = start;
        let mut last = 0;
        for (i, c) in text.char_indices() {
            if i - last >= Self::STEP {
                map.marks.push((i, at));
                last = i;
            }
            at = after(at, c);
            if c == '\n' {
                map.marks.push((i + 1, at));
                last = i + 1;
            }
        }
        map
    }

    /// The place of byte `byte` of `text`, the text this map was made for.
    pub(crate) fn span(&self, text: &str, byte: usize) -> Span {
        let i = self.marks.partition_point(|m| m.0 <= byte);
        let Some(&(from, at)) = i.checked_sub(1).and_then(|i| self.marks.get(i)) else {
            return Span::new(1, 1);
        };
        text.get(from..)
            .unwrap_or("")
            .char_indices()
            .take_while(|(k, _)| from + k < byte)
            .fold(at, |at, (_, c)| after(at, c))
    }
}

/// The place after the character `c` that stands at `at`.
fn after(at: Span, c: char) -> Span {
    if c == '\n' {
        Span::new(at.line + 1, 1)
    } else {
        Span::new(at.line, at.col + 1)
    }
}

/// The byte of `src` at the place `at` (its end when there is no such place).
pub(crate) fn byte_at(src: &str, at: Span) -> usize {
    let line: usize = src
        .split_inclusive('\n')
        .take(at.line.saturating_sub(1) as usize)
        .map(str::len)
        .sum();
    let rest = src.get(line..).unwrap_or("");
    line + rest
        .chars()
        .take(at.col.saturating_sub(1) as usize)
        .map(char::len_utf8)
        .sum::<usize>()
}

/// Where the characters of the string literal that starts at `at` in `src` stand. The literal
/// was read by the lexer before, so it is well formed; `text` is what it read.
pub(crate) fn literal_map(src: &str, at: Span, text: &str) -> TextMap {
    let byte = byte_at(src, at);
    let rest = src.get(byte..).unwrap_or("");
    if rest.starts_with("\"\"\"") {
        return TextMap::plain(text, Span::new(at.line, at.col + 3));
    }
    // A quoted string has no newlines; a mark after every escape keeps the columns right.
    let mut map = TextMap {
        marks: vec![(0, Span::new(at.line, at.col + 1))],
    };
    let mut col = at.col + 1;
    let mut out = 0usize;
    let mut chars = rest.chars().skip(1);
    while let Some(c) = chars.next() {
        if out >= text.len() {
            break;
        }
        if c == '\\' {
            let Some(e) = chars.next() else { break };
            out += match e {
                'n' | 't' => 1,
                other => other.len_utf8(),
            };
            col += 2;
            map.marks.push((out, Span::new(at.line, col)));
        } else {
            out += c.len_utf8();
            col += 1;
            if out % TextMap::STEP < c.len_utf8() {
                map.marks.push((out, Span::new(at.line, col)));
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_and_escapes() {
        let text = "ab\ncd";
        let m = TextMap::plain(text, Span::new(3, 5));
        assert_eq!(m.span(text, 0), Span::new(3, 5));
        assert_eq!(m.span(text, 1), Span::new(3, 6));
        assert_eq!(m.span(text, 3), Span::new(4, 1));
        assert_eq!(m.span(text, 4), Span::new(4, 2));

        let src = "x = \"a\\\"b{c}\"";
        let text = "a\"b{c}";
        let m = literal_map(src, Span::new(1, 5), text);
        // `{` is byte 3 of the text and column 10 of the line, after the escape `\"`.
        assert_eq!(m.span(text, 3), Span::new(1, 10));
        assert_eq!(m.span(text, 0), Span::new(1, 6));

        let src = "y = 1\n  \"\"\"<a>\n{b}\"\"\"";
        let text = "<a>\n{b}";
        let m = literal_map(src, Span::new(2, 3), text);
        assert_eq!(m.span(text, 0), Span::new(2, 6));
        assert_eq!(m.span(text, 4), Span::new(3, 1));
        assert_eq!(byte_at(src, Span::new(2, 3)), 8);
    }
}
