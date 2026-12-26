//! Text rasterization for titles and subtitles, with a bundled font — Inter 4.1 in four weights
//! (SIL Open Font License 1.1, `assets/fonts/`) — or a face of a font file. Glyphs are
//! rasterized with `ab_glyph` (coverage anti-aliasing); pair kerning comes from the font's
//! OpenType `kern` feature (GPOS pair adjustments, read with `ttf-parser`). Lines are laid out
//! left to right without complex shaping (no ligatures or mark positioning), so scripts that
//! need it (Arabic, Indic) and right-to-left text are not supported, and characters the font
//! lacks are reported by `missing_glyphs`. The 5x7 bitmap font in `image` stays for diagnostic
//! labels on sheets.
//!
//! Output is straight-alpha RGBA (`RgbaImage`), for overlaying on video.

use ab_glyph::{Font as _, FontRef, GlyphId, PxScale, ScaleFont, point};
use cinecut_model::text::{FaceChoice, MARGIN, Shadow, TextStyle, Weight};
use std::borrow::Cow;
use ttf_parser::gpos::{PairAdjustment, PositioningSubtable};
use ttf_parser::name_id;

/// A font face to draw with: a weight of the bundled Inter, or a face of a font file.
#[derive(Debug, Clone)]
pub struct Font {
    data: Cow<'static, [u8]>,
    index: u32,
    name: String,
}

/// A font file of the bundled Inter as a `static` array: a static has one address, so every
/// crate that uses it shares one copy. (An `include_bytes!` inside a function is a constant,
/// and each crate that inlines the function would hold the bytes again.)
macro_rules! font_file {
    ($name:ident, $path:literal) => {
        static $name: [u8; include_bytes!($path).len()] = *include_bytes!($path);
    };
}

font_file!(INTER_REGULAR, "../../../assets/fonts/Inter-Regular.ttf");
font_file!(INTER_MEDIUM, "../../../assets/fonts/Inter-Medium.ttf");
font_file!(INTER_SEMIBOLD, "../../../assets/fonts/Inter-SemiBold.ttf");
font_file!(INTER_BOLD, "../../../assets/fonts/Inter-Bold.ttf");

/// The font file of a weight of the bundled Inter, and the full name of its face. Titles and
/// drawings share these bytes, so the binary holds one copy.
pub fn bundled_font(weight: Weight) -> (&'static [u8], &'static str) {
    match weight {
        Weight::Regular => (&INTER_REGULAR, "Inter 4.1 Regular"),
        Weight::Medium => (&INTER_MEDIUM, "Inter 4.1 Medium"),
        Weight::Semibold => (&INTER_SEMIBOLD, "Inter 4.1 SemiBold"),
        Weight::Bold => (&INTER_BOLD, "Inter 4.1 Bold"),
    }
}

impl Font {
    pub fn bundled(weight: Weight) -> Font {
        let (data, name) = bundled_font(weight);
        Font {
            data: Cow::Borrowed(data),
            index: 0,
            name: name.into(),
        }
    }

    /// A face of a font file (TrueType, OpenType or a collection). A collection of several
    /// faces needs `face`; a name must match exactly one of them. Nothing is guessed: what
    /// does not match is an error that lists the faces.
    pub fn parse(data: Vec<u8>, face: Option<&FaceChoice>) -> Result<Font, String> {
        let count = ttf_parser::fonts_in_collection(&data).unwrap_or(1);
        let names: Vec<FaceNames> = (0..count)
            .map(|i| {
                ttf_parser::Face::parse(&data, i)
                    .map(|f| FaceNames::of(&f, i))
                    .map_err(|e| format!("not a usable font: {e}"))
            })
            .collect::<Result<_, _>>()?;
        let list = || {
            let all: Vec<String> = names
                .iter()
                .enumerate()
                .map(|(i, n)| format!("{i} \"{}\"", n.full))
                .collect();
            format!("faces: {}", all.join(", "))
        };
        let index = match face {
            None if names.len() == 1 => 0,
            None => {
                return Err(format!(
                    "a collection of {count} faces needs face=\"name\" or its number; {}",
                    list()
                ));
            }
            Some(FaceChoice::Index(i)) if (*i as usize) < names.len() => *i as usize,
            Some(FaceChoice::Index(i)) => return Err(format!("no face number {i}; {}", list())),
            Some(FaceChoice::Name(want)) => {
                let found: Vec<usize> = (0..names.len())
                    .filter(|&i| names[i].matches(want))
                    .collect();
                match found[..] {
                    [i] => i,
                    [] => return Err(format!("no face named \"{want}\"; {}", list())),
                    _ => {
                        return Err(format!(
                            "{} faces are named \"{want}\", use the full name or the number; {}",
                            found.len(),
                            list()
                        ));
                    }
                }
            }
        };
        FontRef::try_from_slice_and_index(&data, index as u32)
            .map_err(|e| format!("not a usable font: {e}"))?;
        Ok(Font {
            name: names[index].full.clone(),
            data: Cow::Owned(data),
            index: index as u32,
        })
    }

    /// Full name of the face ("Inter 4.1 Bold", "Avenir Next Medium").
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Position of the face in its file.
    pub fn index(&self) -> u32 {
        self.index
    }

    fn open(&self) -> Result<Open<'_>, String> {
        Ok(Open {
            font: FontRef::try_from_slice_and_index(&self.data, self.index)
                .map_err(|e| format!("font {}: {e}", self.name))?,
            kern: kern_lookups(&self.data, self.index),
        })
    }
}

/// The names a face can be chosen by.
struct FaceNames {
    full: String,
    /// Style names ("Medium"), typographic first.
    styles: Vec<String>,
}

