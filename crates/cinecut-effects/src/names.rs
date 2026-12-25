//! What a drawing may contain: the elements and attributes `usvg` draws, the content each
//! element takes, and a reason for everything else. Measured against usvg 0.51 (D46): a name
//! usvg does not read would be dropped without a word, so it is an error here.

/// What kind of element a name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Elem {
    /// `svg g defs symbol switch mask pattern marker`: anything drawable inside.
    Container,
    /// `use`
    Use,
    Shape,
    Image,
    Text,
    /// `tspan`
    Span,
    TextPath,
    Gradient,
    Stop,
    ClipPath,
    Filter,
    /// A filter primitive without children.
    Primitive,
    /// `feComponentTransfer`
    Transfer,
    /// `feFuncR` and its kind.
    Func,
    /// `feMerge`
    Merge,
    MergeNode,
    /// `feDiffuseLighting`, `feSpecularLighting`
    Lighting,
    Light,
    Style,
    /// `title desc metadata`: not drawn, contents not read.
    Ignored,
}

pub(crate) fn element(name: &str) -> Option<Elem> {
    use Elem::*;
    Some(match name {
        "svg" | "g" | "defs" | "symbol" | "switch" | "mask" | "pattern" | "marker" => Container,
        "use" => Use,
        "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" => Shape,
        "image" => Image,
        "text" => Text,
        "tspan" => Span,
        "textPath" => TextPath,
        "linearGradient" | "radialGradient" => Gradient,
        "stop" => Stop,
        "clipPath" => ClipPath,
        "filter" => Filter,
        "feBlend" | "feColorMatrix" | "feComposite" | "feConvolveMatrix" | "feDisplacementMap"
        | "feDropShadow" | "feFlood" | "feGaussianBlur" | "feImage" | "feMorphology"
        | "feOffset" | "feTile" | "feTurbulence" => Primitive,
        "feComponentTransfer" => Transfer,
        "feFuncR" | "feFuncG" | "feFuncB" | "feFuncA" => Func,
        "feMerge" => Merge,
        "feMergeNode" => MergeNode,
        "feDiffuseLighting" | "feSpecularLighting" => Lighting,
        "feDistantLight" | "fePointLight" | "feSpotLight" => Light,
        "style" => Style,
        "title" | "desc" | "metadata" => Ignored,
        _ => return None,
    })
}

/// Every element name a drawing may use, for "did you mean".
pub(crate) const ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "symbol",
    "switch",
    "mask",
    "pattern",
    "marker",
    "use",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "image",
    "text",
    "tspan",
    "textPath",
    "linearGradient",
    "radialGradient",
    "stop",
    "clipPath",
    "filter",
    "feBlend",
    "feColorMatrix",
    "feComposite",
    "feConvolveMatrix",
    "feDisplacementMap",
    "feDropShadow",
    "feFlood",
    "feGaussianBlur",
    "feImage",
    "feMorphology",
    "feOffset",
    "feTile",
    "feTurbulence",
    "feComponentTransfer",
    "feFuncR",
    "feFuncG",
    "feFuncB",
    "feFuncA",
    "feMerge",
    "feMergeNode",
    "feDiffuseLighting",
    "feSpecularLighting",
    "feDistantLight",
    "fePointLight",
    "feSpotLight",
    "style",
    "title",
    "desc",
    "metadata",
];

