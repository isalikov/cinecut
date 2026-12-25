//! Cinecut's own check of an SVG document, before `usvg` sees it. `usvg` drops what it does not
//! understand without a word (unknown elements, misspelt attributes, references to nothing,
//! selectors it cannot match); here each of these is an error with the byte it is about. It also
//! bounds what the parser and the renderer will do: nodes, nesting (the renderer recurses once
//! per level, and running out of stack ends the process), what `<use>` and references expand
//! to, and the length of texts.

use crate::css;
use crate::draw::Fault;
use crate::library::{INTER, Library};
use crate::limits;
use crate::names::{self, Attr, Elem, Value};
use resvg::usvg::roxmltree::{self, Document, Node, NodeId};
use std::collections::HashMap;
use std::str::FromStr;

pub(crate) const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// What the rest of the drawing needs to know about the document.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pre {
    /// How the root's viewBox is fitted into the frame.
    pub aspect: svgtypes::AspectRatio,
    /// The root has a viewBox; without one its units are the frame's pixels (`0 0 w h`).
    pub view_box: bool,
}

/// A change to the SVG text before the renderer reads it: bytes `start..end` become `text`.
/// Only for what the renderer's CSS reader would cut short and that has an exact equivalent
/// (a colour function inside a filter function becomes `#rrggbbaa`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rewrite {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// The SVG text with `rewrites` (sorted, not overlapping) applied.
pub(crate) fn rewritten(svg: &str, rewrites: &[Rewrite]) -> String {
    let mut out = String::with_capacity(svg.len());
    let mut at = 0;
    for r in rewrites {
        out.push_str(&svg[at..r.start]);
        out.push_str(&r.text);
        at = r.end;
    }
    out.push_str(&svg[at..]);
    out
}

/// Parses the XML: no DTD (and so no entity definitions), a bounded number of nodes.
pub(crate) fn parse(svg: &str) -> Result<Document<'_>, Fault> {
    if svg.len() > limits::SVG_BYTES {
        return Err(Fault::new(format!(
            "the SVG of this frame has {} KiB; a frame may have at most {} KiB",
            svg.len() / 1024,
            limits::SVG_BYTES / 1024
        )));
    }
    if svg.trim().is_empty() {
        return Err(Fault::new(
            "the drawing is empty: it needs an <svg> element".to_string(),
        ));
    }
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: limits::XML_NODES as u32,
        ..roxmltree::ParsingOptions::default()
    };
    Document::parse_with_options(svg, options).map_err(|e| xml_error(svg, &e))
}

fn xml_error(svg: &str, e: &roxmltree::Error) -> Fault {
    use roxmltree::Error as E;
    let pos = e.pos();
    let at = byte_of(svg, pos.row, pos.col);
    let message = match e {
        E::DtdDetected => {
            "<!DOCTYPE> and entity definitions are not accepted in drawings; write the values \
             themselves"
                .to_string()
        }
        E::NodesLimitReached => format!(
            "the SVG has more than {} XML nodes; use fewer elements",
            limits::XML_NODES
        ),
        E::UnknownEntityReference(name, _) => format!(
            "&{name}; is not defined: drawings know only &amp; &lt; &gt; &quot; &apos; and \
             numeric references like &#160;"
        ),
        E::UnknownNamespace(prefix, _) if prefix == "xlink" => {
            "the prefix xlink: is not declared: write href=\"#id\", or declare \
             xmlns:xlink=\"http://www.w3.org/1999/xlink\" on <svg>"
                .to_string()
        }
        E::UnknownNamespace(prefix, _) => {
            format!("the prefix {prefix}: is not declared, and other namespaces are not drawn")
        }
        E::NoRootNode | E::UnexpectedEndOfStream => "the drawing has no <svg> element".to_string(),
        other => format!("the SVG is not well-formed XML: {other}"),
    };
    let byte = (pos.row > 0).then_some(at);
    Fault { byte, message }
}

/// The byte of a 1-based row and column (in characters).
fn byte_of(text: &str, row: u32, col: u32) -> usize {
    let mut start = 0;
    for _ in 1..row.max(1) {
        match text[start..].find('\n') {
            Some(i) => start += i + 1,
            None => break,
        }
    }
    text[start..]
        .char_indices()
        .nth(col.saturating_sub(1) as usize)
        .map_or(text.len(), |(i, _)| start + i)
}

/// The kinds of things a reference may point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    /// `fill`, `stroke`: a gradient or a pattern.
    Paint,
    ClipPath,
    Mask,
    Filter,
    Marker,
    /// `<use>`: something drawable.
    Drawable,
    /// `<textPath>`: a path.
    Path,
    /// `href` of a gradient: a gradient.
    Gradient,
    Pattern,
    /// `<feImage>`: an element of the drawing.
    Element,
}

impl Want {
    fn accepts(self, name: &str) -> bool {
        match self {
            Want::Paint => matches!(name, "linearGradient" | "radialGradient" | "pattern"),
            Want::ClipPath => name == "clipPath",
            Want::Mask => name == "mask",
            Want::Filter => name == "filter",
            Want::Marker => name == "marker",
            Want::Drawable => {
                matches!(
                    names::element(name),
                    Some(Elem::Container | Elem::Use | Elem::Shape | Elem::Image | Elem::Text)
                ) && !matches!(name, "mask" | "pattern" | "marker")
            }
            Want::Path => name == "path",
            Want::Gradient => matches!(name, "linearGradient" | "radialGradient"),
            Want::Pattern => name == "pattern",
            Want::Element => matches!(
                names::element(name),
                Some(Elem::Container | Elem::Use | Elem::Shape | Elem::Image | Elem::Text)
            ),
        }
    }

    fn what(self) -> &'static str {
        match self {
            Want::Paint => "a <linearGradient>, <radialGradient> or <pattern>",
            Want::ClipPath => "a <clipPath>",
            Want::Mask => "a <mask>",
            Want::Filter => "a <filter>",
            Want::Marker => "a <marker>",
            Want::Drawable => "something drawn (g, symbol, svg, a shape, text, image or use)",
            Want::Path => "a <path>",
            Want::Gradient => "a gradient",
            Want::Pattern => "a <pattern>",
            Want::Element => "an element that is drawn",
        }
    }

    /// Whether the referenced content is drawn again where it is used (and so counts there).
    fn expands(self) -> bool {
        !matches!(self, Want::Path | Want::Gradient)
    }
}