impl FaceNames {
    fn of(face: &ttf_parser::Face, index: u32) -> FaceNames {
        let get = |id: u16| {
            let all = || face.names().into_iter().filter(|n| n.name_id == id);
            all()
                .filter(|n| n.language().primary_language() == "English")
                .chain(all())
                .find_map(|n| n.to_string())
        };
        let styles: Vec<String> = [name_id::TYPOGRAPHIC_SUBFAMILY, name_id::SUBFAMILY]
            .into_iter()
            .filter_map(get)
            .collect();
        let family = get(name_id::TYPOGRAPHIC_FAMILY).or_else(|| get(name_id::FAMILY));
        let full = match (get(name_id::FULL_NAME), family, styles.first()) {
            (Some(full), _, _) => full,
            (None, Some(family), Some(style)) => format!("{family} {style}"),
            (None, Some(family), None) => family,
            (None, None, _) => format!("face {index}"),
        };
        FaceNames { full, styles }
    }

    /// The full name or the most specific style name, in any letter case.
    fn matches(&self, want: &str) -> bool {
        let want = want.trim().to_lowercase();
        self.full.to_lowercase() == want
            || self
                .styles
                .first()
                .is_some_and(|s| s.to_lowercase() == want)
    }
}

/// A font parsed for drawing, with its kerning tables.
struct Open<'a> {
    font: FontRef<'a>,
    /// Pair-adjustment subtables of the lookups behind the `kern` feature, in lookup order.
    kern: Vec<Vec<PairAdjustment<'a>>>,
}

/// Straight-alpha RGBA image, row-major.
#[derive(Debug, Clone, PartialEq)]
pub struct RgbaImage {
    pub w: u32,
    pub h: u32,
    /// Pixels drawn left of and above the text box (shadow, letters reaching out of it): the
    /// box starts at `(left, top)`.
    pub left: u32,
    pub top: u32,
    pub px: Vec<u8>,
}

impl RgbaImage {
    pub fn get(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * self.w as usize + x as usize) * 4;
        [self.px[i], self.px[i + 1], self.px[i + 2], self.px[i + 3]]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A shadow in pixels: `blur` is the standard deviation, `gain` strengthens the blurred
/// letters (up to solid), because thin strokes alone blur away to almost nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelShadow {
    pub blur: f32,
    pub dy: f32,
    pub gain: f32,
    pub opacity: f32,
}

impl PixelShadow {
    fn new(s: Shadow, size: f32) -> PixelShadow {
        PixelShadow {
            blur: s.blur as f32 * size,
            dy: s.dy as f32 * size,
            gain: 1.0 + 2.0 * (s.blur / Shadow::SOFT.blur).min(1.0) as f32,
            opacity: s.opacity as f32,
        }
    }

    /// How far the blur reaches, in pixels.
    fn reach(&self) -> f32 {
        (self.blur * 3.5).ceil()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PixelStyle {
    /// Font height in pixels (ascender to descender).
    pub size: f32,
    pub color: [u8; 4],
    /// Outline width in pixels and color (drawn under the fill).
    pub outline: Option<(f32, [u8; 4])>,
    /// Soft shadow of the letters and their outline.
    pub shadow: Option<PixelShadow>,
    /// Background box color and its padding in pixels around the text.
    pub background: Option<([u8; 4], f32)>,
    /// Corner radius of the box in pixels.
    pub radius: f32,
    /// Distance between lines, relative to the font's own.
    pub line_height: f32,
    /// Cut everything at the text box, as 0.4.1 and earlier versions did.
    pub cut: bool,
    pub align: Align,
    /// Wrap lines (at spaces) to fit this width in pixels, including outline and padding.
    pub max_width: Option<u32>,
}

impl Default for PixelStyle {
    fn default() -> Self {
        PixelStyle {
            size: 48.0,
            color: [255, 255, 255, 255],
            outline: None,
            shadow: None,
            background: None,
            radius: 0.0,
            line_height: 1.0,
            cut: false,
            align: Align::Center,
            max_width: None,
        }
    }
}

/// The text style, size and top-left position of a title in a frame of `w`x`h` pixels: font
/// height = `size`·h, wrapped to the 90 % title-safe width, centred. The box returned is the
/// text with its padding and outline; a shadow lies outside it and never moves it.
pub fn title_layout(
    text: &str,
    pos: cinecut_model::project::TitlePos,
    look: &TextStyle,
    font: &Font,
    (w, h): (u32, u32),
) -> (PixelStyle, i64, i64, u32, u32) {
    use cinecut_model::project::TitlePos;
    let px = (look.size * h as f64).max(1.0) as f32;
    let style = PixelStyle {
        size: px,
        color: look.color,
        outline: look
            .outline()
            .map(|(width, color)| ((px * width as f32).max(1.0), color)),
        shadow: look.shadow().map(|s| PixelShadow::new(s, px)),
        background: look.bg.map(|b| (b, px * look.padding() as f32)),
        radius: px * look.radius() as f32,
        line_height: look.look.line_height.unwrap_or(1.0) as f32,
        cut: look.is_classic(),
        align: Align::Center,
        max_width: Some((w as f64 * 0.9) as u32),
    };
    let (bw, bh) = measure(text, &style, font);
    let (fw, fh) = (w as f64, h as f64);
    let margin = look.look.margin.unwrap_or(MARGIN);
    let center_x = ((fw - bw as f64) / 2.0).round() as i64;
    let (x, y) = match pos {
        TitlePos::Center => (center_x, ((fh - bh as f64) / 2.0).round() as i64),
        TitlePos::Top => (center_x, (fh * margin).round() as i64),
        TitlePos::Bottom => (center_x, (fh * (1.0 - margin) - bh as f64).round() as i64),
        TitlePos::At { x, y } => (
            (x * fw - bw as f64 / 2.0).round() as i64,
            (y * fh - bh as f64 / 2.0).round() as i64,
        ),
    };
    (style, x, y, bw, bh)
}

/// Pair-adjustment subtables of the lookups behind a font's `kern` feature, in lookup order
/// (all scripts).
fn kern_lookups(data: &[u8], index: u32) -> Vec<Vec<PairAdjustment<'_>>> {
    let Ok(face) = ttf_parser::Face::parse(data, index) else {
        return Vec::new();
    };
    let Some(gpos) = face.tables().gpos else {
        return Vec::new();
    };
    let mut indices: Vec<u16> = (0..gpos.features.len())
        .filter_map(|i| gpos.features.get(i))
        .filter(|f| f.tag == ttf_parser::Tag::from_bytes(b"kern"))
        .flat_map(|f| f.lookup_indices.into_iter())
        .collect();
    indices.sort_unstable();
    indices.dedup();
    indices
        .into_iter()
        .filter_map(|i| gpos.lookups.get(i))
        .map(|lookup| {
            (0..lookup.subtables.len())
                .filter_map(|i| match lookup.subtables.get::<PositioningSubtable>(i) {
                    Some(PositioningSubtable::Pair(p)) => Some(p),
                    _ => None,
                })
                .collect()
        })
        .collect()
}

impl Open<'_> {
    /// Kerning between two glyphs in font units: per lookup, the first subtable that covers the
    /// pair applies; lookups add up.
    fn kern_units(&self, a: GlyphId, b: GlyphId) -> i32 {
        let (a, b) = (ttf_parser::GlyphId(a.0), ttf_parser::GlyphId(b.0));
        let mut total = 0;
        for subtables in &self.kern {
            for sub in subtables {
                let value = match sub {
                    PairAdjustment::Format1 { coverage, sets } => coverage
                        .get(a)
                        .and_then(|i| sets.get(i))
                        .and_then(|set| set.get(b)),
                    PairAdjustment::Format2 {
                        coverage,
                        classes,
                        matrix,
                    } => coverage
                        .get(a)
                        .and_then(|_| matrix.get((classes.0.get(a), classes.1.get(b)))),
                };
                if let Some((first, _)) = value {
                    total += first.x_advance as i32;
                    break;
                }
            }
        }
        total
    }