/// Why an SVG element that is not drawn is not drawn.
pub(crate) fn refused_element(name: &str) -> Option<&'static str> {
    Some(match name {
        "animate" | "animateTransform" | "animateMotion" | "animateColor" | "set" | "mpath"
        | "discard" => {
            "drawings do not animate by themselves: let values follow time with {…}, e.g. \
             opacity=\"{ramp(t, 0s, 1s)}\" or transform=\"rotate({360 * p})\""
        }
        "script" | "handler" | "listener" => "scripts are not run in drawings",
        "foreignObject" => {
            "HTML and other foreign content are not drawn; write the text with <text>"
        }
        "a" => "links do nothing in a picture; use <g>",
        "tref" => "tref is obsolete and not drawn; write the text in a <tspan>",
        "iframe" | "video" | "audio" | "canvas" | "object" | "embed" => {
            "pages and media are not embedded in drawings; pictures come in as parameters, e.g. \
             image(\"logo.png\")"
        }
        "view" | "cursor" => "it changes nothing in a picture",
        "font" | "font-face" | "font-face-src" | "font-face-uri" | "font-face-format"
        | "font-face-name" | "glyph" | "missing-glyph" | "hkern" | "vkern" | "altGlyph"
        | "altGlyphDef" | "altGlyphItem" | "glyphRef" => {
            "SVG fonts are not supported; fonts come in as parameters, e.g. font(\"x.ttf\")"
        }
        "color-profile" => "colour profiles are not applied",
        "hatch" | "hatchpath" | "solidcolor" | "meshgradient" | "meshrow" | "meshpatch"
        | "mesh" => "this SVG 2 paint is not drawn; use linearGradient, radialGradient or pattern",
        _ => return None,
    })
}

/// How an attribute's value is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Value {
    /// Not checked here (ids, classes; the renderer's warnings stay as a net).
    Any,
    Number,
    /// A number or a percentage (opacities, offsets).
    Fraction,
    /// Numbers separated by spaces or commas.
    Numbers,
    Integer,
    Length,
    /// Lengths separated by spaces or commas (`x`, `dx` on text).
    Lengths,
    /// `none` or lengths (`stroke-dasharray`).
    Dashes,
    Paint,
    Color,
    Transform,
    Path,
    Points,
    ViewBox,
    Aspect,
    /// `none` or `url(#id)`.
    Reference,
    /// `none`, `url(#id)` or filter functions.
    Filter,
    /// `#id` or, on `<image>`, a picture reference.
    Href,
    FontFamily,
    FontWeight,
    FontSize,
    /// `normal` or a length.
    Spacing,
    BaselineShift,
    /// A filter input: a keyword or the result of an earlier primitive.
    Input,
    TransformOrigin,
    Angle,
    /// One of the words.
    Words(&'static [&'static str]),
}

/// An attribute a drawing may use: how its value is checked, whether it may also be written in
/// CSS (presentation attributes), and whether it is read from CSS only.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Attr {
    pub value: Value,
    pub css: bool,
    pub css_only: bool,
}

const fn attr(value: Value) -> Attr {
    Attr {
        value,
        css: false,
        css_only: false,
    }
}

const fn prop(value: Value) -> Attr {
    Attr {
        value,
        css: true,
        css_only: false,
    }
}

const fn css_only(value: Value) -> Attr {
    Attr {
        value,
        css: true,
        css_only: true,
    }
}

const BLEND: &[&str] = &[
    "normal",
    "multiply",
    "screen",
    "overlay",
    "darken",
    "lighten",
    "color-dodge",
    "color-burn",
    "hard-light",
    "soft-light",
    "difference",
    "exclusion",
    "hue",
    "saturation",
    "color",
    "luminosity",
    "plus-lighter",
];
const UNITS: &[&str] = &["userSpaceOnUse", "objectBoundingBox"];
const BASELINES: &[&str] = &[
    "auto",
    "baseline",
    "before-edge",
    "text-before-edge",
    "middle",
    "central",
    "after-edge",
    "text-after-edge",
    "ideographic",
    "alphabetic",
    "hanging",
    "mathematical",
    "use-script",
    "no-change",
    "reset-size",
    "text-top",
    "text-bottom",
    "top",
    "bottom",
    "center",
];

