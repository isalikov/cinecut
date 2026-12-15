//! A minimal RGB raster with an original 5x7 bitmap font, enough to compose labelled contact
//! sheets and waveform plots without native text-rendering dependencies.

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    /// Packed RGB, row-major.
    pub px: Vec<u8>,
}

pub type Rgb = [u8; 3];

pub const BG: Rgb = [24, 24, 28];
pub const PANEL: Rgb = [40, 40, 46];
pub const TEXT: Rgb = [236, 236, 236];
pub const ACCENT: Rgb = [255, 204, 64];
pub const DIM: Rgb = [150, 150, 160];

impl Image {
    pub fn new(w: u32, h: u32, color: Rgb) -> Image {
        let mut px = Vec::with_capacity(w as usize * h as usize * 3);
        for _ in 0..(w as usize * h as usize) {
            px.extend_from_slice(&color);
        }
        Image { w, h, px }
    }

    /// Wrap raw RGB24 bytes. Returns `None` when the length does not match.
    pub fn from_rgb(w: u32, h: u32, px: Vec<u8>) -> Option<Image> {
        (px.len() == w as usize * h as usize * 3).then_some(Image { w, h, px })
    }

    #[inline]
    pub fn set(&mut self, x: i64, y: i64, c: Rgb) {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return;
        }
        let i = (y as usize * self.w as usize + x as usize) * 3;
        self.px[i..i + 3].copy_from_slice(&c);
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> Rgb {
        let i = (y as usize * self.w as usize + x as usize) * 3;
        [self.px[i], self.px[i + 1], self.px[i + 2]]
    }

    pub fn fill_rect(&mut self, x: i64, y: i64, w: i64, h: i64, c: Rgb) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w as i64);
        let y1 = (y + h).min(self.h as i64);
        for yy in y0..y1 {
            for xx in x0..x1 {
                let i = (yy as usize * self.w as usize + xx as usize) * 3;
                self.px[i..i + 3].copy_from_slice(&c);
            }
        }
    }

    /// Blend a rectangle with `c` at `alpha` (0..=255).
    pub fn tint_rect(&mut self, x: i64, y: i64, w: i64, h: i64, c: Rgb, alpha: u8) {
        let a = alpha as u32;
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w as i64);
        let y1 = (y + h).min(self.h as i64);
        for yy in y0..y1 {
            for xx in x0..x1 {
                let i = (yy as usize * self.w as usize + xx as usize) * 3;
                for k in 0..3 {
                    let v = (self.px[i + k] as u32 * (255 - a) + c[k] as u32 * a) / 255;
                    self.px[i + k] = v as u8;
                }
            }
        }
    }

    pub fn blit(&mut self, src: &Image, x: i64, y: i64) {
        for sy in 0..src.h as i64 {
            let dy = y + sy;
            if dy < 0 || dy >= self.h as i64 {
                continue;
            }
            let sx0 = (-x).max(0);
            let sx1 = (src.w as i64).min(self.w as i64 - x);
            if sx1 <= sx0 {
                continue;
            }
            let s = (sy as usize * src.w as usize + sx0 as usize) * 3;
            let e = (sy as usize * src.w as usize + sx1 as usize) * 3;
            let d = (dy as usize * self.w as usize + (x + sx0) as usize) * 3;
            self.px[d..d + (e - s)].copy_from_slice(&src.px[s..e]);
        }
    }

    /// Bilinear resize (used for occasional fitting; frames normally arrive pre-scaled).
    pub fn resize(&self, w: u32, h: u32) -> Image {
        let w = w.max(1);
        let h = h.max(1);
        let mut out = Image::new(w, h, [0, 0, 0]);
        let sx = self.w as f32 / w as f32;
        let sy = self.h as f32 / h as f32;
        for y in 0..h {
            let fy = ((y as f32 + 0.5) * sy - 0.5).clamp(0.0, (self.h - 1) as f32);
            let y0 = fy.floor() as u32;
            let y1 = (y0 + 1).min(self.h - 1);
            let ty = fy - y0 as f32;
            for x in 0..w {
                let fx = ((x as f32 + 0.5) * sx - 0.5).clamp(0.0, (self.w - 1) as f32);
                let x0 = fx.floor() as u32;
                let x1 = (x0 + 1).min(self.w - 1);
                let tx = fx - x0 as f32;
                let (a, b, c, d) = (
                    self.get(x0, y0),
                    self.get(x1, y0),
                    self.get(x0, y1),
                    self.get(x1, y1),
                );
                let mut px = [0u8; 3];
                for k in 0..3 {
                    let top = a[k] as f32 * (1.0 - tx) + b[k] as f32 * tx;
                    let bot = c[k] as f32 * (1.0 - tx) + d[k] as f32 * tx;
                    px[k] = (top * (1.0 - ty) + bot * ty).round() as u8;
                }
                out.set(x as i64, y as i64, px);
            }
        }
        out
    }

    pub fn hline(&mut self, x0: i64, x1: i64, y: i64, c: Rgb) {
        self.fill_rect(x0.min(x1), y, (x1 - x0).abs() + 1, 1, c);
    }

    pub fn vline(&mut self, x: i64, y0: i64, y1: i64, c: Rgb) {
        self.fill_rect(x, y0.min(y1), 1, (y1 - y0).abs() + 1, c);
    }

    pub fn rect_outline(&mut self, x: i64, y: i64, w: i64, h: i64, c: Rgb) {
        self.hline(x, x + w - 1, y, c);
        self.hline(x, x + w - 1, y + h - 1, c);
        self.vline(x, y, y + h - 1, c);
        self.vline(x + w - 1, y, y + h - 1, c);
    }

    /// Draw text with the built-in font at integer `scale`. Returns the drawn width.
    pub fn text(&mut self, x: i64, y: i64, s: &str, scale: u32, c: Rgb) -> u32 {
        let sc = scale.max(1) as i64;
        let mut cx = x;
        for ch in s.chars() {
            let g = glyph(ch);
            for (row, bits) in g.iter().enumerate() {
                for col in 0..5 {
                    if bits & (0x10 >> col) != 0 {
                        self.fill_rect(cx + col * sc, y + row as i64 * sc, sc, sc, c);
                    }
                }
            }
            cx += 6 * sc;
        }
        (cx - x) as u32
    }

    /// Text over a dark box for legibility on top of footage.
    pub fn label(&mut self, x: i64, y: i64, s: &str, scale: u32, fg: Rgb, bg: Rgb) {
        let w = text_width(s, scale) as i64;
        let pad = scale as i64 * 2;
        self.fill_rect(
            x,
            y,
            w + pad * 2,
            GLYPH_H as i64 * scale as i64 + pad * 2,
            bg,
        );
        self.text(x + pad, y + pad, s, scale, fg);
    }
}