    /// Kerning in pixels at this scale (GPOS; the legacy `kern` table as a fallback).
    fn kern(&self, scaled: &Scaled, a: GlyphId, b: GlyphId) -> f32 {
        match self.kern_units(a, b) {
            0 => scaled.kern(a, b),
            units => units as f32 * scaled.h_scale_factor(),
        }
    }

    fn line_width(&self, scaled: &Scaled, line: &str) -> f32 {
        let mut w = 0.0;
        let mut prev: Option<GlyphId> = None;
        for c in line.chars() {
            let id = scaled.glyph_id(c);
            if let Some(p) = prev {
                w += self.kern(scaled, p, id);
            }
            w += scaled.h_advance(id);
            prev = Some(id);
        }
        w
    }
}

type Scaled<'a> = ab_glyph::PxScaleFont<&'a FontRef<'a>>;

/// Visible characters of `text` the font cannot draw (first occurrence order): no glyph, or a
/// glyph that takes space but has no outline (bitmap and colour emoji fonts).
pub fn missing_glyphs(text: &str, font: &Font) -> Vec<char> {
    let Ok(f) = font.open() else {
        return text.chars().collect();
    };
    let missing = |c: char| {
        let id = f.font.glyph_id(c);
        id == GlyphId(0) || (f.font.outline(id).is_none() && f.font.h_advance_unscaled(id) > 0.0)
    };
    let mut out = Vec::new();
    for c in text.chars() {
        if !c.is_whitespace() && !c.is_control() && !out.contains(&c) && missing(c) {
            out.push(c);
        }
    }
    out
}

fn padding(style: &PixelStyle) -> f32 {
    style.outline.map(|o| o.0.max(0.0)).unwrap_or(0.0)
        + style.background.map(|b| b.1.max(0.0)).unwrap_or(0.0)
}

/// Lines of `text` after splitting at `\n` and wrapping to `style.max_width` (a single word
/// wider than the limit stays on its own line).
pub fn layout_lines(text: &str, style: &PixelStyle, font: &Font) -> Vec<String> {
    let Ok(f) = font.open() else {
        return text.lines().map(String::from).collect();
    };
    let scaled = f.font.as_scaled(PxScale::from(style.size.max(1.0)));
    let limit = style
        .max_width
        .map(|m| m as f32 - 2.0 * padding(style))
        .filter(|m| *m > 0.0);
    let mut out = Vec::new();
    for para in text.split('\n') {
        let Some(limit) = limit else {
            out.push(para.trim_end().to_string());
            continue;
        };
        let mut cur = String::new();
        for word in para.split_whitespace() {
            let candidate = if cur.is_empty() {
                word.to_string()
            } else {
                format!("{cur} {word}")
            };
            if !cur.is_empty() && f.line_width(&scaled, &candidate) > limit {
                out.push(std::mem::take(&mut cur));
                cur = word.to_string();
            } else {
                cur = candidate;
            }
        }
        out.push(cur);
    }
    out
}

/// Size in pixels of the rendered text (including outline and background padding).
pub fn measure(text: &str, style: &PixelStyle, font: &Font) -> (u32, u32) {
    let Ok(f) = font.open() else { return (0, 0) };
    let scaled = f.font.as_scaled(PxScale::from(style.size.max(1.0)));
    let lines = layout_lines(text, style, font);
    let widest = lines
        .iter()
        .map(|l| f.line_width(&scaled, l))
        .fold(0.0f32, f32::max);
    let line_h = scaled.ascent() - scaled.descent() + scaled.line_gap();
    let spread = (style.line_height - 1.0) * line_h * (lines.len() - 1) as f32;
    let pad = padding(style);
    (
        (widest + 2.0 * pad).ceil().max(1.0) as u32,
        (line_h * lines.len() as f32 - scaled.line_gap() + spread + 2.0 * pad)
            .ceil()
            .max(1.0) as u32,
    )
}