/// The attributes a drawing may use.
pub(crate) fn attribute(name: &str) -> Option<Attr> {
    use Value::*;
    Some(match name {
        "id" | "class" | "style" => attr(Any),
        "x" | "y" | "width" | "height" | "rx" | "ry" | "r" | "cx" | "cy" | "fx" | "fy" | "fr"
        | "x1" | "y1" | "x2" | "y2" | "refX" | "refY" | "markerWidth" | "markerHeight"
        | "startOffset" | "textLength" => attr(Lengths),
        "dx" | "dy" => attr(Lengths),
        "rotate" => attr(Numbers),
        "d" | "path" => attr(Path),
        "points" => attr(Points),
        "pathLength" | "k1" | "k2" | "k3" | "k4" | "divisor" | "bias" | "surfaceScale"
        | "diffuseConstant" | "specularConstant" | "specularExponent" | "limitingConeAngle"
        | "azimuth" | "elevation" | "z" | "pointsAtX" | "pointsAtY" | "pointsAtZ" | "seed"
        | "scale" | "amplitude" | "exponent" | "intercept" | "slope" => attr(Number),
        "stdDeviation" | "radius" | "baseFrequency" | "kernelMatrix" | "tableValues" | "values" => {
            attr(Numbers)
        }
        "numOctaves" | "targetX" | "targetY" => attr(Integer),
        "order" => attr(Numbers),
        "viewBox" => attr(ViewBox),
        "preserveAspectRatio" => attr(Aspect),
        "transform" => prop(Transform),
        "gradientTransform" | "patternTransform" => attr(Transform),
        "transform-origin" => prop(TransformOrigin),
        "href" => attr(Href),
        "offset" => attr(Fraction),
        "gradientUnits"
        | "patternUnits"
        | "patternContentUnits"
        | "clipPathUnits"
        | "maskUnits"
        | "maskContentUnits"
        | "filterUnits"
        | "primitiveUnits" => attr(Words(UNITS)),
        "markerUnits" => attr(Words(&["strokeWidth", "userSpaceOnUse"])),
        "orient" => attr(Angle),
        "spreadMethod" => attr(Words(&["pad", "reflect", "repeat"])),
        "lengthAdjust" => attr(Words(&["spacing", "spacingAndGlyphs"])),
        "edgeMode" => attr(Words(&["duplicate", "wrap", "none", "mirror"])),
        "in" | "in2" => attr(Input),
        "result" => attr(Any),
        "mode" => attr(Words(BLEND)),
        "operator" => attr(Words(&[
            "over",
            "in",
            "out",
            "atop",
            "xor",
            "arithmetic",
            "erode",
            "dilate",
        ])),
        "type" => attr(Any),
        "stitchTiles" => attr(Words(&["stitch", "noStitch"])),
        "xChannelSelector" | "yChannelSelector" => attr(Words(&["R", "G", "B", "A"])),
        "preserveAlpha" => attr(Words(&["true", "false"])),
        "space" => attr(Words(&["default", "preserve"])),

        "fill" | "stroke" => prop(Paint),
        "stop-color" | "flood-color" | "lighting-color" | "color" => prop(Color),
        "opacity" | "fill-opacity" | "stroke-opacity" | "stop-opacity" | "flood-opacity" => {
            prop(Fraction)
        }
        "fill-rule" | "clip-rule" => prop(Words(&["nonzero", "evenodd"])),
        "stroke-width" | "stroke-dashoffset" => prop(Length),
        "stroke-dasharray" => prop(Dashes),
        "stroke-linecap" => prop(Words(&["butt", "round", "square"])),
        "stroke-linejoin" => prop(Words(&["miter", "miter-clip", "round", "bevel", "arcs"])),
        "stroke-miterlimit" => prop(Number),
        "paint-order" => prop(Any),
        "clip-path" | "mask" | "marker-start" | "marker-mid" | "marker-end" | "marker" => {
            prop(Reference)
        }
        "filter" => prop(Filter),
        "display" => prop(Any),
        "visibility" => prop(Words(&["visible", "hidden", "collapse"])),
        "overflow" => prop(Words(&["visible", "hidden", "scroll", "auto"])),
        "mask-type" => prop(Words(&["luminance", "alpha"])),
        "color-interpolation" | "color-interpolation-filters" => {
            prop(Words(&["auto", "sRGB", "linearRGB"]))
        }
        "shape-rendering" => prop(Words(&[
            "auto",
            "optimizeSpeed",
            "crispEdges",
            "geometricPrecision",
        ])),
        "text-rendering" => prop(Words(&[
            "auto",
            "optimizeSpeed",
            "optimizeLegibility",
            "geometricPrecision",
        ])),
        "image-rendering" => prop(Words(&[
            "auto",
            "optimizeQuality",
            "optimizeSpeed",
            "smooth",
            "high-quality",
            "crisp-edges",
            "pixelated",
        ])),
        "mix-blend-mode" => css_only(Words(BLEND)),
        "isolation" => css_only(Words(&["auto", "isolate"])),
        "font-kerning" => css_only(Words(&["auto", "normal", "none"])),

        "font-family" => prop(FontFamily),
        "font-size" => prop(FontSize),
        "font-weight" => prop(FontWeight),
        "font-style" => prop(Words(&["normal", "italic", "oblique"])),
        "font-stretch" => prop(Any),
        "font-variant" => prop(Words(&["normal", "small-caps"])),
        "font" => prop(Any),
        "font-optical-sizing" => prop(Words(&["auto", "none"])),
        "font-variation-settings" => prop(Any),
        "kerning" => prop(Any),
        "letter-spacing" | "word-spacing" => prop(Spacing),
        "text-anchor" => prop(Words(&["start", "middle", "end"])),
        "dominant-baseline" | "alignment-baseline" => prop(Words(BASELINES)),
        "baseline-shift" => prop(BaselineShift),
        "text-decoration" => prop(Any),
        "writing-mode" => prop(Words(&[
            "lr-tb",
            "lr",
            "rl-tb",
            "rl",
            "tb-rl",
            "tb",
            "horizontal-tb",
            "vertical-rl",
            "vertical-lr",
        ])),
        _ => return None,
    })
}

