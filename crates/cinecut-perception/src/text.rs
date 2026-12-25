//! Text rasterization for titles and subtitles, with a bundled font: Inter 4.1 Bold (SIL Open
//! Font License 1.1, `assets/fonts/`). Glyphs are rasterized with `ab_glyph` (coverage
//! anti-aliasing); pair kerning comes from the font's OpenType `kern` feature (GPOS pair
//! adjustments, read with `ttf-parser`). Lines are laid out left to right without complex
//! shaping (no ligatures or mark positioning), so
//! scripts that need it (Arabic, Indic) and right-to-left text are not supported, and
//! characters the font lacks are reported by `missing_glyphs`. The 5x7 bitmap font in `image`
//! stays for diagnostic labels on sheets.
//!
//! Output is straight-alpha RGBA (`RgbaImage`), for overlaying on video.

use ab_glyph::{Font, FontRef, GlyphId, PxScale, ScaleFont, point};
use cinecut_core::text::TextStyle;
use std::sync::OnceLock;
use ttf_parser::gpos::{PairAdjustment, PositioningSubtable};

/// Name and version of the bundled font, recorded with rendered text.
pub const FONT_NAME: &str = "Inter 4.1 Bold";
static FONT_DATA: &[u8] = include_bytes!("../../../assets/fonts/Inter-Bold.ttf");

/// Straight-alpha RGBA image, row-major.
#[derive(Debug, Clone, PartialEq)]
pub struct RgbaImage {
    pub w: u32,
    pub h: u32,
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

#[derive(Debug, Clone, PartialEq)]
pub struct PixelStyle {
    /// Font height in pixels (ascender to descender).
    pub size: f32,
    pub color: [u8; 4],
    /// Outline width in pixels and color (drawn under the fill).
    pub outline: Option<(f32, [u8; 4])>,
    /// Background box color and its padding in pixels around the text.
    pub background: Option<([u8; 4], f32)>,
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
            background: None,
            align: Align::Center,
            max_width: None,
        }
    }
}

/// The text style, size and top-left position of a title in a frame of `w`x`h` pixels: font
/// height = `size`·h, wrapped to the 90 % title-safe width, centred; a box (padding 25 % of
/// the font height) when `bg` is set, otherwise a dark outline (6 %).
pub fn title_layout(
    text: &str,
    pos: cinecut_core::project::TitlePos,
    look: &TextStyle,
    (w, h): (u32, u32),
) -> (PixelStyle, i64, i64, u32, u32) {
    use cinecut_core::project::TitlePos;
    let TextStyle { size, color, bg } = *look;
    let px = (size * h as f64).max(1.0) as f32;
    let style = PixelStyle {
        size: px,
        color,
        outline: bg
            .is_none()
            .then_some(((px * 0.06).max(1.0), [0, 0, 0, 200])),
        background: bg.map(|b| (b, px * 0.25)),
        align: Align::Center,
        max_width: Some((w as f64 * 0.9) as u32),
    };
    let (bw, bh) = measure(text, &style);
    let (fw, fh) = (w as f64, h as f64);
    let center_x = ((fw - bw as f64) / 2.0).round() as i64;
    let (x, y) = match pos {
        TitlePos::Center => (center_x, ((fh - bh as f64) / 2.0).round() as i64),
        TitlePos::Top => (center_x, (fh * 0.08).round() as i64),
        TitlePos::Bottom => (center_x, (fh * 0.92 - bh as f64).round() as i64),
        TitlePos::At { x, y } => (
            (x * fw - bw as f64 / 2.0).round() as i64,
            (y * fh - bh as f64 / 2.0).round() as i64,
        ),
    };
    (style, x, y, bw, bh)
}

fn font() -> Result<FontRef<'static>, String> {
    FontRef::try_from_slice(FONT_DATA).map_err(|e| format!("bundled font: {e}"))
}