/// "Over" compositing of a straight-alpha color with coverage `a` onto `dst`.
fn over(dst: &mut [f32; 4], rgb: [u8; 4], a: f32) {
    let sa = (rgb[3] as f32 / 255.0) * a.clamp(0.0, 1.0);
    if sa <= 0.0 {
        return;
    }
    let da = dst[3];
    let oa = sa + da * (1.0 - sa);
    for k in 0..3 {
        dst[k] = (rgb[k] as f32 * sa + dst[k] * da * (1.0 - sa)) / oa;
    }
    dst[3] = oa;
}

/// Coverage values, row-major.
struct Mask {
    w: usize,
    h: usize,
    v: Vec<f32>,
}

impl Mask {
    fn new(w: usize, h: usize) -> Mask {
        Mask {
            w,
            h,
            v: vec![0.0; w * h],
        }
    }

    /// Dilated by a disc of radius `r`, with a soft edge over its last half pixel.
    fn dilated(&self, r: f32) -> Mask {
        let ri = r.ceil() as i64;
        let (w, h) = (self.w as i64, self.h as i64);
        // The disc: offsets with their weight.
        let mut disc = Vec::new();
        for dy in -ri..=ri {
            for dx in -ri..=ri {
                let d = ((dx * dx + dy * dy) as f32).sqrt();
                if d <= r + 0.5 {
                    disc.push((dx, dy, (r + 0.5 - d).clamp(0.0, 1.0)));
                }
            }
        }
        let mut out = Mask::new(self.w, self.h);
        for y in 0..h {
            for x in 0..w {
                let m = self.v[(y * w + x) as usize];
                if m <= 0.0 {
                    continue;
                }
                for &(dx, dy, edge) in &disc {
                    let (tx, ty) = (x + dx, y + dy);
                    if tx >= 0 && ty >= 0 && tx < w && ty < h {
                        let o = &mut out.v[(ty * w + tx) as usize];
                        *o = o.max(m * edge);
                    }
                }
            }
        }
        out
    }

    /// Gaussian blur along rows; the transposed result makes a second call blur the columns.
    fn blurred_rows_transposed(&self, kernel: &[f32]) -> Mask {
        let r = kernel.len() / 2;
        let mut out = Mask::new(self.h, self.w);
        for (y, row) in self.v.chunks_exact(self.w).enumerate() {
            for x in 0..self.w {
                let (from, to) = (x.saturating_sub(r), (x + r + 1).min(self.w));
                let k = &kernel[from + r - x..];
                let sum = row[from..to].iter().zip(k).map(|(v, k)| v * k).sum();
                out.v[x * self.h + y] = sum;
            }
        }
        out
    }

    /// The value `dy` pixels above `(x, y)`, between rows in proportion.
    fn above(&self, x: usize, y: usize, dy: f32) -> f32 {
        let at = y as f32 - dy;
        let row = |r: f32| {
            if r < 0.0 || r >= self.h as f32 {
                0.0
            } else {
                self.v[r as usize * self.w + x]
            }
        };
        let part = at - at.floor();
        row(at.floor()) * (1.0 - part) + row(at.floor() + 1.0) * part
    }
}

/// Coverage of the pixel `(x, y)` by a `w`x`h` box with corners of radius `r`.
fn box_coverage(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let r = r.min(w / 2.0).min(h / 2.0);
    if x < 0.0 || y < 0.0 || x >= w || y >= h {
        return 0.0;
    }
    // From the pixel's centre to the box shrunk by the radius: 0 beside the straight edges.
    let dx = (r - (x + 0.5)).max(x + 0.5 - (w - r)).max(0.0);
    let dy = (r - (y + 0.5)).max(y + 0.5 - (h - r)).max(0.0);
    if dx == 0.0 || dy == 0.0 {
        return 1.0;
    }
    (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0)
}