/// The attributes that are not presentation properties and that `usvg` reads on an element,
/// besides `id`, `class`, `style` and `xml:space`, which every element takes. On any other
/// element they do nothing.
pub(crate) fn own_attributes(element: &str) -> &'static [&'static str] {
    macro_rules! primitive {
        ($($a:literal),*) => {{
            const A: &[&str] = &["x", "y", "width", "height", "result", $($a),*];
            A
        }};
    }
    match element {
        "svg" => &[
            "x",
            "y",
            "width",
            "height",
            "viewBox",
            "preserveAspectRatio",
        ],
        "symbol" => &[
            "x",
            "y",
            "width",
            "height",
            "viewBox",
            "preserveAspectRatio",
            "refX",
            "refY",
        ],
        "use" => &["x", "y", "width", "height", "href"],
        "image" => &["x", "y", "width", "height", "href", "preserveAspectRatio"],
        "rect" => &["x", "y", "width", "height", "rx", "ry", "pathLength"],
        "circle" => &["cx", "cy", "r", "pathLength"],
        "ellipse" => &["cx", "cy", "rx", "ry", "pathLength"],
        "line" => &["x1", "y1", "x2", "y2", "pathLength"],
        "polyline" | "polygon" => &["points", "pathLength"],
        "path" => &["d", "pathLength"],
        "text" | "tspan" => &["x", "y", "dx", "dy", "rotate", "textLength", "lengthAdjust"],
        "textPath" => &["href", "path", "startOffset", "textLength", "lengthAdjust"],
        "linearGradient" => &[
            "x1",
            "y1",
            "x2",
            "y2",
            "gradientUnits",
            "gradientTransform",
            "spreadMethod",
            "href",
        ],
        "radialGradient" => &[
            "cx",
            "cy",
            "r",
            "fx",
            "fy",
            "fr",
            "gradientUnits",
            "gradientTransform",
            "spreadMethod",
            "href",
        ],
        "stop" => &["offset"],
        "clipPath" => &["clipPathUnits"],
        "mask" => &["x", "y", "width", "height", "maskUnits", "maskContentUnits"],
        "pattern" => &[
            "x",
            "y",
            "width",
            "height",
            "patternUnits",
            "patternContentUnits",
            "patternTransform",
            "viewBox",
            "preserveAspectRatio",
            "href",
        ],
        "marker" => &[
            "viewBox",
            "preserveAspectRatio",
            "refX",
            "refY",
            "markerUnits",
            "markerWidth",
            "markerHeight",
            "orient",
        ],
        "filter" => &["x", "y", "width", "height", "filterUnits", "primitiveUnits"],
        "feBlend" => primitive!("in", "in2", "mode"),
        "feColorMatrix" => primitive!("in", "type", "values"),
        "feComponentTransfer" => primitive!("in"),
        "feFuncR" | "feFuncG" | "feFuncB" | "feFuncA" => &[
            "type",
            "tableValues",
            "slope",
            "intercept",
            "amplitude",
            "exponent",
            "offset",
        ],
        "feComposite" => primitive!("in", "in2", "operator", "k1", "k2", "k3", "k4"),
        "feConvolveMatrix" => primitive!(
            "in",
            "order",
            "kernelMatrix",
            "divisor",
            "bias",
            "targetX",
            "targetY",
            "edgeMode",
            "preserveAlpha"
        ),
        "feDiffuseLighting" => primitive!("in", "surfaceScale", "diffuseConstant"),
        "feSpecularLighting" => {
            primitive!("in", "surfaceScale", "specularConstant", "specularExponent")
        }
        "feDistantLight" => &["azimuth", "elevation"],
        "fePointLight" => &["x", "y", "z"],
        "feSpotLight" => &[
            "x",
            "y",
            "z",
            "pointsAtX",
            "pointsAtY",
            "pointsAtZ",
            "specularExponent",
            "limitingConeAngle",
        ],
        "feDisplacementMap" => {
            primitive!("in", "in2", "scale", "xChannelSelector", "yChannelSelector")
        }
        "feDropShadow" => primitive!("in", "dx", "dy", "stdDeviation"),
        "feFlood" => primitive!(),
        "feGaussianBlur" => primitive!("in", "stdDeviation"),
        "feImage" => primitive!("href", "preserveAspectRatio"),
        "feMerge" => primitive!(),
        "feMergeNode" => &["in"],
        "feMorphology" => primitive!("in", "operator", "radius"),
        "feOffset" => primitive!("in", "dx", "dy"),
        "feTile" => primitive!("in"),
        "feTurbulence" => primitive!("baseFrequency", "numOctaves", "seed", "stitchTiles", "type"),
        "style" => &["type"],
        _ => &[],
    }
}