/// A reference found in an attribute or a style.
struct Ref<'i> {
    from: Option<NodeId>,
    id: &'i str,
    want: Want,
    at: usize,
}

/// Size of a subtree after everything it refers to is expanded.
#[derive(Debug, Clone, Copy, Default)]
struct Stats {
    height: usize,
    elements: u64,
    chars: u64,
    /// Vertices where markers would be drawn.
    vertices: u64,
}

#[derive(Clone, Copy)]
enum Visit {
    Busy,
    Done(Stats),
}

struct Checker<'a, 'i> {
    lib: &'a Library,
    frame: (u32, u32),
    /// The SVG text.
    source: &'i str,
    rewrites: Vec<Rewrite>,
    ids: HashMap<&'a str, Node<'a, 'i>>,
    refs: Vec<Ref<'a>>,
    /// Characters of each `<text>`, and the vertices of each shape.
    chars: HashMap<NodeId, u64>,
    vertices: HashMap<NodeId, u64>,
    /// References that CSS rules add to the elements they match.
    css_refs: HashMap<NodeId, Vec<(&'a str, Want)>>,
}

/// Checks the document. `frame`: the project's frame, the drawing's units. Also returns the
/// changes the text needs before the renderer reads it, sorted.
pub(crate) fn check<'a, 'i>(
    doc: &'a Document<'i>,
    lib: &'a Library,
    frame: (u32, u32),
) -> Result<(Pre, Vec<Rewrite>), Fault> {
    let root = doc.root_element();
    if root.tag_name().name() != "svg" || !svg_namespace(root) {
        return Err(Fault::at(
            root.range().start,
            format!(
                "a drawing starts with <svg>, not <{}>",
                qualified(root.tag_name().namespace(), root.tag_name().name(), root)
            ),
        ));
    }
    let mut c = Checker {
        lib,
        frame,
        source: doc.input_text(),
        rewrites: Vec::new(),
        ids: HashMap::new(),
        refs: Vec::new(),
        chars: HashMap::new(),
        vertices: HashMap::new(),
        css_refs: HashMap::new(),
    };
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(a) = n.attribute_node("id")
            && let Some(first) = c.ids.insert(a.value(), n)
        {
            c.ids.insert(a.value(), first);
            return Err(Fault::at(
                a.range().start,
                format!(
                    "id \"{}\" is used twice; references would find only the first",
                    a.value()
                ),
            ));
        }
    }
    c.walk(root)?;
    c.style_sheets(doc)?;
    c.resolve()?;
    let mut memo = HashMap::new();
    let stats = c.expand(root, 1, &mut memo)?;
    if stats.elements > limits::ELEMENTS as u64 {
        return Err(Fault::new(format!(
            "the drawing expands to {} elements (counting what <use>, markers, patterns, masks \
             and clip paths repeat); at most {} are drawn",
            stats.elements,
            limits::ELEMENTS
        )));
    }
    if stats.chars > limits::ALL_TEXT_CHARS as u64 {
        return Err(Fault::new(format!(
            "the texts of the drawing have {} characters (counting repeats through <use>); at \
             most {} are drawn",
            stats.chars,
            limits::ALL_TEXT_CHARS
        )));
    }
    let pre = c.root_size(root)?;
    let mut rewrites = std::mem::take(&mut c.rewrites);
    rewrites.sort_by_key(|r| r.start);
    rewrites.dedup();
    Ok((pre, rewrites))
}

/// A colour as `#rrggbb`, or `#rrggbbaa` when it is not opaque: the same 8-bit values.
fn hex(c: svgtypes::Color) -> String {
    let mut s = format!("#{:02x}{:02x}{:02x}", c.red, c.green, c.blue);
    if c.alpha != 255 {
        s.push_str(&format!("{:02x}", c.alpha));
    }
    s
}

fn svg_namespace(n: Node) -> bool {
    matches!(n.tag_name().namespace(), None | Some(SVG_NS))
}

/// `inkscape:label` from a namespace and a local name.
fn qualified(ns: Option<&str>, name: &str, scope: Node) -> String {
    match ns.and_then(|ns| scope.lookup_prefix(ns)) {
        Some(prefix) if !prefix.is_empty() => format!("{prefix}:{name}"),
        _ => name.to_string(),
    }
}

/// What may be inside an element of this kind.
fn content(parent: Elem) -> &'static str {
    match parent {
        Elem::Container => "shapes, text, images, groups, use and definitions",
        Elem::Text => "text, <tspan> and <textPath>",
        Elem::Span | Elem::TextPath => "text and <tspan>",
        Elem::Gradient => "<stop> elements only",
        Elem::ClipPath => "shapes (not line), <text> and <use> only",
        Elem::Filter => "filter primitives (feGaussianBlur, feOffset, …) only",
        Elem::Transfer => "feFuncR, feFuncG, feFuncB and feFuncA only",
        Elem::Merge => "feMergeNode elements only",
        Elem::Lighting => "one light source (feDistantLight, fePointLight or feSpotLight)",
        _ => "no elements",
    }
}

fn allowed(parent: Elem, child: Elem, child_name: &str) -> bool {
    use Elem::*;
    if child == Ignored {
        return true;
    }
    match parent {
        Container => matches!(
            child,
            Container | Use | Shape | Image | Text | Gradient | ClipPath | Filter | Style
        ),
        Text => matches!(child, Span | TextPath),
        Span | TextPath => child == Span,
        Gradient => child == Stop,
        ClipPath => matches!(child, Shape | Text | Use) && child_name != "line",
        Filter => matches!(child, Primitive | Transfer | Merge | Lighting),
        Transfer => child == Func,
        Merge => child == MergeNode,
        Lighting => child == Light,
        _ => false,
    }
}