pub const GLYPH_W: u32 = 6;
pub const GLYPH_H: u32 = 7;

pub fn text_width(s: &str, scale: u32) -> u32 {
    (s.chars().count() as u32 * GLYPH_W * scale.max(1)).saturating_sub(scale.max(1))
}

/// Truncate `s` to fit `max_px` at `scale`, marking the cut with `~`.
pub fn fit_text(s: &str, scale: u32, max_px: u32) -> String {
    let per = GLYPH_W * scale.max(1);
    let max_chars = ((max_px + scale) / per).max(1) as usize;
    let n = s.chars().count();
    if n <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('~');
    out
}

/// 5x7 glyph rows, bit 4 = leftmost pixel. Lowercase renders as uppercase; unknown
/// characters render as '?'.
fn glyph(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x11, 0x0A, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        ' ' => [0; 7],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x0C, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '|' => [0x04; 7],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        '~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_draws_pixels_and_measures() {
        let mut img = Image::new(100, 20, [0, 0, 0]);
        let w = img.text(1, 1, "01:2", 2, [255, 255, 255]);
        assert_eq!(w, 4 * 12);
        assert_eq!(text_width("01:2", 2), 46);
        let lit = img.px.chunks(3).filter(|p| p[0] == 255).count();
        assert!(lit > 50, "{lit}");
        // '1' has its stem at column 2: pixel (1 + 12 + 2*2, 1 + 2) must be lit.
        assert_eq!(img.get(1 + 12 + 4, 3), [255, 255, 255]);
    }

    #[test]
    fn blit_clips_and_resize_keeps_color() {
        let src = Image::new(4, 4, [10, 20, 30]);
        let mut dst = Image::new(6, 6, [0, 0, 0]);
        dst.blit(&src, 4, -2);
        assert_eq!(dst.get(5, 1), [10, 20, 30]);
        assert_eq!(dst.get(3, 1), [0, 0, 0]);
        assert_eq!(dst.get(5, 2), [0, 0, 0]);
        let r = src.resize(9, 3);
        assert_eq!((r.w, r.h), (9, 3));
        assert!(r.px.chunks(3).all(|p| p == [10, 20, 30]));
    }

    #[test]
    fn fit_text_truncates() {
        assert_eq!(fit_text("abcdef", 1, 100), "abcdef");
        assert_eq!(fit_text("abcdefghij", 1, 30), "abcd~");
    }
}