/// Render `text` (lines separated by `\n`, wrapped to `max_width`) to a straight-alpha RGBA
/// image: the text box and what reaches out of it. Drawn from the bottom up: box, shadow,
/// outline, letters.
pub fn render(text: &str, style: &PixelStyle, font: &Font) -> Result<RgbaImage, String> {
    let f = font.open()?;
    let scale = PxScale::from(style.size.max(1.0));
    let scaled = f.font.as_scaled(scale);
    let lines = layout_lines(text, style, font);
    let (box_w, box_h) = measure(text, style, font);
    let pad = padding(style);
    let line_h = (scaled.ascent() - scaled.descent() + scaled.line_gap()) * style.line_height;
    let inner = box_w as f32 - 2.0 * pad;
    // Letters in the coordinates of the text box.
    let mut glyphs = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let lw = f.line_width(&scaled, line);
        let mut x = pad
            + match style.align {
                Align::Left => 0.0,
                Align::Center => (inner - lw) / 2.0,
                Align::Right => inner - lw,
            };
        let baseline = pad + i as f32 * line_h + scaled.ascent();
        let mut prev: Option<GlyphId> = None;
        for c in line.chars() {
            let id = f.font.glyph_id(c);
            if let Some(p) = prev {
                x += f.kern(&scaled, p, id);
            }
            glyphs.extend(
                f.font
                    .outline_glyph(id.with_scale_and_position(scale, point(x, baseline))),
            );
            x += scaled.h_advance(id);
            prev = Some(id);
        }
    }
    let outline = style.outline.filter(|o| o.0 > 0.0);
    let shadow = style.shadow.filter(|s| s.opacity > 0.0);
    // How far the drawing reaches out of the box: left, top, right, bottom.
    let mut out = [0f32; 4];
    if !style.cut {
        let edge = outline.map_or(0.0, |o| o.0.ceil()) + 1.0;
        for g in &glyphs {
            let b = g.px_bounds();
            let ink = [
                -b.min.x,
                -b.min.y,
                b.max.x - box_w as f32,
                b.max.y - box_h as f32,
            ];
            for (side, reach) in ink.into_iter().enumerate() {
                let mut reach = reach + edge;
                if let Some(s) = &shadow {
                    let down = [0.0, -s.dy, 0.0, s.dy][side];
                    reach = reach.max(reach + s.reach() + down.ceil() + 1.0);
                }
                out[side] = out[side].max(reach);
            }
        }
    }
    // Even offsets keep the image's place on the 4:2:0 chroma grid.
    let [left, top, right, bottom] = out.map(|v| (v.ceil() as u32).next_multiple_of(2));
    let (w, h) = (box_w + left + right, box_h + top + bottom);
    if w.saturating_mul(h) > 64_000_000 {
        return Err(format!("text image of {w}x{h} pixels is too large"));
    }
    let mut mask = Mask::new(w as usize, h as usize);
    for g in &glyphs {
        let b = g.px_bounds();
        g.draw(|gx, gy, cov| {
            let px = b.min.x as i64 + gx as i64 + left as i64;
            let py = b.min.y as i64 + gy as i64 + top as i64;
            if px >= 0 && py >= 0 && px < w as i64 && py < h as i64 {
                let m = &mut mask.v[py as usize * w as usize + px as usize];
                *m = (*m + cov).min(1.0);
            }
        });
    }
    let outline = outline.map(|(r, color)| (mask.dilated(r), color));
    let shadow = shadow.map(|s| {
        // The shadow of everything drawn above it.
        let solid = outline.as_ref().map_or(&mask, |(o, _)| o);
        let reach = s.reach() as i64;
        let mut kernel: Vec<f32> = (-reach..=reach)
            .map(|d| (-0.5 * (d as f32 / s.blur.max(1e-3)).powi(2)).exp())
            .collect();
        let sum: f32 = kernel.iter().sum();
        kernel.iter_mut().for_each(|k| *k /= sum);
        let soft = solid
            .blurred_rows_transposed(&kernel)
            .blurred_rows_transposed(&kernel);
        (soft, s)
    });
    let mut px = Vec::with_capacity(mask.v.len() * 4);
    for (i, &m) in mask.v.iter().enumerate() {
        let (x, y) = (i % w as usize, i / w as usize);
        let mut c = [0f32; 4];
        if let Some((bg, _)) = style.background {
            let (bx, by) = (x as f32 - left as f32, y as f32 - top as f32);
            let cover = box_coverage(bx, by, box_w as f32, box_h as f32, style.radius);
            over(&mut c, bg, cover);
        }
        if let Some((soft, s)) = &shadow {
            let a = (soft.above(x, y, s.dy) * s.gain).min(1.0) * s.opacity;
            over(&mut c, [0, 0, 0, 255], a);
        }
        if let Some((o, color)) = &outline {
            over(&mut c, *color, o.v[i]);
        }
        over(&mut c, style.color, m);
        px.extend_from_slice(&[
            c[0].round() as u8,
            c[1].round() as u8,
            c[2].round() as u8,
            (c[3] * 255.0).round() as u8,
        ]);
    }
    Ok(RgbaImage {
        w,
        h,
        left,
        top,
        px,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::LazyLock;

    static BOLD: LazyLock<Font> = LazyLock::new(|| Font::bundled(Weight::Bold));

    fn alpha_rows(img: &RgbaImage, x: u32) -> usize {
        (0..img.h).filter(|&y| img.get(x, y)[3] >= 250).count()
    }

    #[test]
    fn title_geometry() {
        use cinecut_model::project::TitlePos;
        let frame = (1920, 1080);
        let white = [255, 255, 255, 255];
        let (style, x, y, w, h) = title_layout(
            "Hello",
            TitlePos::Bottom,
            &TextStyle::new(0.1, white, None),
            &BOLD,
            frame,
        );
        assert_eq!(style.size, 108.0, "10% of 1080");
        assert!(style.outline.is_some() && style.background.is_none());
        assert_eq!(
            x,
            ((1920 - w as i64) as f64 / 2.0).round() as i64,
            "centred"
        );
        assert_eq!(
            y + h as i64,
            (1080.0f64 * 0.92).round() as i64,
            "bottom edge at 92%"
        );
        let (_, _, y, _, _) = title_layout(
            "Hello",
            TitlePos::Top,
            &TextStyle::new(0.1, white, None),
            &BOLD,
            frame,
        );
        assert_eq!(y, (1080.0f64 * 0.08).round() as i64);
        let (_, x, y, w, h) = title_layout(
            "Hello",
            TitlePos::At { x: 0.25, y: 0.75 },
            &TextStyle::new(0.05, white, Some([0, 0, 0, 255])),
            &BOLD,
            frame,
        );
        assert!(
            (x + w as i64 / 2 - 480).abs() <= 1,
            "box centre at 25% of the width"
        );
        assert!(
            (y + h as i64 / 2 - 810).abs() <= 1,
            "box centre at 75% of the height"
        );
        // Long text wraps inside the 90% title-safe width.
        let long = "word ".repeat(60);
        let (_, x, _, w, _) = title_layout(
            &long,
            TitlePos::Center,
            &TextStyle::new(0.05, white, None),
            &BOLD,
            frame,
        );
        assert!(w <= 1728 && x >= 96, "{x} {w}");
    }

    #[test]
    fn covers_latin_and_cyrillic() {
        assert!(missing_glyphs("Cinecut — Hello, «мир»! Привет, 2026? Ünïcödé", &BOLD).is_empty());
        assert_eq!(missing_glyphs("ok 🎬 ok 🎬", &BOLD), vec!['🎬']);
    }

    #[test]
    fn renders_glyph_coverage_where_the_letters_are() {
        let style = PixelStyle {
            size: 100.0,
            ..Default::default()
        };
        let img = render("I", &style, &BOLD).unwrap();
        // One line: `size` is the font height (ascender to descender).
        assert_eq!(img.h, 100, "{}x{}", img.w, img.h);
        // The vertical stem: some columns are opaque over most of the cap height (~60 px).
        let best = (0..img.w).map(|x| alpha_rows(&img, x)).max().unwrap();
        assert!(best >= 50, "stem rows {best}");
        // Fill color is white; corners are transparent.
        let stem_x = (0..img.w).max_by_key(|&x| alpha_rows(&img, x)).unwrap();
        let mid = (0..img.h).find(|&y| img.get(stem_x, y)[3] == 255).unwrap() + 10;
        assert_eq!(img.get(stem_x, mid), [255, 255, 255, 255]);
        assert_eq!(img.get(0, 0)[3], 0);
        assert_eq!(img.get(img.w - 1, img.h - 1)[3], 0);
    }

    #[test]
    fn size_scales_and_kerning_applies() {
        let s = |size| PixelStyle {
            size,
            ..Default::default()
        };
        let (w1, h1) = measure("Cinecut", &s(40.0), &BOLD);
        let (w2, h2) = measure("Cinecut", &s(80.0), &BOLD);
        assert!((w2 as i64 - 2 * w1 as i64).abs() <= 2, "{w1} {w2}");
        assert!((h2 as i64 - 2 * h1 as i64).abs() <= 2, "{h1} {h2}");
        // "AV" is kerned tighter than the sum of its letters.
        let av = measure("AV", &s(100.0), &BOLD).0;
        let a = measure("A", &s(100.0), &BOLD).0;
        let v = measure("V", &s(100.0), &BOLD).0;
        assert!(av < a + v, "AV {av} vs A {a} + V {v}");
        let f = BOLD.open().unwrap();
        let k = |x: char, y: char| f.kern_units(f.font.glyph_id(x), f.font.glyph_id(y));
        assert!(k('A', 'V') < -100, "AV {}", k('A', 'V'));
        assert!(k('T', 'o') < -100, "To {}", k('T', 'o'));
        assert_eq!(k('H', 'H'), 0);
    }

    #[test]
    fn outline_and_background() {
        let style = PixelStyle {
            size: 80.0,
            color: [255, 255, 255, 255],
            outline: Some((4.0, [0, 0, 0, 255])),
            background: None,
            ..Default::default()
        };
        let img = render("O", &style, &BOLD).unwrap();
        // Scanning the middle row from the left: transparent, then black outline, then white.
        let y = img.h / 2;
        let row: Vec<[u8; 4]> = (0..img.w).map(|x| img.get(x, y)).collect();
        let first = row.iter().position(|p| p[3] >= 250).unwrap();
        assert_eq!(
            &row[first][..3],
            &[0, 0, 0],
            "outline first: {:?}",
            &row[..first + 8]
        );
        assert!(row.contains(&[255, 255, 255, 255]), "white fill");
        assert_eq!(row[0][3], 0);
        let boxed = render(
            "O",
            &PixelStyle {
                background: Some(([16, 32, 64, 200], 10.0)),
                ..style
            },
            &BOLD,
        )
        .unwrap();
        assert_eq!(
            boxed.get(0, 0),
            [16, 32, 64, 200],
            "box color in the corner"
        );
        assert_eq!(
            (boxed.w - img.w, boxed.h - img.h),
            (20, 20),
            "10 px padding each side"
        );
    }

    #[test]
    fn wraps_and_aligns_lines() {
        let style = PixelStyle {
            size: 40.0,
            max_width: Some(300),
            ..Default::default()
        };
        let lines = layout_lines("the quick brown fox jumps over the lazy dog", &style, &BOLD);
        assert!(lines.len() >= 3, "{lines:?}");
        let f = BOLD.open().unwrap();
        let scaled = f.font.as_scaled(PxScale::from(40.0));
        assert!(
            lines.iter().all(|l| f.line_width(&scaled, l) <= 300.0),
            "{lines:?}"
        );
        assert_eq!(
            lines.join(" "),
            "the quick brown fox jumps over the lazy dog"
        );
        assert_eq!(
            layout_lines("a\nb", &PixelStyle::default(), &BOLD),
            vec!["a", "b"]
        );
        // A short line is centred / left-aligned under a long one.
        let first_col = |align| {
            let img = render(
                "WWWWWW\nI",
                &PixelStyle {
                    size: 40.0,
                    align,
                    ..Default::default()
                },
                &BOLD,
            )
            .unwrap();
            let y = img.h * 3 / 4;
            (0..img.w).find(|&x| img.get(x, y)[3] > 128).unwrap()
        };
        assert!(first_col(Align::Center) > first_col(Align::Left) + 40);
        assert!(first_col(Align::Right) > first_col(Align::Center) + 40);
    }

    /// FNV-1a-64 of an image: its size, then its pixels.
    fn hash(img: &RgbaImage) -> u64 {
        let size = [img.w.to_le_bytes(), img.h.to_le_bytes()].concat();
        cinecut_model::project::fnv1a64(&[size, img.px.clone()].concat())
    }

    /// Titles drawn by 0.4.1 (before styles existed) stay the same pixel for pixel, at the
    /// same place. The values were recorded with that version.
    #[test]
    fn classic_titles_do_not_change() {
        use cinecut_model::project::TitlePos::{At, Bottom, Center, Top};
        let white = [255, 255, 255, 255];
        let cases = [
            (
                "А бегать начинаешь —\nвроде неплохо",
                Bottom,
                0.07,
                white,
                None,
                (1920, 1080),
            ),
            (
                "Hello, AVATAR «мир» №5",
                Center,
                0.07,
                [255, 214, 10, 255],
                None,
                (640, 360),
            ),
            (
                "Tomorrow ёЁйЙщЩ „“",
                Top,
                0.055,
                white,
                Some([0, 0, 0, 170]),
                (1920, 1080),
            ),
            (
                "the quick brown fox jumps over the lazy dog",
                At { x: 0.5, y: 0.75 },
                0.05,
                white,
                Some([255, 0, 255, 255]),
                (1080, 1920),
            ),
        ];
        let got: Vec<(i64, i64, u64)> = cases
            .iter()
            .map(|&(text, pos, size, color, bg, frame)| {
                let (style, x, y, w, h) =
                    title_layout(text, pos, &TextStyle::new(size, color, bg), &BOLD, frame);
                let img = render(text, &style, &BOLD).unwrap();
                assert_eq!((img.w, img.h), (w, h));
                (x, y, hash(&img))
            })
            .collect();
        assert_eq!(
            got,
            vec![
                (597, 833, 314050658502423079),
                (187, 166, 16411626976411505674),
                (678, 86, 9115764565305532520),
                (55, 1320, 8815692501115127301),
            ]
        );
    }

    #[test]
    fn weights_have_their_own_glyphs_and_widths() {
        let style = PixelStyle {
            size: 100.0,
            ..Default::default()
        };
        let mut last = 0;
        for w in [
            Weight::Regular,
            Weight::Medium,
            Weight::Semibold,
            Weight::Bold,
        ] {
            let font = Font::bundled(w);
            let text = "А бегать начинаешь — ёЁйЙщЩ № „“«»";
            assert!(missing_glyphs(text, &font).is_empty(), "{}", font.name());
            let (width, _) = measure(text, &style, &font);
            assert!(width > last, "{} is wider: {width} > {last}", font.name());
            last = width;
            // Each weight kerns with its own table.
            let f = font.open().unwrap();
            assert!(
                f.kern_units(f.font.glyph_id('A'), f.font.glyph_id('V')) < -100,
                "{}",
                font.name()
            );
        }
    }

    /// A font collection of whole font files: their tables stay where they are in the file,
    /// so table offsets are shifted by where each file lands.
    fn collection(fonts: &[&[u8]]) -> Vec<u8> {
        let u32_at = |d: &[u8], i: usize| u32::from_be_bytes(d[i..i + 4].try_into().unwrap());
        let mut out = b"ttcf\0\x01\0\0".to_vec();
        out.extend((fonts.len() as u32).to_be_bytes());
        let mut at = 12 + 4 * fonts.len();
        for f in fonts {
            out.extend((at as u32).to_be_bytes());
            at += f.len();
        }
        for f in fonts {
            let base = out.len() as u32;
            let mut f = f.to_vec();
            let tables = u16::from_be_bytes([f[4], f[5]]) as usize;
            for t in 0..tables {
                let i = 12 + 16 * t + 8;
                let moved = u32_at(&f, i) + base;
                f[i..i + 4].copy_from_slice(&moved.to_be_bytes());
            }
            out.extend(f);
        }
        out
    }

    #[test]
    fn font_files_and_collections_by_face() {
        let bytes = |w| Font::bundled(w).data.into_owned();
        let (regular, medium) = (bytes(Weight::Regular), bytes(Weight::Medium));
        let name = |s: &str| FaceChoice::Name(s.into());
        // A single font needs no face; its own name is accepted, another is an error.
        let one = Font::parse(medium.clone(), None).unwrap();
        assert_eq!((one.name(), one.index()), ("Inter Medium", 0));
        assert!(Font::parse(medium.clone(), Some(&name("medium"))).is_ok());
        let e = Font::parse(medium.clone(), Some(&name("Bold"))).unwrap_err();
        assert!(
            e.contains("no face named \"Bold\"") && e.contains("Inter Medium"),
            "{e}"
        );

        let ttc = collection(&[&regular, &medium, &medium]);
        let e = Font::parse(ttc.clone(), None).unwrap_err();
        assert!(
            e.contains("3 faces") && e.contains("1 \"Inter Medium\""),
            "{e}"
        );
        let e = Font::parse(ttc.clone(), Some(&name("Medium"))).unwrap_err();
        assert!(e.contains("2 faces are named"), "{e}");
        let e = Font::parse(ttc.clone(), Some(&FaceChoice::Index(3))).unwrap_err();
        assert!(e.contains("no face number 3"), "{e}");
        let ttc = collection(&[&regular, &medium]);
        let face = Font::parse(ttc.clone(), Some(&name("Medium"))).unwrap();
        assert_eq!(face.index(), 1);
        // The chosen face is what is drawn, kerning included.
        let style = PixelStyle {
            size: 60.0,
            ..Default::default()
        };
        let draw = |f: &Font| render("AVTo Привет", &style, f).unwrap();
        assert_eq!(draw(&face), draw(&Font::bundled(Weight::Medium)));
        assert_ne!(
            draw(&face),
            draw(&Font::parse(ttc, Some(&FaceChoice::Index(0))).unwrap())
        );
        assert!(
            Font::parse(b"not a font".to_vec(), None)
                .unwrap_err()
                .contains("not a usable font")
        );
    }

    fn styled(change: impl Fn(&mut TextStyle)) -> TextStyle {
        let mut s = TextStyle::new(0.1, [255; 4], None);
        s.look.outline = Some(0.0);
        change(&mut s);
        s
    }

    /// A title drawn in a 1920x1080 frame: the image, its place and the text box.
    fn draw(text: &str, style: &TextStyle) -> (RgbaImage, i64, i64, (i64, i64, u32, u32)) {
        use cinecut_model::project::TitlePos::Bottom;
        let (px, x, y, w, h) = title_layout(text, Bottom, style, &BOLD, (1920, 1080));
        let img = render(text, &px, &BOLD).unwrap();
        let at = (x - img.left as i64, y - img.top as i64);
        (img, at.0, at.1, (x, y, w, h))
    }

    /// Alpha at a frame pixel.
    fn alpha((img, x, y, _): &(RgbaImage, i64, i64, (i64, i64, u32, u32)), fx: i64, fy: i64) -> u8 {
        let (px, py) = (fx - x, fy - y);
        if px < 0 || py < 0 || px >= img.w as i64 || py >= img.h as i64 {
            return 0;
        }
        img.get(px as u32, py as u32)[3]
    }

    #[test]
    fn plain_letters_have_nothing_around_them() {
        // "j" and "Й" reach out of the text box; nothing of them is cut.
        let d = draw("jЙl", &styled(|_| {}));
        let white =
            d.0.px
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] == 0 || p[..3] == [255; 3]);
        assert!(white, "only the letters' own color");
        let f = BOLD.open().unwrap();
        let scale = PxScale::from(108.0);
        let gap_x = d.3.0 + f.font.as_scaled(scale).h_advance(f.font.glyph_id('j')) as i64;
        let empty = (d.2..d.2 + d.0.h as i64)
            .filter(|&y| alpha(&d, gap_x, y) == 0)
            .count();
        assert_eq!(empty, d.0.h as usize, "nothing between the letters");
        for (edge, clear) in [
            ("left", (0..d.0.h).all(|y| d.0.get(0, y)[3] == 0)),
            ("bottom", (0..d.0.w).all(|x| d.0.get(x, d.0.h - 1)[3] < 255)),
        ] {
            assert!(clear, "{edge} edge cuts a letter");
        }
    }

    #[test]
    fn a_shadow_fades_out_and_never_moves_the_letters() {
        let text = "Привет, мир\nдва";
        let plain = draw(text, &styled(|_| {}));
        let soft = draw(text, &styled(|s| s.look.shadow = Some(Shadow::SOFT)));
        assert_eq!(plain.3, soft.3, "the text box is the same");
        // Every fully covered pixel of the letters is the same white pixel.
        let (img, x, y, _) = &plain;
        let mut letters = 0;
        for py in 0..img.h {
            for px in 0..img.w {
                if img.get(px, py)[3] == 255 {
                    let (sx, sy) = (x + px as i64 - soft.1, y + py as i64 - soft.2);
                    assert_eq!(soft.0.get(sx as u32, sy as u32), [255; 4]);
                    letters += 1;
                }
            }
        }
        assert!(letters > 1000);
        // Outside the letters it is black, visible, and gone at every edge of the image.
        let s = &soft.0;
        let edges = (0..s.w)
            .flat_map(|x| [(x, 0), (x, s.h - 1)])
            .chain((0..s.h).flat_map(|y| [(0, y), (s.w - 1, y)]));
        assert!(
            edges.into_iter().all(|(x, y)| s.get(x, y)[3] <= 1),
            "cut at an edge"
        );
        // Below the last baseline, going down from the middle of a letter: never darker again.
        let (bx, by, bw, bh) = soft.3;
        let column: Vec<u8> = (by + bh as i64 - 20..by + bh as i64 + 30)
            .map(|y| alpha(&soft, bx + bw as i64 / 2, y))
            .collect();
        let top = column.iter().max().unwrap();
        let from = column.iter().position(|a| a == top).unwrap();
        assert!(*top > 20, "{column:?}");
        assert!(
            column[from..].windows(2).all(|w| w[1] <= w[0]),
            "{column:?}"
        );
        assert!(
            column[from..].windows(2).all(|w| w[0] - w[1] < 20),
            "no hard step: {column:?}"
        );
    }

    #[test]
    fn boxes_have_round_corners_and_lines_their_distance() {
        let boxed = |f: fn(&mut TextStyle)| {
            draw(
                "a\nb",
                &styled(|s| {
                    s.bg = Some([10, 20, 30, 200]);
                    f(s)
                }),
            )
        };
        let sharp = boxed(|_| {});
        let round = boxed(|s| s.look.radius = Some(0.25));
        assert_eq!(sharp.3, round.3);
        let (x, y, w, h) = round.3;
        assert_eq!(
            (alpha(&sharp, x, y), alpha(&round, x, y)),
            (200, 0),
            "corner"
        );
        for (px, py) in [(x + w as i64 / 2, y), (x, y + h as i64 / 2)] {
            assert_eq!(alpha(&round, px, py), 200, "straight edges reach the box");
        }
        // Less padding makes the box smaller by twice the difference on each axis.
        let tight = boxed(|s| s.look.padding = Some(0.1));
        let less = (2.0f64 * 0.15 * 108.0).round() as i64;
        assert!(
            (w as i64 - tight.3.2 as i64 - less).abs() <= 1,
            "{:?}",
            tight.3
        );
        // Two lines at 1.5: half a line taller. The bottom edge stays at the margin.
        let tall = boxed(|s| s.look.line_height = Some(1.5));
        assert!(
            (tall.3.3 as i64 - h as i64 - 54).abs() <= 2,
            "{:?} {h}",
            tall.3
        );
        assert_eq!(tall.3.1 + tall.3.3 as i64, y + h as i64);
        let high = boxed(|s| s.look.margin = Some(0.3));
        assert_eq!(high.3.1 + h as i64, 756, "bottom edge at 70% of 1080");
    }
}