impl<'a, 'i> Checker<'a, 'i> {
    /// Every element, attribute and text node, without recursion.
    fn walk(&mut self, root: Node<'a, 'i>) -> Result<(), Fault> {
        let mut stack: Vec<(Node<'a, 'i>, usize, Option<Elem>)> = vec![(root, 1, None)];
        while let Some((node, depth, parent)) = stack.pop() {
            if depth > limits::DEPTH {
                return Err(Fault::at(
                    node.range().start,
                    format!(
                        "elements are nested more than {} deep here; flatten the groups",
                        limits::DEPTH
                    ),
                ));
            }
            let kind = self.element(node, parent)?;
            if kind == Elem::Ignored {
                continue;
            }
            self.attributes(node, kind)?;
            self.special(node, kind)?;
            for child in node.children().rev() {
                if child.is_element() {
                    stack.push((child, depth + 1, Some(kind)));
                } else if child.is_text() {
                    let text = child.text().unwrap_or("");
                    let takes_text =
                        matches!(kind, Elem::Text | Elem::Span | Elem::TextPath | Elem::Style);
                    if !takes_text && !text.trim().is_empty() {
                        let shown: String = text.trim().chars().take(40).collect();
                        return Err(Fault::at(
                            child.range().start + (text.len() - text.trim_start().len()),
                            format!(
                                "text outside <text> is not drawn: \"{shown}\" inside <{}>; put \
                                 it in a <text> element",
                                node.tag_name().name()
                            ),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// The kind of an element, or why it cannot be in a drawing.
    fn element(&self, node: Node<'a, 'i>, parent: Option<Elem>) -> Result<Elem, Fault> {
        let at = node.range().start;
        let name = node.tag_name().name();
        if !svg_namespace(node) {
            return Err(Fault::at(
                at,
                format!(
                    "<{}> is not SVG and is not drawn; remove it (an editor's \"plain SVG\" \
                     export has none of these)",
                    qualified(node.tag_name().namespace(), name, node)
                ),
            ));
        }
        let Some(kind) = names::element(name) else {
            let message = match names::refused_element(name) {
                Some(why) => format!("<{name}> is not drawn: {why}"),
                None => match names::did_you_mean(name, names::ELEMENTS) {
                    Some(n) if n.eq_ignore_ascii_case(name) => {
                        format!(
                            "<{name}> is not an SVG element: names are case-sensitive, write <{n}>"
                        )
                    }
                    Some(n) => format!("<{name}> is not an SVG element; did you mean <{n}>?"),
                    None => format!("<{name}> is not an SVG element that drawings use"),
                },
            };
            return Err(Fault::at(at, message));
        };
        if let Some(p) = parent
            && !allowed(p, kind, name)
        {
            let parent_name = node.parent_element().map_or("", |p| p.tag_name().name());
            return Err(Fault::at(
                at,
                format!(
                    "<{name}> inside <{parent_name}> is not drawn: <{parent_name}> holds {}",
                    content(p)
                ),
            ));
        }
        if parent.is_none() && kind != Elem::Container {
            return Err(Fault::at(at, "a drawing starts with <svg>".to_string()));
        }
        Ok(kind)
    }

    fn attributes(&mut self, node: Node<'a, 'i>, kind: Elem) -> Result<(), Fault> {
        let el = node.tag_name().name();
        for a in node.attributes() {
            let at = a.range().start;
            let name = a.name();
            let shown = qualified(a.namespace(), name, node);
            match a.namespace() {
                None => {}
                Some(XLINK_NS) if name == "href" => {}
                Some(XML_NS) if name == "space" => {}
                Some(ns) if ns == XLINK_NS || ns == XML_NS => {
                    return Err(Fault::at(at, format!("{shown} is not drawn; remove it")));
                }
                Some(_) => {
                    return Err(Fault::at(
                        at,
                        format!(
                            "{shown} is not an SVG attribute and is not drawn; remove it (an \
                             editor's \"plain SVG\" export has none of these)"
                        ),
                    ));
                }
            }
            if name.starts_with("on") && name.len() > 2 && names::attribute(name).is_none() {
                return Err(Fault::at(
                    at,
                    format!("{name}: scripts and events are not run in drawings"),
                ));
            }
            let Some(spec) = names::attribute(name) else {
                return Err(Fault::at(at, unknown_name(name, false)));
            };
            if spec.css_only {
                return Err(Fault::at(
                    at,
                    format!(
                        "{name} is read from CSS only: write style=\"{name}: {}\"",
                        a.value()
                    ),
                ));
            }
            if name == "image-rendering"
                && matches!(
                    a.value(),
                    "smooth" | "high-quality" | "crisp-edges" | "pixelated"
                )
            {
                return Err(Fault::at(
                    at,
                    format!(
                        "image-rendering=\"{}\" is read from CSS only: write style=\"image-rendering: {}\"",
                        a.value(),
                        a.value()
                    ),
                ));
            }
            let everywhere = spec.css || matches!(name, "id" | "class" | "style" | "space");
            if !everywhere && !names::own_attributes(el).contains(&name) {
                let own = names::own_attributes(el);
                let hint = match names::did_you_mean(name, own) {
                    Some(n) => format!("; did you mean {n}?"),
                    None if own.is_empty() => String::new(),
                    None => format!("; <{el}> takes {}", own.join(", ")),
                };
                return Err(Fault::at(
                    at,
                    format!("{shown} does nothing on <{el}>{hint}"),
                ));
            }
            if name == "style" {
                for d in css::declarations(a.value(), a.range_value().start)? {
                    self.declaration(&d, Some((node, kind)))?;
                }
                continue;
            }
            if name == "href" {
                self.href(node, kind, a.value(), a.range_value().start)?;
                continue;
            }
            if name == "type" && el == "style" && !matches!(a.value(), "" | "text/css") {
                return Err(Fault::at(
                    at,
                    format!(
                        "a style sheet of type \"{}\" is not read; drawings use CSS",
                        a.value()
                    ),
                ));
            }
            self.value(
                name,
                spec,
                a.value(),
                a.range_value().start,
                Some((node, kind)),
            )?;
        }
        Ok(())
    }

    /// A declaration of a `style` attribute (`node` given) or of a style sheet.
    fn declaration(
        &mut self,
        d: &css::Decl<'a>,
        node: Option<(Node<'a, 'i>, Elem)>,
    ) -> Result<(), Fault> {
        let Some(spec) = names::attribute(d.name).filter(|a| a.css) else {
            if names::attribute(d.name).is_some() {
                return Err(Fault::at(
                    d.at,
                    format!(
                        "{} is not a CSS property: CSS sets only presentation properties; write \
                         {}=\"{}\" as an attribute",
                        d.name, d.name, d.value
                    ),
                ));
            }
            return Err(Fault::at(d.at, unknown_name(d.name, true)));
        };
        if d.value.contains("var(") {
            return Err(Fault::at(
                d.value_at,
                "CSS variables (var()) are not resolved; write the value, or insert it with {…}"
                    .to_string(),
            ));
        }
        self.value(d.name, spec, d.value, d.value_at, node)?;
        self.nested(d)
    }

    /// The renderer's CSS reader ends a function at its first `)`, so a function inside a
    /// function (`drop-shadow(… rgba(0,0,0,.5))`) would lose the rest of the value and every
    /// declaration after it. A colour has an exact equivalent without parentheses, so it is
    /// rewritten; anything else is an error.
    fn nested(&mut self, d: &css::Decl<'a>) -> Result<(), Fault> {
        for (start, end) in css::nested_functions(d.value) {
            let inner = &d.value[start..end];
            let at = d.value_at + start;
            let same_bytes = self.source.get(at..at + inner.len()) == Some(inner);
            match svgtypes::Color::from_str(inner) {
                Ok(c) if same_bytes => self.rewrites.push(Rewrite {
                    start: at,
                    end: at + inner.len(),
                    text: hex(c),
                }),
                _ => {
                    return Err(Fault::at(
                        at,
                        format!(
                            "{inner} is a function inside a function, which CSS in drawings \
                             cuts short at its first ')'; write {}=\"{}\" as an attribute of the \
                             element instead",
                            d.name, d.value
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Checks a value of an attribute or property.
    fn value(
        &mut self,
        name: &str,
        spec: Attr,
        text: &'a str,
        at: usize,
        node: Option<(Node<'a, 'i>, Elem)>,
    ) -> Result<(), Fault> {
        let t = text.trim();
        if spec.css && t == "inherit" {
            return Ok(());
        }
        let from = node.map(|(n, _)| n.id());
        let bad = |expected: &str| {
            Fault::at(
                at,
                format!("{name}=\"{text}\" is not valid: {name} takes {expected}"),
            )
        };
        let finite = |v: f64| v.is_finite();
        match spec.value {
            Value::Any => {}
            Value::Number => match svgtypes::Number::from_str(t) {
                Ok(n) if finite(n.0) => {}
                _ => return Err(bad("a number")),
            },
            Value::Integer => match svgtypes::Number::from_str(t) {
                Ok(n) if finite(n.0) && n.0.fract() == 0.0 => {}
                _ => return Err(bad("a whole number")),
            },
            Value::Fraction => match svgtypes::Length::from_str(t) {
                Ok(l)
                    if finite(l.number)
                        && matches!(
                            l.unit,
                            svgtypes::LengthUnit::None | svgtypes::LengthUnit::Percent
                        ) => {}
                _ => return Err(bad("a number or a percentage")),
            },
            Value::Numbers => {
                let mut n = 0;
                for v in svgtypes::NumberListParser::from(t) {
                    match v {
                        Ok(v) if finite(v) => n += 1,
                        _ => return Err(bad("numbers separated by spaces or commas")),
                    }
                }
                if n == 0 {
                    return Err(bad("one or more numbers"));
                }
            }
            Value::Length => match svgtypes::Length::from_str(t) {
                Ok(l) if finite(l.number) => {}
                _ => return Err(bad("a length (a number, or with a unit: 12px, 50%)")),
            },
            Value::Lengths => {
                let mut n = 0;
                for v in svgtypes::LengthListParser::from(t) {
                    match v {
                        Ok(l) if finite(l.number) => n += 1,
                        _ => return Err(bad("a length (a number, or with a unit: 12px, 50%)")),
                    }
                }
                if n == 0 {
                    return Err(bad("a length"));
                }
            }
            Value::Dashes => {
                if t != "none" {
                    for v in svgtypes::LengthListParser::from(t) {
                        match v {
                            Ok(l) if finite(l.number) && l.number >= 0.0 => {}
                            Ok(_) => {
                                return Err(Fault::at(
                                    at,
                                    format!(
                                        "{name}=\"{text}\": dash lengths cannot be negative; the \
                                         renderer would draw a solid line"
                                    ),
                                ));
                            }
                            Err(_) => return Err(bad("none or dash lengths")),
                        }
                    }
                }
            }
            Value::Paint => match svgtypes::Paint::from_str(t) {
                Ok(svgtypes::Paint::FuncIRI(id, _)) => self.reference(from, id, Want::Paint, at),
                Ok(_) => {}
                Err(_) if t.contains("url(") => return Err(url_error(name, text, at)),
                Err(_) => return Err(bad("a colour, none, or url(#id) of a gradient or pattern")),
            },
            Value::Color => {
                if t != "currentColor" && svgtypes::Color::from_str(t).is_err() {
                    return Err(bad("a colour (#rrggbb, rgb(…), a name like white)"));
                }
            }
            Value::Transform => {
                if svgtypes::Transform::from_str(t).is_err() {
                    return Err(bad(
                        "transforms like translate(x y), scale(s), rotate(deg), matrix(a b c d e f)",
                    ));
                }
            }
            Value::TransformOrigin => {
                if svgtypes::TransformOrigin::from_str(t).is_err() {
                    return Err(bad("a position like center or 10 20"));
                }
            }
            Value::Path => {
                for (i, seg) in svgtypes::PathParser::from(t).enumerate() {
                    if let Err(e) = seg {
                        return Err(Fault::at(
                            at,
                            format!(
                                "the path data of {name} cannot be read after segment {i}: {e}; \
                                 the rest of the path would be lost"
                            ),
                        ));
                    }
                }
                if let Some((n, _)) = node {
                    self.vertices
                        .insert(n.id(), svgtypes::PathParser::from(t).count() as u64);
                }
            }
            Value::Points => {
                let mut n = 0u64;
                for v in svgtypes::NumberListParser::from(t) {
                    match v {
                        Ok(v) if finite(v) => n += 1,
                        _ => return Err(bad("pairs of numbers")),
                    }
                }
                if n % 2 == 1 {
                    return Err(bad("pairs of numbers (here one is missing)"));
                }
                if let Some((nd, _)) = node {
                    self.vertices.insert(nd.id(), n / 2);
                }
            }
            Value::ViewBox => match svgtypes::ViewBox::from_str(t) {
                Ok(v) if finite(v.x + v.y + v.w + v.h) && v.w > 0.0 && v.h > 0.0 => {}
                _ => {
                    return Err(bad(
                        "four numbers: x y width height, with a positive width and height",
                    ));
                }
            },
            Value::Aspect => {
                if svgtypes::AspectRatio::from_str(t).is_err() {
                    return Err(bad(
                        "an alignment like xMidYMid, then meet or slice, or none",
                    ));
                }
            }
            Value::Reference => {
                if t != "none" {
                    let want = match name {
                        "clip-path" => Want::ClipPath,
                        "mask" => Want::Mask,
                        _ => Want::Marker,
                    };
                    match svgtypes::FuncIRI::from_str(t) {
                        Ok(id) => self.reference(from, id.0, want, at),
                        Err(_) if t.contains("url(") => return Err(url_error(name, text, at)),
                        Err(_) => return Err(bad("none or url(#id)")),
                    }
                }
            }
            Value::Filter => {
                if t != "none" {
                    for v in svgtypes::FilterValueListParser::from(t) {
                        match v {
                            Ok(svgtypes::FilterValue::Url(id)) => {
                                self.reference(from, id, Want::Filter, at);
                            }
                            Ok(_) => {}
                            Err(_) if t.contains("url(") && !t.contains("url(#") => {
                                return Err(url_error(name, text, at));
                            }
                            Err(e) => {
                                return Err(bad(&format!(
                                    "none, url(#id) or filter functions like blur(4px) ({e})"
                                )));
                            }
                        }
                    }
                }
            }
            Value::Href => {}
            Value::FontFamily => self.font_family(text, at)?,
            Value::FontWeight => {
                let ok = matches!(t, "normal" | "bold" | "bolder" | "lighter")
                    || svgtypes::Number::from_str(t).is_ok_and(|n| (1.0..=1000.0).contains(&n.0));
                if !ok {
                    return Err(bad(
                        "normal, bold, bolder, lighter or a weight from 1 to 1000",
                    ));
                }
            }
            Value::FontSize => {
                const WORDS: [&str; 9] = [
                    "xx-small", "x-small", "small", "medium", "large", "x-large", "xx-large",
                    "larger", "smaller",
                ];
                let ok = WORDS.contains(&t)
                    || svgtypes::Length::from_str(t).is_ok_and(|l| finite(l.number));
                if !ok {
                    return Err(bad("a size like 48 or 48px"));
                }
            }
            Value::Spacing => {
                if t != "normal" && !svgtypes::Length::from_str(t).is_ok_and(|l| finite(l.number)) {
                    return Err(bad("normal or a length"));
                }
            }
            Value::BaselineShift => {
                if !matches!(t, "baseline" | "sub" | "super")
                    && !svgtypes::Length::from_str(t).is_ok_and(|l| finite(l.number))
                {
                    return Err(bad("baseline, sub, super or a length"));
                }
            }
            Value::Input => match t {
                "SourceGraphic" | "SourceAlpha" | "FillPaint" | "StrokePaint" => {}
                "BackgroundImage" | "BackgroundAlpha" => {
                    return Err(Fault::at(
                        at,
                        format!("{name}=\"{t}\": filters cannot read the picture behind them"),
                    ));
                }
                _ => {} // a result name, checked with its filter
            },
            Value::Angle => {
                if !matches!(t, "auto" | "auto-start-reverse")
                    && svgtypes::Angle::from_str(t).is_err()
                {
                    return Err(bad("auto, auto-start-reverse or an angle"));
                }
            }
            Value::Words(words) => {
                if !words.contains(&t) {
                    let hint = words
                        .iter()
                        .find(|w| w.eq_ignore_ascii_case(t))
                        .map(|w| format!(" (names are case-sensitive: {w})"))
                        .unwrap_or_default();
                    return Err(bad(&format!("one of {}{hint}", words.join(", "))));
                }
            }
        }
        Ok(())
    }

    fn reference(&mut self, from: Option<NodeId>, id: &'a str, want: Want, at: usize) {
        self.refs.push(Ref { from, id, want, at });
    }

    /// `href` and `xlink:href`.
    fn href(
        &mut self,
        node: Node<'a, 'i>,
        kind: Elem,
        value: &'a str,
        at: usize,
    ) -> Result<(), Fault> {
        let el = node.tag_name().name();
        let v = value.trim();
        if kind == Elem::Image {
            if v.starts_with("image:") {
                if self.lib.picture(v).is_none() {
                    return Err(Fault::at(
                        at,
                        format!(
                            "the picture {v} is not loaded; pictures come in as parameters, e.g. \
                             logo=image(\"logo.png\") and href=\"{{logo}}\""
                        ),
                    ));
                }
                return Ok(());
            }
            return Err(Fault::at(
                at,
                format!(
                    "href=\"{}\": drawings read no files, URLs or data URLs; pictures come in as \
                     parameters, e.g. logo=image(\"logo.png\") and href=\"{{logo}}\"",
                    short(v)
                ),
            ));
        }
        let want = match kind {
            Elem::Use => Want::Drawable,
            Elem::TextPath => Want::Path,
            Elem::Gradient => Want::Gradient,
            Elem::Primitive if el == "feImage" => Want::Element,
            Elem::Container if el == "pattern" => Want::Pattern,
            _ => {
                return Err(Fault::at(
                    at,
                    format!("href on <{el}> is not followed by the renderer; remove it"),
                ));
            }
        };
        let Some(id) = v.strip_prefix('#').filter(|id| !id.is_empty()) else {
            return Err(Fault::at(
                at,
                format!(
                    "href=\"{}\" on <{el}>: only references to an element of this drawing \
                     (#id) are followed; files, URLs and data URLs are not read",
                    short(v)
                ),
            ));
        };
        self.reference(Some(node.id()), id, want, at);
        Ok(())
    }

    fn font_family(&self, text: &str, at: usize) -> Result<(), Fault> {
        let families = match svgtypes::parse_font_families(text) {
            Ok(f) => f,
            Err(_) => {
                let hint = if text.contains(':') && !text.contains('\'') && !text.contains('"') {
                    format!(
                        ": a name with ':' needs quotes, font-family=\"'{}'\"",
                        text.trim()
                    )
                } else {
                    String::new()
                };
                return Err(Fault::at(
                    at,
                    format!("font-family=\"{text}\" cannot be read{hint}"),
                ));
            }
        };
        // The first family draws: by CSS the others are used only when it is not there, and a
        // missing glyph is an error of its own.
        if let Some(f) = families.into_iter().next() {
            match f {
                svgtypes::FontFamily::Named(n) if self.lib.knows_family(&n) => {}
                svgtypes::FontFamily::Named(n) => {
                    return Err(Fault::at(
                        at,
                        format!(
                            "font-family \"{n}\" is not a font of this drawing (system fonts are \
                             never used); the fonts are: {}",
                            self.lib.family_list()
                        ),
                    ));
                }
                generic => {
                    return Err(Fault::at(
                        at,
                        format!(
                            "font-family {generic} is a generic family and is never used: name \
                             the font, e.g. {INTER}; the fonts are: {}",
                            self.lib.family_list()
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Checks that depend on the element.
    fn special(&mut self, node: Node<'a, 'i>, kind: Elem) -> Result<(), Fault> {
        let at = node.range().start;
        let el = node.tag_name().name();
        let has_href =
            node.attribute("href").is_some() || node.attribute((XLINK_NS, "href")).is_some();
        match kind {
            Elem::Use | Elem::Image if !has_href => {
                return Err(Fault::at(at, format!("<{el}> without href draws nothing")));
            }
            Elem::TextPath if !has_href && node.attribute("path").is_none() => {
                return Err(Fault::at(
                    at,
                    "<textPath> needs href=\"#id\" of a <path>, or path=\"…\"".to_string(),
                ));
            }
            Elem::Primitive if el == "feImage" && !has_href => {
                return Err(Fault::at(
                    at,
                    "<feImage> without href draws nothing".to_string(),
                ));
            }
            Elem::Container if el == "switch" => {
                let shown: Vec<Node> = node
                    .children()
                    .filter(|c| {
                        c.is_element() && names::element(c.tag_name().name()) != Some(Elem::Ignored)
                    })
                    .collect();
                if shown.len() > 1 {
                    return Err(Fault::at(
                        at,
                        format!(
                            "<switch> draws only its first child and this one has {}: keep one, or \
                             use <g> to draw them all",
                            shown.len()
                        ),
                    ));
                }
            }
            Elem::Text => {
                let chars: u64 = node
                    .descendants()
                    .filter(|d| d.is_text())
                    .map(|d| d.text().unwrap_or("").chars().count() as u64)
                    .sum();
                if chars > limits::TEXT_CHARS as u64 {
                    return Err(Fault::at(
                        at,
                        format!(
                            "this <text> has {chars} characters; one text may have at most {} \
                             (laying out longer texts takes too long): split it",
                            limits::TEXT_CHARS
                        ),
                    ));
                }
                self.chars.insert(node.id(), chars);
            }
            Elem::Shape if el == "line" => {
                self.vertices.insert(node.id(), 2);
            }
            Elem::Shape => {
                let needs: &[&str] = match el {
                    "rect" => &["width", "height"],
                    "circle" => &["r"],
                    "ellipse" if node.attribute("rx").is_none() => &["rx"],
                    "path" => &["d"],
                    "polyline" | "polygon" => &["points"],
                    _ => &[],
                };
                let missing: Vec<&str> = needs
                    .iter()
                    .copied()
                    .filter(|a| node.attribute(*a).is_none())
                    .collect();
                if !missing.is_empty() {
                    return Err(Fault::at(
                        at,
                        format!("<{el}> without {} is not drawn", missing.join(" and ")),
                    ));
                }
            }
            Elem::Filter => self.filter_results(node)?,
            Elem::Style => {
                let base = node.range().start;
                for t in node.children().filter(|c| c.is_text()) {
                    let text = t.text().unwrap_or("");
                    let start = t.range().start.max(base);
                    for rule in css::sheet(text, start)? {
                        for d in &rule.decls {
                            self.declaration(d, None)?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `in` and `in2` must name the result of an earlier primitive of the same filter.
    fn filter_results(&self, filter: Node<'a, 'i>) -> Result<(), Fault> {
        let mut results: Vec<&str> = Vec::new();
        for p in filter.children().filter(|c| c.is_element()) {
            for a in ["in", "in2"] {
                if let Some(attr) = p.attribute_node(a) {
                    let v = attr.value().trim();
                    let keyword = matches!(
                        v,
                        "SourceGraphic"
                            | "SourceAlpha"
                            | "FillPaint"
                            | "StrokePaint"
                            | "BackgroundImage"
                            | "BackgroundAlpha"
                    );
                    if !keyword && !results.contains(&v) {
                        return Err(Fault::at(
                            attr.range().start,
                            format!(
                                "{a}=\"{v}\" names no result of an earlier primitive in this \
                                 filter; the results so far: {}",
                                if results.is_empty() {
                                    "none".to_string()
                                } else {
                                    results.join(", ")
                                }
                            ),
                        ));
                    }
                }
            }
            if let Some(r) = p.attribute("result") {
                results.push(r.trim());
            }
        }
        Ok(())
    }

    /// Style sheets: their declarations were checked with their elements; here each rule's
    /// references are added to the elements it matches, as `usvg` will apply them.
    fn style_sheets(&mut self, doc: &'a Document<'i>) -> Result<(), Fault> {
        let mut rules = Vec::new();
        for style in doc.descendants().filter(|n| n.has_tag_name("style")) {
            for t in style.children().filter(|c| c.is_text()) {
                let start = t.range().start.max(style.range().start);
                rules.extend(css::sheet(t.text().unwrap_or(""), start)?);
            }
        }
        if rules.is_empty() {
            return Ok(());
        }
        let elements: Vec<Node<'a, 'i>> = doc.descendants().filter(|n| n.is_element()).collect();
        for rule in &rules {
            let refs: Vec<(&'a str, Want)> = rule.decls.iter().filter_map(css_reference).collect();
            for &(text, at) in &rule.selectors {
                let Some(selector) = simplecss::Selector::parse(text) else {
                    return Err(Fault::at(
                        at,
                        format!("the selector \"{text}\" cannot be read by the renderer"),
                    ));
                };
                let mut matched = false;
                for node in elements.iter().filter(|n| selector.matches(&El(**n))) {
                    matched = true;
                    if !refs.is_empty() {
                        self.css_refs.entry(node.id()).or_default().extend(&refs);
                    }
                }
                if !matched {
                    return Err(Fault::at(at, unmatched(text, &elements)));
                }
            }
        }
        Ok(())
    }

    /// Every reference must find an element of the right kind.
    fn resolve(&self) -> Result<(), Fault> {
        for r in &self.refs {
            let Some(target) = self.ids.get(r.id) else {
                let hint = names::did_you_mean_in(r.id, self.ids.keys().copied())
                    .map(|n| format!(" (did you mean #{n}?)"))
                    .unwrap_or_default();
                return Err(Fault::at(
                    r.at,
                    format!(
                        "#{} refers to nothing: no element has id=\"{}\"{hint}; what refers to it \
                         would not be drawn",
                        r.id, r.id
                    ),
                ));
            };
            let name = target.tag_name().name();
            if !r.want.accepts(name) {
                return Err(Fault::at(
                    r.at,
                    format!(
                        "#{} is a <{name}>, but this reference needs {}",
                        r.id,
                        r.want.what()
                    ),
                ));
            }
            if r.want == Want::Paint && !self.has_content(*target) {
                let what = if name == "pattern" {
                    "content"
                } else {
                    "<stop> elements"
                };
                return Err(Fault::at(
                    r.at,
                    format!(
                        "<{name} id=\"{}\"> has no {what} (nor one it refers to with href), \
                         so it paints nothing",
                        r.id
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Whether a gradient has stops, or a pattern content, itself or through its `href`.
    fn has_content(&self, mut node: Node<'a, 'i>) -> bool {
        for _ in 0..limits::DEPTH {
            let gradient = node.tag_name().name() != "pattern";
            let has = node.children().any(|c| {
                c.is_element()
                    && if gradient {
                        c.tag_name().name() == "stop"
                    } else {
                        names::element(c.tag_name().name()) != Some(Elem::Ignored)
                    }
            });
            if has {
                return true;
            }
            let href = node
                .attribute("href")
                .or_else(|| node.attribute((XLINK_NS, "href")));
            match href
                .and_then(|h| h.trim().strip_prefix('#'))
                .and_then(|id| self.ids.get(id))
            {
                Some(next) if next.id() != node.id() => node = *next,
                _ => return false,
            }
        }
        false
    }

    /// Height, elements and characters of `node` with everything it refers to expanded.
    /// `depth`: the level of `node`; recursion stops at the nesting limit.
    fn expand(
        &self,
        node: Node<'a, 'i>,
        depth: usize,
        memo: &mut HashMap<NodeId, Visit>,
    ) -> Result<Stats, Fault> {
        let deep = || {
            Fault::at(
                node.range().start,
                format!(
                    "elements are nested more than {} deep here, counting what <use> and \
                     references repeat; flatten the groups",
                    limits::DEPTH
                ),
            )
        };
        if depth > limits::DEPTH {
            return Err(deep());
        }
        match memo.get(&node.id()) {
            Some(&Visit::Done(s)) => {
                if depth + s.height > limits::DEPTH + 1 {
                    return Err(deep());
                }
                return Ok(s);
            }
            Some(Visit::Busy) => {
                let id = node.attribute("id").unwrap_or("");
                return Err(Fault::at(
                    node.range().start,
                    format!(
                        "#{id} contains a reference back to itself; the renderer would leave it \
                         out"
                    ),
                ));
            }
            None => {}
        }
        memo.insert(node.id(), Visit::Busy);
        let mut s = Stats {
            height: 1,
            elements: 1,
            chars: self.chars.get(&node.id()).copied().unwrap_or(0),
            vertices: self.vertices.get(&node.id()).copied().unwrap_or(0),
        };
        let add = |s: &mut Stats, c: Stats, times: u64| {
            s.height = s.height.max(c.height + 1);
            s.elements = s.elements.saturating_add(c.elements.saturating_mul(times));
            s.chars = s.chars.saturating_add(c.chars.saturating_mul(times));
        };
        for child in node.children().filter(|c| c.is_element()) {
            if names::element(child.tag_name().name()) == Some(Elem::Ignored) {
                continue;
            }
            let c = self.expand(child, depth + 1, memo)?;
            s.vertices = s.vertices.saturating_add(c.vertices);
            add(&mut s, c, 1);
        }
        let own = self
            .refs
            .iter()
            .filter(|r| r.from == Some(node.id()))
            .map(|r| (r.id, r.want));
        let styled = self.css_refs.get(&node.id()).into_iter().flatten().copied();
        let targets: Vec<(&str, Want)> = own.chain(styled).collect();
        for (id, want) in targets {
            if !want.expands() {
                continue;
            }
            let Some(&target) = self.ids.get(id) else {
                continue;
            };
            let c = self.expand(target, depth + 1, memo)?;
            if want == Want::Drawable || want == Want::Element {
                s.vertices = s.vertices.saturating_add(c.vertices);
            }
            let times = if want == Want::Marker {
                s.vertices.max(1)
            } else {
                1
            };
            add(&mut s, c, times);
        }
        memo.insert(node.id(), Visit::Done(s));
        Ok(s)
    }

    /// Without a viewBox the drawing's units are the frame's pixels; `width` and `height` of
    /// the root may only say the same. With a viewBox it is fitted into the frame.
    fn root_size(&self, root: Node<'a, 'i>) -> Result<Pre, Fault> {
        for side in ["x", "y"] {
            if let Some(a) = root.attribute_node(side) {
                return Err(Fault::at(
                    a.range().start,
                    format!(
                        "{side} does nothing on the outermost <svg>: it fills the frame; move \
                         the content with <g transform=\"translate(…)\">"
                    ),
                ));
            }
        }
        let (fw, fh) = (f64::from(self.frame.0), f64::from(self.frame.1));
        let view_box = root
            .attribute("viewBox")
            .and_then(|v| svgtypes::ViewBox::from_str(v).ok());
        let aspect = root
            .attribute("preserveAspectRatio")
            .and_then(|v| svgtypes::AspectRatio::from_str(v).ok())
            .unwrap_or_default();
        let len = |name: &str| {
            root.attribute_node(name).map(|a| {
                (
                    svgtypes::Length::from_str(a.value()).ok(),
                    a.range().start,
                    a.value(),
                )
            })
        };
        let (w, h) = (len("width"), len("height"));
        let px = |l: svgtypes::Length| match l.unit {
            svgtypes::LengthUnit::None | svgtypes::LengthUnit::Px => Some(l.number),
            _ => None,
        };
        let full =
            |l: svgtypes::Length| l.unit == svgtypes::LengthUnit::Percent && l.number == 100.0;
        for (side, attr, frame) in [("width", w, fw), ("height", h, fh)] {
            let Some((l, at, text)) = attr else { continue };
            let Some(l) = l else { continue };
            if full(l) {
                continue;
            }
            match view_box {
                None if px(l) == Some(frame) => {}
                None => {
                    return Err(Fault::at(
                        at,
                        format!(
                            "{side}=\"{text}\" without a viewBox: a drawing's units are the \
                             frame's pixels (0 0 {} {}), and {side} would not scale it; remove \
                             width and height, or add a viewBox for your units",
                            self.frame.0, self.frame.1
                        ),
                    ));
                }
                Some(_) if px(l).is_none() => {
                    return Err(Fault::at(
                        at,
                        format!(
                            "{side}=\"{text}\": the root's size is the frame; give it in pixels \
                             or leave it out"
                        ),
                    ));
                }
                Some(_) => {}
            }
        }
        if let Some(vb) = view_box {
            let given = |a: &Option<(Option<svgtypes::Length>, usize, &str)>| {
                a.as_ref()
                    .and_then(|(l, _, _)| *l)
                    .filter(|l| !full(*l))
                    .and_then(px)
            };
            match (given(&w), given(&h)) {
                (Some(pw), Some(ph)) => {
                    let is_frame = (pw - fw).abs() <= 0.5 && (ph - fh).abs() <= 0.5;
                    let same_shape = ((pw / ph) - (vb.w / vb.h)).abs() <= 1e-3 * (vb.w / vb.h);
                    if !is_frame && !same_shape {
                        let at = w.as_ref().map_or(0, |a| a.1);
                        return Err(Fault::at(
                            at,
                            format!(
                                "width and height ({pw}x{ph}) have another shape than the \
                                 viewBox ({}x{}); the drawing is fitted into the frame by its \
                                 viewBox: leave width and height out",
                                vb.w, vb.h
                            ),
                        ));
                    }
                }
                (Some(_), None) | (None, Some(_)) => {
                    let at = w.as_ref().or(h.as_ref()).map_or(0, |a| a.1);
                    return Err(Fault::at(
                        at,
                        "give the root both width and height, or neither: the drawing is fitted \
                         into the frame by its viewBox"
                            .to_string(),
                    ));
                }
                (None, None) => {}
            }
        }
        Ok(Pre {
            aspect,
            view_box: view_box.is_some(),
        })
    }
}

/// The reference a declaration of a style sheet makes, if any.
fn css_reference<'a>(d: &css::Decl<'a>) -> Option<(&'a str, Want)> {
    let want = match d.name {
        "fill" | "stroke" => Want::Paint,
        "clip-path" => Want::ClipPath,
        "mask" => Want::Mask,
        "filter" => Want::Filter,
        "marker" | "marker-start" | "marker-mid" | "marker-end" => Want::Marker,
        _ => return None,
    };
    let id = match want {
        Want::Paint => match svgtypes::Paint::from_str(d.value) {
            Ok(svgtypes::Paint::FuncIRI(id, _)) => Some(id),
            _ => None,
        },
        Want::Filter => svgtypes::FilterValueListParser::from(d.value)
            .filter_map(Result::ok)
            .find_map(|v| match v {
                svgtypes::FilterValue::Url(id) => Some(id),
                _ => None,
            }),
        _ => svgtypes::FuncIRI::from_str(d.value).ok().map(|f| f.0),
    };
    id.map(|id| (id, want))
}

/// What to say about a selector that matches nothing.
fn unmatched(selector: &str, elements: &[Node]) -> String {
    let mut classes: Vec<&str> = elements
        .iter()
        .filter_map(|n| n.attribute("class"))
        .flat_map(str::split_whitespace)
        .collect();
    classes.sort_unstable();
    classes.dedup();
    let last = selector.rsplit([' ', '>', '+']).next().unwrap_or(selector);
    let hint = match last.rsplit_once('.') {
        Some((_, class)) if !class.is_empty() => {
            match names::did_you_mean_in(class, classes.iter().copied()) {
                Some(c) => format!(" (did you mean .{c}?)"),
                None if classes.is_empty() => " (no element has a class)".to_string(),
                None => format!(" (the classes are: {})", classes.join(", ")),
            }
        }
        _ => String::new(),
    };
    format!(
        "the selector \"{selector}\" matches no element of the drawing{hint}; what it sets is not drawn"
    )
}

fn short(v: &str) -> String {
    if v.chars().count() > 60 {
        format!("{}…", v.chars().take(60).collect::<String>())
    } else {
        v.to_string()
    }
}

fn url_error(name: &str, text: &str, at: usize) -> Fault {
    Fault::at(
        at,
        format!(
            "{name}=\"{}\": only references to an element of this drawing, url(#id), are \
             followed; files and URLs are not read",
            short(text)
        ),
    )
}

/// What to say about a name that is not an attribute or property drawings use.
fn unknown_name(name: &str, css: bool) -> String {
    let kind = if css { "CSS property" } else { "attribute" };
    if let Some(why) = names::refused_attribute(name) {
        return format!("{name} is not drawn: {why}");
    }
    match names::did_you_mean(name, names::ATTRIBUTES) {
        Some(n) => format!("{name} is not an SVG {kind} the renderer reads; did you mean {n}?"),
        None => format!("{name} is not an SVG {kind} the renderer reads; it would be ignored"),
    }
}

/// An element for `simplecss` selector matching, matched as `usvg` matches.
struct El<'a, 'i>(Node<'a, 'i>);

impl simplecss::Element for El<'_, '_> {
    fn parent_element(&self) -> Option<Self> {
        self.0.parent_element().map(El)
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.0.prev_sibling_element().map(El)
    }

    fn has_local_name(&self, name: &str) -> bool {
        self.0.tag_name().name() == name
    }

    fn attribute_matches(&self, name: &str, operator: simplecss::AttributeOperator) -> bool {
        self.0.attribute(name).is_some_and(|v| operator.matches(v))
    }

    fn pseudo_class_matches(&self, class: simplecss::PseudoClass) -> bool {
        matches!(class, simplecss::PseudoClass::FirstChild)
            && self.0.prev_sibling_element().is_none()
    }
}