/// Every attribute name a drawing may use, for "did you mean".
pub(crate) const ATTRIBUTES: &[&str] = &[
    "id",
    "class",
    "style",
    "x",
    "y",
    "width",
    "height",
    "rx",
    "ry",
    "r",
    "cx",
    "cy",
    "fx",
    "fy",
    "fr",
    "x1",
    "y1",
    "x2",
    "y2",
    "refX",
    "refY",
    "markerWidth",
    "markerHeight",
    "startOffset",
    "textLength",
    "dx",
    "dy",
    "rotate",
    "d",
    "path",
    "points",
    "pathLength",
    "k1",
    "k2",
    "k3",
    "k4",
    "divisor",
    "bias",
    "surfaceScale",
    "diffuseConstant",
    "specularConstant",
    "specularExponent",
    "limitingConeAngle",
    "azimuth",
    "elevation",
    "z",
    "pointsAtX",
    "pointsAtY",
    "pointsAtZ",
    "seed",
    "scale",
    "amplitude",
    "exponent",
    "intercept",
    "slope",
    "stdDeviation",
    "radius",
    "baseFrequency",
    "kernelMatrix",
    "tableValues",
    "values",
    "numOctaves",
    "targetX",
    "targetY",
    "order",
    "viewBox",
    "preserveAspectRatio",
    "transform",
    "gradientTransform",
    "patternTransform",
    "transform-origin",
    "href",
    "offset",
    "gradientUnits",
    "patternUnits",
    "patternContentUnits",
    "clipPathUnits",
    "maskUnits",
    "maskContentUnits",
    "filterUnits",
    "primitiveUnits",
    "markerUnits",
    "orient",
    "spreadMethod",
    "lengthAdjust",
    "edgeMode",
    "in",
    "in2",
    "result",
    "mode",
    "operator",
    "type",
    "stitchTiles",
    "xChannelSelector",
    "yChannelSelector",
    "preserveAlpha",
    "fill",
    "stroke",
    "stop-color",
    "flood-color",
    "lighting-color",
    "color",
    "opacity",
    "fill-opacity",
    "stroke-opacity",
    "stop-opacity",
    "flood-opacity",
    "fill-rule",
    "clip-rule",
    "stroke-width",
    "stroke-dashoffset",
    "stroke-dasharray",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "paint-order",
    "clip-path",
    "mask",
    "marker-start",
    "marker-mid",
    "marker-end",
    "marker",
    "filter",
    "display",
    "visibility",
    "overflow",
    "mask-type",
    "color-interpolation",
    "color-interpolation-filters",
    "shape-rendering",
    "text-rendering",
    "image-rendering",
    "mix-blend-mode",
    "isolation",
    "font-kerning",
    "font-family",
    "font-size",
    "font-weight",
    "font-style",
    "font-stretch",
    "font-variant",
    "font",
    "font-optical-sizing",
    "font-variation-settings",
    "kerning",
    "letter-spacing",
    "word-spacing",
    "text-anchor",
    "dominant-baseline",
    "alignment-baseline",
    "baseline-shift",
    "text-decoration",
    "writing-mode",
];

