//! What lint needs to know about the frames of a paint (P12.5): its texts with their boxes and
//! sizes, and whether it shows anything, read from the parsed drawings without drawing them;
//! and the brightness of frames drawn small, for flashes.

use cinecut_lang::fx::Place;
use cinecut_model::time::Rate;
use cinecut_perception::video::Grid;
use resvg::tiny_skia::{Rect, Transform};
use resvg::usvg;

/// A visible text of a frame.
#[derive(Debug, Clone, PartialEq)]
pub struct TextBox {
    /// x, y, width and height in the pixels of the paint's frame, before the overlay's own scale
    /// and position: the box of its letters as drawn (their outlines, stroke included).
    pub rect: [f32; 4],
    /// The smallest em size of its visible pieces, in the frame's pixels, after every transform.
    pub font_px: f32,
    /// Its characters, at most [`TEXT_CHARS`].
    pub text: String,
    /// `None`: the drawn source; `Some(i)`: the paint's effect `i`.
    pub effect: Option<usize>,
    /// The `<text>` in the template, or the layer when it cannot be found there.
    pub place: Place,
}

/// Characters of a text kept for messages.
pub const TEXT_CHARS: usize = 40;

/// What one part of a paint shows at a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shows {
    /// Nothing: its result is transparent.
    Nothing,
    /// Only its picture, unchanged: an effect that changes nothing.
    PictureOnly,
    /// Something, as far as can be told without drawing (a clip path or mask that hides
    /// everything, or a gradient whose stops are all transparent, still counts as something).
    Something,
}

/// The drawn source or one effect at a frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub shows: Shows,
    /// The box (frame pixels) around what it draws wholly outside the frame (for a drawn source
    /// with effects: outside its fitted picture), if anything.
    pub outside: Option<[f32; 4]>,
}

/// Facts of one frame of a paint.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    /// Visible texts, bottom first.
    pub texts: Vec<TextBox>,
    /// The drawn source (`Nothing` or `Something`); `None` for footage.
    pub source: Option<Part>,
    /// The paint's effects in order, each judged over its own picture.
    pub effects: Vec<Part>,
}

/// Samples per second of a clip for lint, and at most this many in all (odd: one is the middle).
pub const SAMPLES_PER_SECOND: f64 = 5.0;
pub const MAX_SAMPLES: usize = 39;

/// The frames of a clip of `frames` frames that lint looks at: about [`SAMPLES_PER_SECOND`],
/// at most [`MAX_SAMPLES`], spread evenly, always the first, the middle (`(frames - 1) / 2`) and
/// the last. A long clip is sampled more thinly, so lint costs the same for every length.
pub fn sample_frames(frames: i64, fps: Rate) -> Vec<i64> {
    if frames <= 0 {
        return Vec::new();
    }
    let seconds = frames as f64 * f64::from(fps.den) / f64::from(fps.num.max(1));
    let wanted = (seconds * SAMPLES_PER_SECOND).ceil() as i64;
    // An odd count puts one sample exactly on the middle.
    let mut n = wanted.clamp(3, MAX_SAMPLES as i64);
    if n % 2 == 0 {
        n += 1;
    }
    let last = frames - 1;
    let mut out: Vec<i64> = (0..n).map(|i| i * last / (n - 1)).collect();
    out.dedup();
    out
}

/// What the walk over one parsed drawing found. Coordinates are frame pixels.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct TreeFacts {
    pub texts: Vec<TreeText>,
    /// Something may be drawn inside the visible area.
    pub draws: bool,
    /// The box around what is drawn wholly outside it.
    pub outside: Option<[f32; 4]>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TreeText {
    pub rect: [f32; 4],
    pub font_px: f32,
    pub text: String,
    /// The byte of the SVG text where it was found.
    pub byte: Option<usize>,
}

