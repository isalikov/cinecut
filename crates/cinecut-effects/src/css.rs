//! The CSS of `style` attributes and `<style>` elements, split the way `usvg` reads it, so that
//! what it would skip (at-rules, selectors it cannot match, unknown properties) is an error
//! with a position. Positions are bytes of the SVG text.

use crate::draw::Fault;

/// `name: value` with the bytes where both start.
#[derive(Debug, Clone)]
pub(crate) struct Decl<'a> {
    pub name: &'a str,
    pub value: &'a str,
    pub at: usize,
    pub value_at: usize,
}

/// One rule of a style sheet.
#[derive(Debug, Clone)]
pub(crate) struct Rule<'a> {
    /// Each selector of the rule, trimmed, with its byte.
    pub selectors: Vec<(&'a str, usize)>,
    pub decls: Vec<Decl<'a>>,
}

/// Splits `a: b; c: d` (`base`: the byte of `text` in the SVG). `!important` is cut off.
pub(crate) fn declarations(text: &str, base: usize) -> Result<Vec<Decl<'_>>, Fault> {
    let mut out = Vec::new();
    for (start, part) in split_top(text, b';') {
        let trimmed = part.trim();
        if trimmed.is_empty() || trimmed.starts_with("/*") && trimmed.ends_with("*/") {
            continue;
        }
        let lead = part.len() - part.trim_start().len();
        let at = base + start + lead;
        let Some(colon) = trimmed.find(':') else {
            return Err(Fault::at(
                at,
                format!("\"{trimmed}\" is not a CSS declaration: write name: value"),
            ));
        };
        let name = trimmed[..colon].trim();
        let raw = &trimmed[colon + 1..];
        let value_lead = raw.len() - raw.trim_start().len();
        let mut value = raw.trim();
        if let Some(v) = value.strip_suffix("!important") {
            value = v.trim_end();
        }
        out.push(Decl {
            name,
            value,
            at,
            value_at: at + colon + 1 + value_lead,
        });
    }
    Ok(out)
}