/// Why a known SVG or CSS name is not drawn.
pub(crate) fn refused_attribute(name: &str) -> Option<&'static str> {
    Some(match name {
        "inline-size"
        | "shape-inside"
        | "shape-subtract"
        | "shape-padding"
        | "shape-margin"
        | "shape-image-threshold"
        | "text-align"
        | "text-align-last"
        | "text-indent"
        | "line-height"
        | "white-space"
        | "text-overflow" => {
            "text is not wrapped or laid out in lines by the renderer: split it with \
             wrap(text, width, size) and give each line its own <tspan x=\"…\" dy=\"…\">"
        }
        "text-decoration-color"
        | "text-decoration-fill"
        | "text-decoration-line"
        | "text-decoration-stroke"
        | "text-decoration-style"
        | "text-underline-position" => {
            "only text-decoration (underline, overline, line-through) is drawn, in the colour \
             of the text"
        }
        "mask-border" | "mask-border-mode" | "mask-border-outset" | "mask-border-repeat"
        | "mask-border-slice" | "mask-border-source" | "mask-border-width" | "mask-clip"
        | "mask-composite" | "mask-image" | "mask-mode" | "mask-origin" | "mask-position"
        | "mask-size" => "CSS masks are not drawn; use mask=\"url(#id)\" with a <mask> element",
        "enable-background" => "filters cannot read the picture behind them",
        "clip" => "clip is obsolete and not drawn; use clip-path",
        "color-profile" | "color-rendering" => "colour management is not applied",
        "font-feature-settings" | "font-variant-numeric" => {
            "the renderer applies no OpenType features (only small caps and kerning), so figures \
             keep their own widths and a running number moves sideways. Centre each character on \
             its own x instead: <text x=\"{for i in range(11)}{100 + 18 * i} {end}\" \
             text-anchor=\"middle\">{timecode(t)}</text>"
        }
        "font-variant-caps"
        | "font-variant-east-asian"
        | "font-variant-ligatures"
        | "font-variant-position"
        | "font-size-adjust"
        | "font-synthesis"
        | "unicode-range" => "this font setting is not applied by the renderer",
        "glyph-orientation-horizontal" | "glyph-orientation-vertical" | "text-orientation" => {
            "glyph orientation is not applied; use writing-mode or rotate"
        }
        "vector-effect" => "non-scaling strokes are not drawn; scale the stroke width yourself",
        "direction" | "unicode-bidi" => {
            "the order of characters follows the Unicode bidirectional algorithm; direction is \
             not applied"
        }
        "transform-box" => "transform-box is not applied; transform-origin counts in user units",
        "systemLanguage" | "requiredFeatures" | "requiredExtensions" => {
            "conditions on the viewer are not evaluated: a drawing has one viewer"
        }
        "side" | "kernelUnitLength" => "this attribute is not applied by the renderer",
        "background-color" => "a background colour is not drawn; draw a <rect> under everything",
        _ => return None,
    })
}