/// Walks a parsed drawing. `to_frame`: from the tree's coordinates to frame pixels; `visible`:
/// the part of the frame where it can be seen (x0, y0, x1, y1); `svg`: its text, to find texts.
pub(crate) fn of_tree(
    tree: &usvg::Tree,
    svg: &str,
    to_frame: Transform,
    visible: [f32; 4],
) -> TreeFacts {
    let mut walk = Walk {
        svg,
        to_frame,
        visible,
        out: TreeFacts::default(),
    };
    walk.group(tree.root());
    walk.out
}

struct Walk<'a> {
    svg: &'a str,
    to_frame: Transform,
    visible: [f32; 4],
    out: TreeFacts,
}

impl Walk<'_> {
    /// Children of a group that is seen (opacity above 0; usvg keeps the opacity per group).
    fn group(&mut self, g: &usvg::Group) {
        for node in g.children() {
            match node {
                usvg::Node::Group(g) => {
                    if g.opacity().get() <= 0.0 {
                        continue;
                    }
                    if !g.filters().is_empty() {
                        // A filter can draw from nothing (feFlood): its whole region counts.
                        self.seen(g.abs_layer_bounding_box().map(|r| r.to_rect()));
                    }
                    // Texts under a filter (a shadow) are still texts.
                    self.group(g);
                }
                usvg::Node::Path(p) => {
                    let paints = p.fill().is_some_and(|f| f.opacity().get() > 0.0)
                        || p.stroke().is_some_and(|s| s.opacity().get() > 0.0);
                    if p.is_visible() && paints {
                        self.seen(p.abs_stroke_bounding_box());
                    }
                }
                usvg::Node::Image(i) => {
                    if i.is_visible() {
                        self.seen(Some(i.abs_bounding_box()));
                    }
                }
                usvg::Node::Text(t) => self.text(t),
            }
        }
    }

    fn text(&mut self, t: &usvg::Text) {
        let ts = self.to_frame.pre_concat(t.abs_transform());
        let scale = (ts.sx * ts.sy - ts.kx * ts.ky).abs().sqrt();
        let mut font_px = f32::INFINITY;
        for span in t.chunks().iter().flat_map(|c| c.spans()) {
            let paints = span.fill().is_some_and(|f| f.opacity().get() > 0.0)
                || span.stroke().is_some_and(|s| s.opacity().get() > 0.0);
            if span.is_visible() && paints {
                font_px = font_px.min(span.font_size().get() * scale);
            }
        }
        if !font_px.is_finite() {
            return;
        }
        let Some(rect) = self.frame_rect(Some(t.abs_stroke_bounding_box())) else {
            return;
        };
        let all: String = t.chunks().iter().map(|c| c.text()).collect();
        let text: String = all
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(TEXT_CHARS)
            .collect();
        self.out.texts.push(TreeText {
            rect: [rect[0], rect[1], rect[2] - rect[0], rect[3] - rect[1]],
            font_px,
            text,
            byte: crate::cost::text_byte(self.svg, t, None),
        });
        self.seen(Some(t.abs_stroke_bounding_box()));
    }

    /// A box in tree coordinates as (x0, y0, x1, y1) in frame pixels.
    fn frame_rect(&self, r: Option<Rect>) -> Option<[f32; 4]> {
        let r = r?.transform(self.to_frame)?;
        Some([r.left(), r.top(), r.right(), r.bottom()])
    }

    /// Something drawn in this box: inside the visible area, or around it.
    fn seen(&mut self, r: Option<Rect>) {
        let Some([x0, y0, x1, y1]) = self.frame_rect(r) else {
            return;
        };
        let [vx0, vy0, vx1, vy1] = self.visible;
        // A box of no width or height (a line without stroke) still meets the area it lies in.
        let meets =
            |a0: f32, a1: f32, b0: f32, b1: f32| a0 < b1 && (a1 > b0 || a1 == a0 && a0 >= b0);
        if meets(x0, x1, vx0, vx1) && meets(y0, y1, vy0, vy1) {
            self.out.draws = true;
            return;
        }
        let outside = self.out.outside.get_or_insert([x0, y0, x1, y1]);
        outside[0] = outside[0].min(x0);
        outside[1] = outside[1].min(y0);
        outside[2] = outside[2].max(x1);
        outside[3] = outside[3].max(y1);
    }
}