/// Functions inside functions in a CSS value (`rgba(…)` in `drop-shadow(… rgba(…))`), as byte
/// ranges of `value`, each with its name. Quoted text is skipped.
pub(crate) fn nested_functions(value: &str) -> Vec<(usize, usize)> {
    let b = value.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut quote = None;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'(' if depth > 0 => {
                let mut start = i;
                while start > 0
                    && (b[start - 1].is_ascii_alphanumeric() || matches!(b[start - 1], b'-' | b'_'))
                {
                    start -= 1;
                }
                let mut open = 0usize;
                let mut end = b.len();
                for (j, &x) in b.iter().enumerate().skip(i) {
                    match x {
                        b'(' => open += 1,
                        b')' => {
                            open -= 1;
                            if open == 0 {
                                end = j + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                out.push((start, end));
                i = end;
                continue;
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    out
}

/// The rules of a `<style>` element. At-rules and selectors the renderer would skip are errors.
pub(crate) fn sheet(text: &str, base: usize) -> Result<Vec<Rule<'_>>, Fault> {
    let bytes = text.as_bytes();
    let mut rules = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if text[i..].starts_with("/*") {
            i = text[i + 2..]
                .find("*/")
                .map_or(bytes.len(), |e| i + 2 + e + 2);
            continue;
        }
        if text[i..].starts_with("<!--") || text[i..].starts_with("-->") {
            i += if c == b'<' { 4 } else { 3 };
            continue;
        }
        if c == b'@' {
            let word: String = text[i..]
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '{' && *c != ';')
                .collect();
            return Err(Fault::at(
                base + i,
                format!(
                    "{word} rules are not applied in drawings (no @media, @import, @font-face, \
                     @keyframes); write the styles themselves, fonts come in as parameters"
                ),
            ));
        }
        let Some(open) = text[i..].find('{').map(|o| i + o) else {
            return Err(Fault::at(
                base + i,
                "a style rule without { … }".to_string(),
            ));
        };
        let Some(close) = text[open..].find('}').map(|o| open + o) else {
            return Err(Fault::at(
                base + open,
                "a style rule without its closing }".to_string(),
            ));
        };
        let mut selectors = Vec::new();
        for (start, sel) in split_top(&text[i..open], b',') {
            let lead = sel.len() - sel.trim_start().len();
            selector(sel, base + i + start)?;
            selectors.push((sel.trim(), base + i + start + lead));
        }
        rules.push(Rule {
            selectors,
            decls: declarations(&text[open + 1..close], base + open + 1)?,
        });
        i = close + 1;
    }
    Ok(rules)
}

/// Checks one selector against what `usvg` matches: type, `*`, class, id and attribute
/// selectors, `:first-child`, and the combinators space, `>` and `+`.
fn selector(sel: &str, at: usize) -> Result<(), Fault> {
    let lead = sel.len() - sel.trim_start().len();
    let s = sel.trim();
    let at = at + lead;
    if s.is_empty() {
        return Err(Fault::at(at, "an empty selector".to_string()));
    }
    for token in simplecss::SelectorTokenizer::from(s) {
        match token {
            Ok(simplecss::SelectorToken::PseudoClass(p)) if p != "first-child" => {
                return Err(Fault::at(
                    at,
                    format!(
                        "the selector \"{s}\" never matches in a drawing: :{p} needs a viewer or \
                         a page (only :first-child works); use a class"
                    ),
                ));
            }
            Ok(simplecss::SelectorToken::LangPseudoClass(_)) => {
                return Err(Fault::at(
                    at,
                    format!("the selector \"{s}\" never matches: :lang() is not evaluated"),
                ));
            }
            Ok(simplecss::SelectorToken::TypeSelector(t)) if crate::names::element(t).is_none() => {
                let hint = crate::names::did_you_mean(t, crate::names::ELEMENTS)
                    .map(|n| format!(" (did you mean {n}?)"))
                    .unwrap_or_default();
                return Err(Fault::at(
                    at,
                    format!("the selector \"{s}\" names no element a drawing has: {t}{hint}"),
                ));
            }
            Ok(_) => {}
            Err(e) => {
                return Err(Fault::at(
                    at,
                    format!(
                        "the selector \"{s}\" cannot be read by the renderer ({e}); it knows \
                         type, class, id and [attribute] selectors, :first-child, and the \
                         combinators space, > and +"
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Parts of `text` between `sep` outside quotes, parentheses and comments, with their starts.
fn split_top(text: &str, sep: u8) -> Vec<(usize, &str)> {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let (mut depth, mut quote, mut start, mut i) = (0i32, 0u8, 0usize, 0usize);
    while i < bytes.len() {
        let c = bytes[i];
        if quote != 0 {
            if c == b'\\' {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = text[i + 2..]
                .find("*/")
                .map_or(bytes.len(), |e| i + 2 + e + 1);
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'(' {
            depth += 1;
        } else if c == b')' {
            depth -= 1;
        } else if c == sep && depth <= 0 {
            parts.push((start, &text[start..i]));
            start = i + 1;
        }
        i += 1;
    }
    parts.push((start, &text[start.min(text.len())..]));
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_inside_functions_are_found() {
        let v = "drop-shadow(4px 4px 6px rgba(0,0,0,.5)) blur(2px)";
        assert_eq!(nested_functions(v), vec![(24, 38)]);
        assert_eq!(&v[24..38], "rgba(0,0,0,.5)");
        assert!(nested_functions("rgba(0,0,0,.5)").is_empty());
        assert!(nested_functions("url(#a) blur(1px)").is_empty());
        assert!(nested_functions("a('(b(c)') x").is_empty(), "quoted");
        assert_eq!(nested_functions("a(b(c(d)) e(f))"), vec![(2, 9), (10, 14)]);
        assert_eq!(nested_functions("a(b(c"), vec![(2, 5)], "unclosed");
    }

    #[test]
    fn declarations_keep_their_positions() {
        let d = declarations(" fill: red ; stroke:url(\"#a;b\") !important;", 10).unwrap();
        assert_eq!(d.len(), 2);
        assert_eq!(
            (d[0].name, d[0].value, d[0].at, d[0].value_at),
            ("fill", "red", 11, 17)
        );
        assert_eq!(d[1].value, "url(\"#a;b\")");
        let e = declarations("fill red", 0).unwrap_err();
        assert!(e.message.contains("not a CSS declaration"), "{}", e.message);
    }

    #[test]
    fn rules_that_the_renderer_skips_are_errors() {
        let ok = sheet(
            ".a, rect > circle + g:first-child, [x=\"1\"] { fill: red }",
            0,
        )
        .unwrap();
        assert_eq!(ok.len(), 1);
        for (css, part) in [
            ("@media all { rect { fill: red } }", "@media rules"),
            ("rect:hover { fill: red }", ":hover needs a viewer"),
            ("g ~ rect { fill: red }", "cannot be read"),
            ("rec { fill: red }", "did you mean rect?"),
            ("rect { fill: red", "closing }"),
        ] {
            let e = sheet(css, 0).unwrap_err();
            assert!(e.message.contains(part), "{css}: {}", e.message);
        }
    }
}