/// The closest of `names` to `name`, if it is close enough to be a misspelling.
pub(crate) fn did_you_mean(name: &str, names: &[&'static str]) -> Option<&'static str> {
    did_you_mean_in(name, names.iter().copied())
}

/// The same over any names.
pub(crate) fn did_you_mean_in<'a>(
    name: &str,
    names: impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    let mut best: Option<(usize, &'a str)> = None;
    for n in names {
        let d = distance(&lower, &n.to_ascii_lowercase());
        if best.is_none_or(|(b, m)| d < b || d == b && n < m) {
            best = Some((d, n));
        }
    }
    let (d, n) = best?;
    let allowed = (name.chars().count() / 3).clamp(1, 3);
    (d <= allowed).then_some(n)
}

/// Edit distance over characters, a swap of neighbours counting as one edit.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    // Rows i-2, i-1 and i of the table of distances between prefixes.
    let mut before: Vec<usize> = vec![0; b.len() + 1];
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut row: Vec<usize> = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        row[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            row[j] = (prev[j - 1] + cost).min(prev[j] + 1).min(row[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                row[j] = row[j].min(before[j - 2] + 1);
            }
        }
        std::mem::swap(&mut before, &mut prev);
        std::mem::swap(&mut prev, &mut row);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lists_agree_with_the_tables() {
        for a in ATTRIBUTES {
            assert!(attribute(a).is_some(), "{a}");
            assert!(refused_attribute(a).is_none(), "{a}");
        }
        for e in ELEMENTS {
            assert!(element(e).is_some(), "{e}");
            assert!(refused_element(e).is_none(), "{e}");
        }
    }

    #[test]
    fn misspellings_find_their_names() {
        assert_eq!(
            did_you_mean("lineargradient", ELEMENTS),
            Some("linearGradient")
        );
        assert_eq!(did_you_mean("fil", ATTRIBUTES), Some("fill"));
        assert_eq!(
            did_you_mean("strok-width", ATTRIBUTES),
            Some("stroke-width")
        );
        assert_eq!(did_you_mean("sparkle", ELEMENTS), None);
        assert_eq!(distance("gard", "grad"), 1);
        for e in ELEMENTS {
            for a in own_attributes(e) {
                let spec = attribute(a).unwrap_or_else(|| panic!("{e} {a}"));
                assert!(!spec.css, "{a} is a property: it applies everywhere");
            }
        }
        assert_eq!(distance("kitten", "sitting"), 3);
        assert_eq!(distance("", "abc"), 3);
    }
}