/// Pair-adjustment subtables of the lookups behind the font's `kern` feature, in lookup
/// order (all scripts; the bundled font is Latin/Greek/Cyrillic).
fn kern_lookups() -> &'static [Vec<PairAdjustment<'static>>] {
    static KERN: OnceLock<Vec<Vec<PairAdjustment<'static>>>> = OnceLock::new();
    KERN.get_or_init(|| {
        let Ok(face) = ttf_parser::Face::parse(FONT_DATA, 0) else {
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
    })
}

/// Kerning between two glyphs in font units: per lookup, the first subtable that covers the
/// pair applies; lookups add up.
fn kern_units(a: GlyphId, b: GlyphId) -> i32 {
    let (a, b) = (ttf_parser::GlyphId(a.0), ttf_parser::GlyphId(b.0));
    let mut total = 0;
    for subtables in kern_lookups() {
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
fn kern<F: Font>(scaled: &ab_glyph::PxScaleFont<&F>, a: GlyphId, b: GlyphId) -> f32 {
    match kern_units(a, b) {
        0 => scaled.kern(a, b),
        units => units as f32 * scaled.h_scale_factor(),
    }
}

/// Visible characters of `text` the bundled font has no glyph for (first occurrence order).
pub fn missing_glyphs(text: &str) -> Vec<char> {
    let Ok(f) = font() else {
        return text.chars().collect();
    };
    let mut out = Vec::new();
    for c in text.chars() {
        if !c.is_whitespace() && !c.is_control() && f.glyph_id(c) == GlyphId(0) && !out.contains(&c)
        {
            out.push(c);
        }
    }
    out
}

fn line_width<F: Font>(scaled: &ab_glyph::PxScaleFont<&F>, line: &str) -> f32 {
    let mut w = 0.0;
    let mut prev: Option<GlyphId> = None;
    for c in line.chars() {
        let id = scaled.glyph_id(c);
        if let Some(p) = prev {
            w += kern(scaled, p, id);
        }
        w += scaled.h_advance(id);
        prev = Some(id);
    }
    w
}

fn padding(style: &PixelStyle) -> f32 {
    style.outline.map(|o| o.0.max(0.0)).unwrap_or(0.0)
        + style.background.map(|b| b.1.max(0.0)).unwrap_or(0.0)
}

/// Lines of `text` after splitting at `\n` and wrapping to `style.max_width` (a single word
/// wider than the limit stays on its own line).
pub fn layout_lines(text: &str, style: &PixelStyle) -> Vec<String> {
    let Ok(f) = font() else {
        return text.lines().map(String::from).collect();
    };
    let scaled = f.as_scaled(PxScale::from(style.size.max(1.0)));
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
            if !cur.is_empty() && line_width(&scaled, &candidate) > limit {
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
pub fn measure(text: &str, style: &PixelStyle) -> (u32, u32) {
    let Ok(f) = font() else { return (0, 0) };
    let scaled = f.as_scaled(PxScale::from(style.size.max(1.0)));
    let lines = layout_lines(text, style);
    let widest = lines
        .iter()
        .map(|l| line_width(&scaled, l))
        .fold(0.0f32, f32::max);
    let line_h = scaled.ascent() - scaled.descent() + scaled.line_gap();
    let pad = padding(style);
    (
        (widest + 2.0 * pad).ceil().max(1.0) as u32,
        (line_h * lines.len() as f32 - scaled.line_gap() + 2.0 * pad)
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

/// Render `text` (lines separated by `\n`, wrapped to `max_width`) to a straight-alpha RGBA
/// image just large enough for it.
pub fn render(text: &str, style: &PixelStyle) -> Result<RgbaImage, String> {
    let f = font()?;
    let scale = PxScale::from(style.size.max(1.0));
    let scaled = f.as_scaled(scale);
    let lines = layout_lines(text, style);
    let (w, h) = measure(text, style);
    if w.saturating_mul(h) > 64_000_000 {
        return Err(format!("text image of {w}x{h} pixels is too large"));
    }
    let pad = padding(style);
    let line_h = scaled.ascent() - scaled.descent() + scaled.line_gap();
    let inner = w as f32 - 2.0 * pad;
    let mut mask = vec![0f32; w as usize * h as usize];
    for (i, line) in lines.iter().enumerate() {
        let lw = line_width(&scaled, line);
        let mut x = pad
            + match style.align {
                Align::Left => 0.0,
                Align::Center => (inner - lw) / 2.0,
                Align::Right => inner - lw,
            };
        let baseline = pad + i as f32 * line_h + scaled.ascent();
        let mut prev: Option<GlyphId> = None;
        for c in line.chars() {
            let id = f.glyph_id(c);
            if let Some(p) = prev {
                x += kern(&scaled, p, id);
            }
            if let Some(og) = f.outline_glyph(id.with_scale_and_position(scale, point(x, baseline)))
            {
                let b = og.px_bounds();
                og.draw(|gx, gy, cov| {
                    let px = b.min.x as i64 + gx as i64;
                    let py = b.min.y as i64 + gy as i64;
                    if px >= 0 && py >= 0 && (px as u32) < w && (py as u32) < h {
                        let m = &mut mask[py as usize * w as usize + px as usize];
                        *m = (*m + cov).min(1.0);
                    }
                });
            }
            x += scaled.h_advance(id);
            prev = Some(id);
        }
    }
    // Outline: the coverage dilated by a disc of the outline radius.
    let outline = style.outline.filter(|o| o.0 > 0.0).map(|(r, color)| {
        let ri = r.ceil() as i64;
        let mut out = vec![0f32; mask.len()];
        for y in 0..h as i64 {
            for x in 0..w as i64 {
                let mut m = 0f32;
                for dy in -ri..=ri {
                    for dx in -ri..=ri {
                        let d = ((dx * dx + dy * dy) as f32).sqrt();
                        if d > r + 0.5 {
                            continue;
                        }
                        let (sx, sy) = (x + dx, y + dy);
                        if sx < 0 || sy < 0 || sx >= w as i64 || sy >= h as i64 {
                            continue;
                        }
                        // Soft edge over the last half pixel of the radius.
                        let edge = (r + 0.5 - d).clamp(0.0, 1.0);
                        m = m.max(mask[sy as usize * w as usize + sx as usize] * edge);
                    }
                }
                out[y as usize * w as usize + x as usize] = m;
            }
        }
        (out, color)
    });
    let mut px = Vec::with_capacity(mask.len() * 4);
    for (i, &m) in mask.iter().enumerate() {
        let mut c = [0f32; 4];
        if let Some((bg, _)) = style.background {
            over(&mut c, bg, 1.0);
        }
        if let Some((o, color)) = &outline {
            over(&mut c, *color, o[i]);
        }
        over(&mut c, style.color, m);
        px.extend_from_slice(&[
            c[0].round() as u8,
            c[1].round() as u8,
            c[2].round() as u8,
            (c[3] * 255.0).round() as u8,
        ]);
    }
    Ok(RgbaImage { w, h, px })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha_rows(img: &RgbaImage, x: u32) -> usize {
        (0..img.h).filter(|&y| img.get(x, y)[3] >= 250).count()
    }

    #[test]
    fn title_geometry() {
        use cinecut_core::project::TitlePos;
        let frame = (1920, 1080);
        let white = [255, 255, 255, 255];
        let (style, x, y, w, h) = title_layout(
            "Hello",
            TitlePos::Bottom,
            &TextStyle::new(0.1, white, None),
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
            frame,
        );
        assert_eq!(y, (1080.0f64 * 0.08).round() as i64);
        let (_, x, y, w, h) = title_layout(
            "Hello",
            TitlePos::At { x: 0.25, y: 0.75 },
            &TextStyle::new(0.05, white, Some([0, 0, 0, 255])),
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
            frame,
        );
        assert!(w <= 1728 && x >= 96, "{x} {w}");
    }

    #[test]
    fn covers_latin_and_cyrillic() {
        assert!(missing_glyphs("Cinecut — Hello, «мир»! Привет, 2026? Ünïcödé").is_empty());
        assert_eq!(missing_glyphs("ok 🎬 ok 🎬"), vec!['🎬']);
    }

    #[test]
    fn renders_glyph_coverage_where_the_letters_are() {
        let style = PixelStyle {
            size: 100.0,
            ..Default::default()
        };
        let img = render("I", &style).unwrap();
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
        let (w1, h1) = measure("Cinecut", &s(40.0));
        let (w2, h2) = measure("Cinecut", &s(80.0));
        assert!((w2 as i64 - 2 * w1 as i64).abs() <= 2, "{w1} {w2}");
        assert!((h2 as i64 - 2 * h1 as i64).abs() <= 2, "{h1} {h2}");
        // "AV" is kerned tighter than the sum of its letters.
        let av = measure("AV", &s(100.0)).0;
        let a = measure("A", &s(100.0)).0;
        let v = measure("V", &s(100.0)).0;
        assert!(av < a + v, "AV {av} vs A {a} + V {v}");
        let f = font().unwrap();
        let k = |x: char, y: char| kern_units(f.glyph_id(x), f.glyph_id(y));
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
        let img = render("O", &style).unwrap();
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
        let lines = layout_lines("the quick brown fox jumps over the lazy dog", &style);
        assert!(lines.len() >= 3, "{lines:?}");
        let f = font().unwrap();
        let scaled = f.as_scaled(PxScale::from(40.0));
        assert!(
            lines.iter().all(|l| line_width(&scaled, l) <= 300.0),
            "{lines:?}"
        );
        assert_eq!(
            lines.join(" "),
            "the quick brown fox jumps over the lazy dog"
        );
        assert_eq!(layout_lines("a\nb", &PixelStyle::default()), vec!["a", "b"]);
        // A short line is centred / left-aligned under a long one.
        let first_col = |align| {
            let img = render(
                "WWWWWW\nI",
                &PixelStyle {
                    size: 40.0,
                    align,
                    ..Default::default()
                },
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
        cinecut_core::project::fnv1a64(&[size, img.px.clone()].concat())
    }

    /// Titles drawn by 0.4.1 (before styles existed) stay the same pixel for pixel, at the
    /// same place. The values were recorded with that version.
    #[test]
    fn classic_titles_do_not_change() {
        use cinecut_core::project::TitlePos::{At, Bottom, Center, Top};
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
                    title_layout(text, pos, &TextStyle::new(size, color, bg), frame);
                let img = render(text, &style).unwrap();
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
}