/// Linear light of encoded 8-bit values as WCAG computes relative luminance (the sRGB transfer,
/// close to how screens show BT.709): a table.
pub(crate) fn linear_table() -> [f32; 256] {
    let mut t = [0.0; 256];
    for (v, out) in t.iter_mut().enumerate() {
        let c = v as f64 / 255.0;
        let l = if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        };
        *out = l as f32;
    }
    t
}

/// The mean relative luminance of each cell of an 8x8 grid over a premultiplied RGBA canvas
/// laid over the opaque colour `background`.
pub(crate) fn grid(px: &[u8], (w, h): (u32, u32), background: [u8; 3], table: &[f32; 256]) -> Grid {
    let (w, h) = (w as usize, h as usize);
    let mut sums = [0.0f64; 64];
    let mut counts = [0u32; 64];
    if w == 0 || h == 0 || px.len() != w * h * 4 {
        return [0.0; 64];
    }
    let col: Vec<usize> = (0..w).map(|x| x * 8 / w).collect();
    for (y, row) in px.chunks_exact(w * 4).enumerate() {
        let cy = y * 8 / h;
        let mut row_sums = [0.0f32; 8];
        let mut row_counts = [0u32; 8];
        for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
            let inv = 255 - u32::from(p[3]);
            let over = |c: u8, b: u8| {
                let v = u32::from(c) + (u32::from(b) * inv + 127) / 255;
                table[v.min(255) as usize]
            };
            let l = 0.2126 * over(p[0], background[0])
                + 0.7152 * over(p[1], background[1])
                + 0.0722 * over(p[2], background[2]);
            row_sums[col[x]] += l;
            row_counts[col[x]] += 1;
        }
        for cx in 0..8 {
            sums[cy * 8 + cx] += f64::from(row_sums[cx]);
            counts[cy * 8 + cx] += row_counts[cx];
        }
    }
    let mut out = [0.0f32; 64];
    for i in 0..64 {
        if counts[i] > 0 {
            out[i] = (sums[i] / f64::from(counts[i])) as f32;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_spread_with_first_middle_and_last() {
        let fps = Rate { num: 25, den: 1 };
        // 10 s: 50 wanted, at most 39.
        let s = sample_frames(250, fps);
        assert_eq!(s.len(), 39);
        assert_eq!((s[0], s[19], s[38]), (0, 124, 249));
        // 2 s: 10 wanted, made odd.
        let s = sample_frames(50, fps);
        assert_eq!(s.len(), 11);
        assert!(s.contains(&0) && s.contains(&24) && s.contains(&49));
        // Two minutes cost the same as ten seconds.
        assert_eq!(sample_frames(3000, fps).len(), 39);
        // Short clips: every frame at most once.
        assert_eq!(sample_frames(2, fps), vec![0, 1]);
        assert_eq!(sample_frames(1, fps), vec![0]);
        assert!(sample_frames(0, fps).is_empty());
        let ntsc = Rate {
            num: 30_000,
            den: 1_001,
        };
        let s = sample_frames(300, ntsc);
        assert!(s.contains(&149) && s.contains(&299));
    }

    #[test]
    fn the_grid_lays_the_canvas_over_the_background() {
        let table = linear_table();
        // Left half opaque white, right half transparent over black.
        let (w, h) = (16u32, 8u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..8 {
                let i = ((y * w + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let g = grid(&px, (w, h), [0, 0, 0], &table);
        assert!((g[0] - 1.0).abs() < 1e-6 && (g[3] - 1.0).abs() < 1e-6);
        assert_eq!(g[4], 0.0);
        assert_eq!(g[63], 0.0);
        // Over grey the transparent half is grey.
        let g = grid(&px, (w, h), [128, 128, 128], &table);
        let grey = table[128];
        assert!((g[7] - grey).abs() < 1e-6, "{} {grey}", g[7]);
    }
}
