//! Between the planes that FFmpeg reads and writes and the canvas of the painters.
//!
//! Planes: 8-bit Y'CbCr 4:2:0, BT.709 limited range, chroma sited left (each chroma sample lies
//! on an even column, halfway between two rows), one after the other: Y (`w` x `h`), U and V
//! (`ceil(w/2)` x `ceil(h/2)`), and A (`w` x `h`) when there is alpha, which is straight. Canvas:
//! premultiplied RGBA ([`Canvas`]).
//!
//! Integers only, so the bytes are the same on every machine. A sample that no layer touched is
//! copied from the original planes, never converted: 8-bit RGB cannot hold every Y'CbCr value
//! (luma outside 16..235, colours outside the RGB cube), and a round trip would change about
//! 0.1 % of the luma of real footage by up to 20 (measured for P12.1). Which pixels a layer
//! touched is said by the painter ([`Touched`]), not guessed by comparing pixels: white drawn over
//! a source pixel that was already clipped to white must become Y 235, not keep the source's 255.

use crate::paint::Canvas;
use std::cell::RefCell;

/// A rectangle of pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    /// The whole of a `w` x `h` frame.
    pub fn full(w: u32, h: u32) -> Rect {
        Rect { x: 0, y: 0, w, h }
    }

    /// Columns and rows `[x0, x1) x [y0, y1)` of the part inside a `w` x `h` frame.
    fn clip(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        let x0 = (self.x as usize).min(w);
        let y0 = (self.y as usize).min(h);
        let x1 = (self.x as usize + self.w as usize).min(w);
        let y1 = (self.y as usize + self.h as usize).min(h);
        (x0, x1, y0, y1)
    }
}

/// Planes of one frame, as FFmpeg writes them (see the module's text).
#[derive(Debug, Clone, Copy)]
pub struct Planes<'a> {
    pub w: u32,
    pub h: u32,
    pub data: &'a [u8],
    pub alpha: bool,
}

/// Bytes of one frame of planes: yuv420p, or yuva420p with `alpha`.
pub fn frame_len(w: u32, h: u32, alpha: bool) -> usize {
    let (w, h) = (w as usize, h as usize);
    let c = w.div_ceil(2) * h.div_ceil(2);
    w * h * (1 + usize::from(alpha)) + 2 * c
}

/// Y, U, V and A (empty without alpha) of a frame.
fn split(data: &[u8], w: usize, h: usize) -> (&[u8], &[u8], &[u8], &[u8]) {
    let c = w.div_ceil(2) * h.div_ceil(2);
    let (y, rest) = data.split_at(w * h);
    let (u, rest) = rest.split_at(c);
    let (v, a) = rest.split_at(c);
    (y, u, v, a)
}

fn split_mut(data: &mut [u8], w: usize, h: usize) -> (&mut [u8], &mut [u8], &mut [u8], &mut [u8]) {
    let c = w.div_ceil(2) * h.div_ceil(2);
    let (y, rest) = data.split_at_mut(w * h);
    let (u, rest) = rest.split_at_mut(c);
    let (v, a) = rest.split_at_mut(c);
    (y, u, v, a)
}

/// Which pixels the layers of a frame changed: a layer drawn or filled where its alpha is above
/// 0, or the whole picture when an operation changed it. Reused from frame to frame
/// ([`Touched::clear`]); marking and clearing cost little where nothing is touched.
#[derive(Debug, Clone)]
pub struct Touched {
    w: u32,
    h: u32,
    /// One byte per pixel, 0 where untouched.
    mask: Vec<u8>,
    /// Rows with a touched pixel.
    rows: Vec<bool>,
    all: bool,
}

impl Touched {
    /// Nothing touched yet.
    pub fn new(w: u32, h: u32) -> Touched {
        Touched {
            w,
            h,
            mask: vec![0; w as usize * h as usize],
            rows: vec![false; h as usize],
            all: false,
        }
    }

    /// Back to nothing touched.
    pub fn clear(&mut self) {
        let w = self.w as usize;
        for (r, mask) in self
            .rows
            .iter_mut()
            .zip(self.mask.chunks_exact_mut(w.max(1)))
        {
            if *r {
                mask.fill(0);
                *r = false;
            }
        }
        self.all = false;
    }

    /// Every pixel.
    pub fn everything(&mut self) {
        self.all = true;
    }

    /// The pixels of `r` (clipped to the frame).
    pub fn rect(&mut self, r: Rect) {
        let w = self.w as usize;
        let (x0, x1, y0, y1) = r.clip(w, self.h as usize);
        if x0 >= x1 {
            return;
        }
        for y in y0..y1 {
            self.mask[y * w + x0..y * w + x1].fill(1);
            self.rows[y] = true;
        }
    }

    /// The pixels where `layer` (premultiplied RGBA of the frame's size) has alpha above 0.
    pub fn cover(&mut self, layer: &Canvas) -> Result<(), String> {
        if (layer.w, layer.h) != (self.w, self.h) {
            return Err(format!(
                "a layer of {}x{} marks a frame of {}x{}",
                layer.w, layer.h, self.w, self.h
            ));
        }
        self.cover_px(&layer.px)
    }

    /// `cover` for pixels without a `Canvas` around them (a shared, cached layer): premultiplied
    /// RGBA of the frame's size, row after row.
    pub fn cover_px(&mut self, px: &[u8]) -> Result<(), String> {
        let w = self.w as usize;
        if px.len() != w * self.h as usize * 4 {
            return Err(format!(
                "{} bytes of pixels mark a frame of {}x{}",
                px.len(),
                self.w,
                self.h
            ));
        }
        if w == 0 {
            return Ok(());
        }
        for ((row, mask), any) in px
            .chunks_exact(w * 4)
            .zip(self.mask.chunks_exact_mut(w))
            .zip(self.rows.iter_mut())
        {
            // Premultiplied: a transparent pixel is four zero bytes, and a run of them, most of
            // a drawing, costs a test of 64 bytes at a time.
            for (px, m) in row.chunks(64).zip(mask.chunks_mut(16)) {
                if zero(px) {
                    continue;
                }
                for (p, m) in px.as_chunks::<4>().0.iter().zip(m.iter_mut()) {
                    if p[3] > 0 {
                        *m = 1;
                        *any = true;
                    }
                }
            }
        }
        Ok(())
    }

    /// True when no pixel is touched.
    pub fn is_empty(&self) -> bool {
        !self.all && !self.rows.iter().any(|&r| r)
    }

    /// True when the pixel at `x`, `y` is touched.
    pub fn get(&self, x: u32, y: u32) -> bool {
        self.all
            || (x < self.w
                && y < self.h
                && self.mask[y as usize * self.w as usize + x as usize] > 0)
    }

    /// The mask of row `y` when something in it is touched.
    fn row(&self, y: usize) -> Option<&[u8]> {
        let w = self.w as usize;
        self.rows[y].then(|| &self.mask[y * w..(y + 1) * w])
    }
}

/// True when every byte is 0; vectorised in blocks, so long zero runs are cheap.
fn zero(b: &[u8]) -> bool {
    let (blocks, rest) = b.as_chunks::<32>();
    blocks.iter().all(|c| c.iter().fold(0, |a, &x| a | x) == 0) && rest.iter().all(|&x| x == 0)
}

// Y'CbCr -> RGB, 2^16 fixed point: 255/219 for luma, 1.5748, 0.1873, 0.4681 and 1.8556 times
// 255/224 for chroma.
const CY: i32 = 76309;
const CRV: i32 = 117489;
const CGU: i32 = 13975;
const CGV: i32 = 34925;
const CBU: i32 = 138438;
// RGB -> Y'CbCr: 0.2126, 0.7152, 0.0722 times 219/255; chroma times 224/255, each row summing to
// exactly 0 so that greys keep U = V = 128.
const KY: [i32; 3] = [11966, 40254, 4064];
const KU: [i32; 3] = [-6596, -22189, 28785];
const KV: [i32; 3] = [28785, -26145, -2640];

/// Luma of an opaque colour.
#[inline]
fn luma(p: &[u8; 4]) -> u8 {
    ((KY[0] * i32::from(p[0])
        + KY[1] * i32::from(p[1])
        + KY[2] * i32::from(p[2])
        + (16 << 16)
        + (1 << 15))
        >> 16) as u8
}

/// Luma of the straight colour of a premultiplied pixel with alpha `p[3]` > 0.
#[inline]
fn luma_straight(p: &[u8; 4]) -> u8 {
    let a = p[3];
    if a == 255 {
        return luma(p);
    }
    let t = i64::from(KY[0] * i32::from(p[0]) + KY[1] * i32::from(p[1]) + KY[2] * i32::from(p[2]));
    let a = i64::from(a);
    (16 + (t * 255 + a * 32768) / (a << 16)).min(255) as u8
}

/// U and V of weighted sums of opaque colours whose weights add up to 8.
#[inline]
fn chroma(s: [i32; 4]) -> (u8, u8) {
    let c = |k: [i32; 3]| {
        ((k[0] * s[0] + k[1] * s[1] + k[2] * s[2] + (128 << 19) + (1 << 18)) >> 19).clamp(16, 240)
            as u8
    };
    (c(KU), c(KV))
}

/// U and V of the alpha-weighted mean of premultiplied colours: `s` holds weighted sums of the
/// premultiplied values and, last, of alpha (> 0), with weights adding up to 8. With every
/// alpha 255 this is [`chroma`].
#[inline]
fn chroma_straight(s: [i32; 4]) -> (u8, u8) {
    let den = s[3];
    if den == 8 * 255 {
        return chroma(s);
    }
    let den = i64::from(den);
    let c = |k: [i32; 3]| {
        let v = i64::from(k[0] * s[0] + k[1] * s[1] + k[2] * s[2]);
        ((v * 255 + ((128 * den) << 16) + (den << 15)) / (den << 16)).clamp(16, 240) as u8
    };
    (c(KU), c(KV))
}

/// `c * a / 255`, rounded.
#[inline]
fn mul255(c: u8, a: u8) -> u8 {
    let x = u32::from(c) * u32::from(a) + 128;
    ((x + (x >> 8)) >> 8) as u8
}

fn check(what: &str, (w, h): (u32, u32), (cw, ch): (u32, u32)) -> Result<(), String> {
    if (w, h) != (cw, ch) {
        return Err(format!("{what} of {cw}x{ch} for a frame of {w}x{h}"));
    }
    Ok(())
}

fn check_planes(p: &Planes) -> Result<(), String> {
    let want = frame_len(p.w, p.h, p.alpha);
    if p.data.len() != want {
        return Err(format!(
            "{} bytes of planes for a {}x{} frame (want {want})",
            p.data.len(),
            p.w,
            p.h
        ));
    }
    Ok(())
}

fn check_canvas(c: &Canvas) -> Result<(), String> {
    if c.px.len() != c.w as usize * c.h as usize * 4 {
        return Err(format!(
            "{} bytes of canvas for {}x{}",
            c.px.len(),
            c.w,
            c.h
        ));
    }
    Ok(())
}

/// One chroma plane at luma row `r` and every luma column, 8 times and centred on 0. A chroma
/// row lies halfway between luma rows 2k and 2k+1 (3/4 of the nearer row, 1/4 of the one
/// beyond), a chroma sample on an even column (odd columns are halfway to the next).
fn chroma_up(c: &[u8], (cw, ch): (usize, usize), r: usize, t: &mut [i16], out: &mut [i16]) {
    let k = r / 2;
    let far = if r.is_multiple_of(2) {
        k.saturating_sub(1)
    } else {
        (k + 1).min(ch - 1)
    };
    let (near, far) = (&c[k * cw..(k + 1) * cw], &c[far * cw..(far + 1) * cw]);
    for ((t, &a), &b) in t.iter_mut().zip(near).zip(far) {
        *t = 3 * i16::from(a) + i16::from(b) - 512;
    }
    // One more at the right edge, so that the last odd column needs no test.
    t[cw] = t[cw - 1];
    let (pairs, rest) = out.as_chunks_mut::<2>();
    for (o, t) in pairs.iter_mut().zip(t.windows(2)) {
        *o = [2 * t[0], t[0] + t[1]];
    }
    if let [last] = rest {
        *last = 2 * t[cw - 1];
    }
}

/// Picture planes to the canvas (`out`, the planes' size): chroma between its samples
/// (bilinear, at their true positions), premultiplied by the source's alpha. Outside `inside`
/// (bars around a picture fitted into the frame) and where the source's alpha is 0 the canvas
/// is transparent.
pub fn to_rgba(p: &Planes, inside: Rect, out: &mut Canvas) -> Result<(), String> {
    check_planes(p)?;
    check_canvas(out)?;
    check("a canvas", (p.w, p.h), (out.w, out.h))?;
    let (w, h) = (p.w as usize, p.h as usize);
    if w == 0 || h == 0 {
        return Ok(());
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (py, pu, pv, pa) = split(p.data, w, h);
    let (x0, x1, y0, y1) = inside.clip(w, h);
    let mut t = vec![0i16; cw + 1];
    let (mut cu, mut cv) = (vec![0i16; w], vec![0i16; w]);
    let px = out.px.as_chunks_mut::<4>().0;
    for (r, row) in px.chunks_exact_mut(w).enumerate() {
        if r < y0 || r >= y1 || x0 >= x1 {
            row.fill([0; 4]);
            continue;
        }
        row[..x0].fill([0; 4]);
        row[x1..].fill([0; 4]);
        chroma_up(pu, (cw, ch), r, &mut t, &mut cu);
        chroma_up(pv, (cw, ch), r, &mut t, &mut cv);
        let ys = &py[r * w + x0..r * w + x1];
        let row = &mut row[x0..x1];
        for (((o, &y), &u), &v) in row.iter_mut().zip(ys).zip(&cu[x0..x1]).zip(&cv[x0..x1]) {
            let l = (i32::from(y) - 16) * (CY * 8) + (1 << 18);
            let (u, v) = (i32::from(u), i32::from(v));
            *o = [
                ((l + CRV * v) >> 19).clamp(0, 255) as u8,
                ((l - CGU * u - CGV * v) >> 19).clamp(0, 255) as u8,
                ((l + CBU * u) >> 19).clamp(0, 255) as u8,
                255,
            ];
        }
        if pa.is_empty() {
            continue;
        }
        for (o, &a) in row.iter_mut().zip(&pa[r * w + x0..r * w + x1]) {
            match a {
                255 => {}
                0 => *o = [0; 4],
                a => *o = [mul255(o[0], a), mul255(o[1], a), mul255(o[2], a), a],
            }
        }
    }
    Ok(())
}

/// The original planes and what the layers touched: samples nothing touched are copied from
/// `original` instead of converted.
pub type Keep<'a> = Option<(&'a Planes<'a>, &'a Touched)>;

fn check_keep(keep: Keep, (w, h): (u32, u32)) -> Result<(), String> {
    if let Some((o, t)) = keep {
        check_planes(o)?;
        check("original planes", (w, h), (o.w, o.h))?;
        check("a mask", (w, h), (t.w, t.h))?;
    }
    Ok(())
}

/// Calls `f` for each run of equal "touched" in `mask` (bytes 0 and 1): `(start, end, touched)`.
fn runs(mask: &[u8], mut f: impl FnMut(usize, usize, bool)) {
    let mut x = 0;
    while x < mask.len() {
        let v = mask[x];
        // Blocks of 32 equal bytes at a time, then byte by byte.
        let mut end = x;
        while end + 32 <= mask.len() && mask[end..end + 32].iter().fold(0, |a, &m| a | (m ^ v)) == 0
        {
            end += 32;
        }
        end = mask[end..]
            .iter()
            .position(|&m| m != v)
            .map_or(mask.len(), |n| end + n);
        f(x, end, v > 0);
        x = end;
    }
}

/// Sums of a pair of rows (`a` + `b`, the same row twice at an odd bottom edge) into `s`, with
/// one more at each end repeating the edge, for the left-sited filter: chroma sample `i` is
/// `s[2i] + 2 s[2i+1] + s[2i+2]` ([1 2 1] across, the sample on column 2i).
fn sums(a: &[[u8; 4]], b: &[[u8; 4]], s: &mut [[i32; 4]]) {
    let n = a.len();
    for ((s, p), q) in s[1..=n].iter_mut().zip(a).zip(b) {
        *s = [0, 1, 2, 3].map(|i| i32::from(p[i]) + i32::from(q[i]));
    }
    s[0] = s[1];
    s[n + 1] = s[n];
}

#[inline]
fn footprint(s: &[[i32; 4]], i: usize) -> [i32; 4] {
    let (l, m, r) = (s[2 * i], s[2 * i + 1], s[2 * i + 2]);
    [0, 1, 2, 3].map(|c| l[c] + 2 * m[c] + r[c])
}

/// Marks in `cols` (padded like [`sums`]) the columns touched in either row of a pair.
fn touched_cols(a: Option<&[u8]>, b: Option<&[u8]>, cols: &mut [u8]) -> bool {
    let n = cols.len() - 2;
    match (a, b) {
        (None, None) => return false,
        (Some(m), None) | (None, Some(m)) => cols[1..=n].copy_from_slice(m),
        (Some(a), Some(b)) => {
            for ((c, &a), &b) in cols[1..=n].iter_mut().zip(a).zip(b) {
                *c = a | b;
            }
        }
    }
    cols[0] = cols[1];
    cols[n + 1] = cols[n];
    true
}

/// The canvas, opaque over black, to yuv420p planes in `out`. Chroma down with the left-sited
/// filter ([1 2 1] across, [1 1] down, the siting of the sources). With `keep`, every sample that
/// nothing touched is the original's; a chroma sample only when every pixel it depends on is
/// untouched.
pub fn to_yuv(canvas: &Canvas, keep: Keep, out: &mut [u8]) -> Result<(), String> {
    check_canvas(canvas)?;
    check_keep(keep, (canvas.w, canvas.h))?;
    let (w, h) = (canvas.w as usize, canvas.h as usize);
    if out.len() != frame_len(canvas.w, canvas.h, false) {
        return Err(format!("{} bytes for yuv420p of {w}x{h}", out.len()));
    }
    if w == 0 || h == 0 {
        return Ok(());
    }
    let keep = keep.filter(|(_, t)| !t.all);
    if let Some((o, t)) = keep
        && t.is_empty()
    {
        out.copy_from_slice(&o.data[..out.len()]);
        return Ok(());
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (oy, ou, ov, _) = split_mut(out, w, h);
    let orig = keep.map(|(o, t)| (split(o.data, w, h), t));
    let px = canvas.px.as_chunks::<4>().0;
    let mut s = vec![[0i32; 4]; w + 2];
    let mut cols = vec![0u8; w + 2];
    for j in 0..ch {
        let (r0, r1) = (2 * j, (2 * j + 1).min(h - 1));
        let (ur, ys) = (j * cw..(j + 1) * cw, r0 * w..(r1 + 1) * w);
        let masks = orig.map(|(_, t)| (t.row(r0), t.row(r1)));
        if let (Some(((sy, su, sv, _), _)), Some((None, None))) = (orig, masks) {
            oy[ys.clone()].copy_from_slice(&sy[ys]);
            ou[ur.clone()].copy_from_slice(&su[ur.clone()]);
            ov[ur.clone()].copy_from_slice(&sv[ur]);
            continue;
        }
        for (r, mask) in [(r0, masks.and_then(|m| m.0)), (r1, masks.and_then(|m| m.1))] {
            let (src, dst) = (&px[r * w..(r + 1) * w], &mut oy[r * w..(r + 1) * w]);
            match (orig, mask) {
                (None, _) => {
                    for (d, p) in dst.iter_mut().zip(src) {
                        *d = luma(p);
                    }
                }
                (Some(((sy, ..), _)), None) => dst.copy_from_slice(&sy[r * w..(r + 1) * w]),
                (Some(((sy, ..), _)), Some(mask)) => runs(mask, |a, b, on| {
                    if on {
                        for (d, p) in dst[a..b].iter_mut().zip(&src[a..b]) {
                            *d = luma(p);
                        }
                    } else {
                        dst[a..b].copy_from_slice(&sy[r * w + a..r * w + b]);
                    }
                }),
            }
        }
        sums(&px[r0 * w..(r0 + 1) * w], &px[r1 * w..(r1 + 1) * w], &mut s);
        let (u, v) = (&mut ou[ur.clone()], &mut ov[ur.clone()]);
        let copy = match (orig, masks) {
            (Some(((_, su, sv, _), _)), Some((a, b))) if touched_cols(a, b, &mut cols) => {
                Some((&su[ur.clone()], &sv[ur]))
            }
            _ => None,
        };
        for (i, (u, v)) in u.iter_mut().zip(v.iter_mut()).enumerate() {
            if let Some((su, sv)) = copy
                && cols[2 * i] | cols[2 * i + 1] | cols[2 * i + 2] == 0
            {
                (*u, *v) = (su[i], sv[i]);
            } else {
                (*u, *v) = chroma(footprint(&s, i));
            }
        }
    }
    Ok(())
}

/// How far (in luma pixels) transparent samples take the colour of the nearest covered ones.
/// FFmpeg's bicubic scaling reaches 2 source pixels divided by the scale: 16 covers scaling down
/// to 1/8 without a fringe.
pub const FILL_REACH: usize = 16;

/// Scratch of the fill, reused by a thread's frames.
#[derive(Default)]
struct Scratch {
    /// Per sample: 0 for a source, the distance it was filled from, or `NONE`.
    state: Vec<u8>,
    /// Per luma sample: alpha above 0.
    has: Vec<u8>,
    /// Per column: the last row with a source.
    last: Vec<usize>,
    /// Per row: the columns `[lo, hi)` filled across.
    rows: Vec<(usize, usize)>,
}

const NONE: u8 = u8::MAX;

/// A row of a canvas: nothing covered, everything opaque, or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Clear,
    Opaque,
    Mixed,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
}

/// The canvas to yuva420p planes in `out`, with straight alpha. The colour of a partly
/// transparent pixel is its straight colour; a chroma sample's colour is the mean of its pixels
/// weighted by their alpha. Fully transparent samples near a covered one take its colour, so
/// that scaling in FFmpeg (which scales each plane on its own) mixes no foreign colour into an
/// edge; further away they are black (16, 128, 128) and compress to nothing. With `keep`, every
/// sample with alpha above 0 that nothing touched is the original's (a chroma sample when every
/// pixel it depends on is untouched); alpha is always the canvas's, and transparent samples are
/// filled like the others.
pub fn to_yuva(canvas: &Canvas, keep: Keep, out: &mut [u8]) -> Result<(), String> {
    check_canvas(canvas)?;
    check_keep(keep, (canvas.w, canvas.h))?;
    let (w, h) = (canvas.w as usize, canvas.h as usize);
    if out.len() != frame_len(canvas.w, canvas.h, true) {
        return Err(format!("{} bytes for yuva420p of {w}x{h}", out.len()));
    }
    if w == 0 || h == 0 {
        return Ok(());
    }
    let keep = keep.filter(|(_, t)| !t.all);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (oy, ou, ov, oa) = split_mut(out, w, h);
    let orig = keep.map(|(o, t)| (split(o.data, w, h), t));
    let px = canvas.px.as_chunks::<4>().0;
    // Rows without a covered pixel, and opaque rows, take short ways.
    let mut kind = vec![Row::Mixed; h];
    for (r, kind) in kind.iter_mut().enumerate() {
        let (src, a, dst) = (
            &px[r * w..(r + 1) * w],
            &mut oa[r * w..(r + 1) * w],
            &mut oy[r * w..(r + 1) * w],
        );
        for (a, p) in a.iter_mut().zip(src) {
            *a = p[3];
        }
        if zero(a) {
            *kind = Row::Clear;
            dst.fill(16);
            continue;
        }
        let opaque = a.iter().fold(255, |m, &a| m & a) == 255;
        if opaque {
            *kind = Row::Opaque;
        }
        let kept = orig.map(|((sy, ..), t)| (&sy[r * w..(r + 1) * w], t.row(r)));
        match (kept, opaque) {
            (Some((sy, None)), true) => dst.copy_from_slice(sy),
            (Some((sy, Some(mask))), true) => runs(mask, |a, b, on| {
                if on {
                    for (d, p) in dst[a..b].iter_mut().zip(&src[a..b]) {
                        *d = luma(p);
                    }
                } else {
                    dst[a..b].copy_from_slice(&sy[a..b]);
                }
            }),
            (None, true) => {
                for (d, p) in dst.iter_mut().zip(src) {
                    *d = luma(p);
                }
            }
            (Some((sy, None)), false) => {
                for ((d, p), &s) in dst.iter_mut().zip(src).zip(sy) {
                    *d = if p[3] == 0 { 16 } else { s };
                }
            }
            (Some((sy, Some(mask))), false) => {
                for (((d, p), &s), &m) in dst.iter_mut().zip(src).zip(sy).zip(mask) {
                    *d = match p[3] {
                        0 => 16,
                        _ if m == 0 => s,
                        _ => luma_straight(p),
                    };
                }
            }
            (None, false) => {
                for (d, p) in dst.iter_mut().zip(src) {
                    *d = if p[3] == 0 { 16 } else { luma_straight(p) };
                }
            }
        }
    }
    let every = kind.iter().all(|&k| k == Row::Opaque);
    let any = kind.iter().any(|&k| k != Row::Clear);
    let mut covered = vec![0u8; cw * ch];
    let mut s = vec![[0i32; 4]; w + 2];
    let mut cols = vec![0u8; w + 2];
    for j in 0..ch {
        let (r0, r1) = (2 * j, (2 * j + 1).min(h - 1));
        let ur = j * cw..(j + 1) * cw;
        let (u, v) = (&mut ou[ur.clone()], &mut ov[ur.clone()]);
        let (k0, k1) = (kind[r0], kind[r1]);
        if k0 == Row::Clear && k1 == Row::Clear {
            u.fill(128);
            v.fill(128);
            continue;
        }
        let opaque = k0 == Row::Opaque && k1 == Row::Opaque;
        sums(&px[r0 * w..(r0 + 1) * w], &px[r1 * w..(r1 + 1) * w], &mut s);
        let copy = match orig {
            Some(((_, su, sv, _), t)) => {
                if !touched_cols(t.row(r0), t.row(r1), &mut cols) {
                    cols.fill(0);
                }
                Some((&su[ur.clone()], &sv[ur.clone()]))
            }
            None => None,
        };
        let cov = &mut covered[ur];
        for (i, ((u, v), c)) in u.iter_mut().zip(v.iter_mut()).zip(cov).enumerate() {
            if let Some((su, sv)) = copy
                && cols[2 * i] | cols[2 * i + 1] | cols[2 * i + 2] == 0
            {
                // An untouched sample is the original's, unless all it covers is transparent.
                let f = if opaque { 1 } else { footprint(&s, i)[3] };
                (*u, *v) = if f == 0 { (128, 128) } else { (su[i], sv[i]) };
                *c = u8::from(f > 0);
                continue;
            }
            let f = footprint(&s, i);
            if opaque {
                (*u, *v) = chroma(f);
                *c = 1;
            } else if f[3] == 0 {
                (*u, *v) = (128, 128);
            } else {
                (*u, *v) = chroma_straight(f);
                *c = 1;
            }
        }
    }
    // An opaque picture has nothing to fill, an empty one is black already.
    if every || !any {
        return Ok(());
    }
    SCRATCH.with(|s| {
        let s = &mut *s.borrow_mut();
        let mut has = std::mem::take(&mut s.has);
        has.clear();
        has.extend(oa.iter().map(|&a| u8::from(a > 0)));
        fill(oy, &has, (w, h), FILL_REACH, 16, s);
        let reach = FILL_REACH / 2;
        fill(ou, &covered, (cw, ch), reach, 128, s);
        fill(ov, &covered, (cw, ch), reach, 128, s);
        s.has = has;
    });
    Ok(())
}

/// Gives every sample of `plane` that `has` does not mark the value of a marked one at most
/// `reach` away across and then down (the square around it), or `far` when there is none. Only
/// the columns near marked samples are looked at; the rest of a row is written at once.
fn fill(
    plane: &mut [u8],
    has: &[u8],
    (w, h): (usize, usize),
    reach: usize,
    far: u8,
    s: &mut Scratch,
) {
    let reach = reach.min(usize::from(NONE) - 1);
    let Scratch {
        state, last, rows, ..
    } = s;
    state.clear();
    state.resize(w * h, NONE);
    rows.clear();
    rows.resize(h, (0, 0));
    // Across: the nearest marked sample in the row, between the first and the last marked
    // samples and `reach` beyond. `rows` holds that window, `state` 0 for the samples filled
    // (now sources for the columns) and `NONE` for the others.
    for y in 0..h {
        let (p, hs, st) = (
            &mut plane[y * w..(y + 1) * w],
            &has[y * w..(y + 1) * w],
            &mut state[y * w..(y + 1) * w],
        );
        if zero(hs) {
            continue;
        }
        let (Some(first), Some(lastm)) = (
            hs.iter().position(|&m| m > 0),
            hs.iter().rposition(|&m| m > 0),
        ) else {
            continue;
        };
        let (lo, hi) = (first.saturating_sub(reach), (lastm + reach + 1).min(w));
        rows[y] = (lo, hi);
        // `state` holds the distance filled from while this row is done.
        let mut at = first;
        for x in lo..hi {
            if hs[x] > 0 {
                at = x;
                st[x] = 0;
            } else if x > at && x - at <= reach {
                p[x] = p[at];
                st[x] = (x - at) as u8;
            }
        }
        at = lastm;
        for x in (lo..hi).rev() {
            if hs[x] > 0 {
                at = x;
            } else if x < at && at - x <= reach && ((at - x) as u8) < st[x] {
                p[x] = p[at];
                st[x] = (at - x) as u8;
            }
        }
        for v in st[lo..hi].iter_mut().filter(|v| **v != NONE) {
            *v = 0;
        }
    }
    // The columns rows within `reach` of `y` may fill: the union of their windows.
    let span = |y: usize| {
        rows[y.saturating_sub(reach)..(y + reach + 1).min(h)]
            .iter()
            .filter(|r| r.1 > r.0)
            .fold(None, |a: Option<(usize, usize)>, &(lo, hi)| {
                Some(a.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))))
            })
    };
    // Down, then up: the nearest row with a source in the column.
    last.clear();
    last.resize(w, usize::MAX);
    for y in 0..h {
        let row = y * w;
        let Some((lo, hi)) = span(y) else {
            plane[row..row + w].fill(far);
            continue;
        };
        plane[row..row + lo].fill(far);
        plane[row + hi..row + w].fill(far);
        let st = &mut state[row + lo..row + hi];
        for (x, (s, l)) in (lo..hi).zip(st.iter_mut().zip(&mut last[lo..hi])) {
            if *s == 0 {
                *l = y;
            } else if *l != usize::MAX && y - *l <= reach {
                plane[row + x] = plane[*l * w + x];
                *s = (y - *l) as u8;
            }
        }
    }
    last.fill(usize::MAX);
    for y in (0..h).rev() {
        let Some((lo, hi)) = span(y) else {
            continue;
        };
        let row = y * w;
        let st = &mut state[row + lo..row + hi];
        for (x, (s, l)) in (lo..hi).zip(st.iter_mut().zip(&mut last[lo..hi])) {
            if *s == 0 {
                *l = y;
            } else if *l != usize::MAX && *l - y <= reach && ((*l - y) as u8) < *s {
                plane[row + x] = plane[*l * w + x];
                *s = (*l - y) as u8;
            } else if *s == NONE {
                plane[row + x] = far;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Planes of one colour.
    fn flat(w: u32, h: u32, yuv: [u8; 3], alpha: Option<u8>) -> Vec<u8> {
        let (n, c) = ((w * h) as usize, (w.div_ceil(2) * h.div_ceil(2)) as usize);
        let mut v = vec![yuv[0]; n];
        v.extend(vec![yuv[1]; c]);
        v.extend(vec![yuv[2]; c]);
        if let Some(a) = alpha {
            v.extend(vec![a; n]);
        }
        v
    }

    fn canvas_of(w: u32, h: u32, px: [u8; 4]) -> Canvas {
        Canvas {
            w,
            h,
            px: px.repeat((w * h) as usize),
        }
    }

    /// A pseudo-random sequence (xorshift), the same everywhere.
    fn noise(n: usize, mut s: u64) -> Vec<u8> {
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 24) as u8
            })
            .collect()
    }

    fn fnv(b: &[u8]) -> u64 {
        b.iter().fold(0xcbf2_9ce4_8422_2325, |h, &x| {
            (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3)
        })
    }

    #[test]
    fn pure_colours_have_their_exact_values() {
        for (rgb, yuv) in [
            ([255, 255, 255], [235, 128, 128]),
            ([0, 0, 0], [16, 128, 128]),
            ([255, 0, 0], [63, 102, 240]),
        ] {
            for (w, h) in [(6, 4), (7, 5)] {
                let c = canvas_of(w, h, [rgb[0], rgb[1], rgb[2], 255]);
                let mut out = vec![0; frame_len(w, h, false)];
                to_yuv(&c, None, &mut out).unwrap();
                assert_eq!(out, flat(w, h, yuv, None), "{rgb:?} at {w}x{h}");
                let mut out = vec![0; frame_len(w, h, true)];
                to_yuva(&c, None, &mut out).unwrap();
                assert_eq!(out, flat(w, h, yuv, Some(255)), "{rgb:?} with alpha");
                // And back.
                let planes = flat(w, h, yuv, None);
                let p = Planes {
                    w,
                    h,
                    data: &planes,
                    alpha: false,
                };
                let mut back = Canvas::new(w, h);
                to_rgba(&p, Rect::full(w, h), &mut back).unwrap();
                for px in back.px.chunks(4) {
                    for i in 0..3 {
                        assert!(px[i].abs_diff(rgb[i]) <= 1, "{px:?} for {rgb:?}");
                    }
                    assert_eq!(px[3], 255);
                }
            }
        }
    }

    #[test]
    fn untouched_samples_are_copied_even_outside_16_to_235() {
        for (w, h) in [(64, 36), (33, 17), (1, 1), (2, 3)] {
            for alpha in [false, true] {
                let data = noise(frame_len(w, h, alpha), 7 + u64::from(w));
                let p = Planes {
                    w,
                    h,
                    data: &data,
                    alpha,
                };
                let mut c = Canvas::new(w, h);
                to_rgba(&p, Rect::full(w, h), &mut c).unwrap();
                let t = Touched::new(w, h);
                let mut out = vec![0; frame_len(w, h, false)];
                to_yuv(&c, Some((&p, &t)), &mut out).unwrap();
                assert_eq!(out[..], data[..out.len()], "yuv {w}x{h}");
                if alpha {
                    // Every sample with alpha above 0 is the original's; alpha too.
                    let mut out = vec![0; frame_len(w, h, true)];
                    to_yuva(&c, Some((&p, &t)), &mut out).unwrap();
                    let (sy, su, sv, sa) = split(&data, w as usize, h as usize);
                    let (oy, ou, ov, oa) = split(&out, w as usize, h as usize);
                    assert_eq!(oa, sa);
                    for i in 0..sy.len() {
                        if sa[i] > 0 {
                            assert_eq!(oy[i], sy[i], "Y {i}");
                        }
                    }
                    let cw = (w as usize).div_ceil(2);
                    for (k, (u, v)) in ou.iter().zip(ov).enumerate() {
                        let (ci, cj) = (k % cw, k / cw);
                        let (r0, r1) = (2 * cj, (2 * cj + 1).min(h as usize - 1));
                        let (l, m, r) = (
                            (2 * ci).saturating_sub(1),
                            2 * ci,
                            (2 * ci + 1).min(w as usize - 1),
                        );
                        let lit = [l, m, r]
                            .iter()
                            .any(|&x| sa[r0 * w as usize + x] > 0 || sa[r1 * w as usize + x] > 0);
                        if lit {
                            assert_eq!((*u, *v), (su[k], sv[k]), "chroma {k}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_layer_touches_where_it_is_not_transparent() {
        let (w, h) = (37u32, 9u32);
        let mut c = Canvas::new(w, h);
        // Alpha 1 counts; a long transparent run is skipped; row 4 stays clear.
        for &(x, y, a) in &[(0, 0, 255), (36, 0, 1), (20, 2, 128), (5, 8, 7)] {
            let i = ((y * w + x) * 4) as usize;
            c.px[i..i + 4].copy_from_slice(&[a / 2, 0, 0, a]);
        }
        let mut t = Touched::new(w, h);
        t.cover_px(&c.px).unwrap();
        let mut u = Touched::new(w, h);
        u.cover(&c).unwrap();
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4 + 3) as usize;
                assert_eq!(t.get(x, y), c.px[i] > 0, "{x},{y}");
                assert_eq!(u.get(x, y), t.get(x, y), "{x},{y}");
            }
        }
        assert!(t.row(4).is_none());
        assert!(t.cover_px(&c.px[4..]).is_err());
        assert!(t.cover(&Canvas::new(w, h + 1)).is_err());
        t.clear();
        assert!(t.is_empty());
    }

    #[test]
    fn touched_pixels_are_converted_and_nothing_else() {
        let (w, h) = (40u32, 22u32);
        let data = noise(frame_len(w, h, false), 99);
        let p = Planes {
            w,
            h,
            data: &data,
            alpha: false,
        };
        let mut c = Canvas::new(w, h);
        to_rgba(&p, Rect::full(w, h), &mut c).unwrap();
        // White over a pixel that the source clipped to white must still become 235.
        let mut t = Touched::new(w, h);
        let r = Rect {
            x: 7,
            y: 5,
            w: 9,
            h: 7,
        };
        t.rect(r);
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                let i = ((y * w + x) * 4) as usize;
                c.px[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let mut out = vec![0; data.len()];
        to_yuv(&c, Some((&p, &t)), &mut out).unwrap();
        let (sy, su, _, _) = split(&data, w as usize, h as usize);
        let (oy, ou, _, _) = split(&out, w as usize, h as usize);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) as usize;
                if t.get(x, y) {
                    assert_eq!(oy[i], 235);
                } else {
                    assert_eq!(oy[i], sy[i], "{x},{y}");
                }
            }
        }
        let cw = w.div_ceil(2);
        for cy in 0..h.div_ceil(2) {
            for cx in 0..cw {
                let k = (cy * cw + cx) as usize;
                // Columns 2cx-1..=2cx+1 of rows 2cy and 2cy+1.
                let touched = (2 * cy..=(2 * cy + 1).min(h - 1)).any(|y| {
                    ((2 * cx).saturating_sub(1)..=(2 * cx + 1).min(w - 1)).any(|x| t.get(x, y))
                });
                let inside = (2 * cy..=(2 * cy + 1).min(h - 1)).all(|y| {
                    ((2 * cx).saturating_sub(1)..=(2 * cx + 1).min(w - 1)).all(|x| t.get(x, y))
                });
                if !touched {
                    assert_eq!(ou[k], su[k], "chroma {cx},{cy}");
                } else if inside {
                    assert_eq!(ou[k], 128, "white chroma {cx},{cy}");
                }
            }
        }
        // `everything` converts every sample: the same as no original.
        t.everything();
        let mut all = vec![0; data.len()];
        to_yuv(&c, Some((&p, &t)), &mut all).unwrap();
        let mut none = vec![0; data.len()];
        to_yuv(&c, None, &mut none).unwrap();
        assert_eq!(all, none);
        t.clear();
        assert!(t.is_empty());
    }

    #[test]
    fn inside_and_alpha_make_the_canvas_transparent() {
        let (w, h) = (9u32, 7u32);
        let mut data = flat(w, h, [235, 128, 128], Some(255));
        // Alpha 0, 1, 254 and 255 in the first row.
        let a0 = frame_len(w, h, false);
        data[a0..a0 + 4].copy_from_slice(&[0, 1, 254, 255]);
        let p = Planes {
            w,
            h,
            data: &data,
            alpha: true,
        };
        let mut c = Canvas::new(w, h);
        let inside = Rect {
            x: 1,
            y: 0,
            w: 7,
            h: 5,
        };
        to_rgba(&p, inside, &mut c).unwrap();
        let px = |x: u32, y: u32| &c.px[((y * w + x) * 4) as usize..((y * w + x) * 4 + 4) as usize];
        assert_eq!(px(0, 0), [0, 0, 0, 0], "outside inside");
        assert_eq!(px(1, 0), [1, 1, 1, 1], "alpha 1, premultiplied");
        assert_eq!(px(2, 0), [254, 254, 254, 254]);
        assert_eq!(px(3, 0), [255, 255, 255, 255]);
        assert_eq!(px(8, 3), [0, 0, 0, 0], "right of inside");
        assert_eq!(px(4, 6), [0, 0, 0, 0], "below inside");
        // Straight again: the white of alpha 1 and 254 is white.
        let mut out = vec![0; frame_len(w, h, true)];
        to_yuva(&c, None, &mut out).unwrap();
        assert_eq!(&out[1..4], &[235, 235, 235]);
        assert_eq!(&out[a0..a0 + 4], &[0, 1, 254, 255]);
        // Opaque over black: alpha 1 is nearly black.
        let mut out = vec![0; frame_len(w, h, false)];
        to_yuv(&c, None, &mut out).unwrap();
        assert_eq!(&out[0..4], &[16, 17, 234, 235]);
    }

    #[test]
    fn chroma_of_a_soft_edge_is_weighted_by_alpha() {
        // Red at alpha 255 beside green at alpha 3: the chroma sample over both is nearly red.
        let (w, h) = (2u32, 2u32);
        let mut c = canvas_of(w, h, [255, 0, 0, 255]);
        for y in 0..2 {
            let i = ((y * w + 1) * 4) as usize;
            c.px[i..i + 4].copy_from_slice(&[0, 3, 0, 3]);
        }
        let mut out = vec![0; frame_len(w, h, true)];
        to_yuva(&c, None, &mut out).unwrap();
        let (u, v) = (out[4], out[5]);
        assert!(u.abs_diff(102) <= 1 && v.abs_diff(240) <= 2, "{u} {v}");
    }

    /// Area scaling of a plane by `k` (< 1), as a scaler would mix samples.
    fn shrink(p: &[u8], w: usize, h: usize, k: f64) -> (Vec<f64>, usize, usize) {
        let (ow, oh) = (
            ((w as f64) * k).round() as usize,
            ((h as f64) * k).round() as usize,
        );
        let mut out = vec![0.0; ow * oh];
        for oy in 0..oh {
            for ox in 0..ow {
                let (x0, x1) = (ox as f64 / k, (ox + 1) as f64 / k);
                let (y0, y1) = (oy as f64 / k, (oy + 1) as f64 / k);
                let (mut s, mut n) = (0.0, 0.0);
                for y in y0.floor() as usize..(y1.ceil() as usize).min(h) {
                    for x in x0.floor() as usize..(x1.ceil() as usize).min(w) {
                        let cx = (x1.min(x as f64 + 1.0) - x0.max(x as f64)).max(0.0);
                        let cy = (y1.min(y as f64 + 1.0) - y0.max(y as f64)).max(0.0);
                        s += f64::from(p[y * w + x]) * cx * cy;
                        n += cx * cy;
                    }
                }
                out[oy * ow + ox] = s / n;
            }
        }
        (out, ow, oh)
    }

    #[test]
    fn a_scaled_edge_has_no_fringe() {
        // A soft-edged shape over nothing, scaled to 37 % plane by plane and laid over the same
        // colour: it must disappear, without a darker or lighter rim.
        let (w, h) = (90u32, 60u32);
        for (rgb, yuv) in [
            ([255u8, 255, 255], [235.0, 128.0, 128.0]),
            ([255, 0, 0], [63.0, 102.0, 240.0]),
        ] {
            let mut c = Canvas::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let d = ((f64::from(x) - 41.3).powi(2) + (f64::from(y) - 27.7).powi(2)).sqrt();
                    let a = ((18.0 - d) * 128.0).clamp(0.0, 255.0).round() as u8;
                    let i = ((y * w + x) * 4) as usize;
                    c.px[i..i + 4].copy_from_slice(&[
                        mul255(rgb[0], a),
                        mul255(rgb[1], a),
                        mul255(rgb[2], a),
                        a,
                    ]);
                }
            }
            let mut out = vec![0; frame_len(w, h, true)];
            to_yuva(&c, None, &mut out).unwrap();
            let (w, h) = (w as usize, h as usize);
            let (py, pu, pv, pa) = split(&out, w, h);
            let k = 0.37;
            let (sy, ow, oh) = shrink(py, w, h, k);
            let (sa, ..) = shrink(pa, w, h, k);
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let (su, ocw, och) = shrink(pu, cw, ch, k);
            let (sv, ..) = shrink(pv, cw, ch, k);
            for i in 0..ow * oh {
                let a = sa[i] / 255.0;
                let y = sy[i] * a + yuv[0] * (1.0 - a);
                assert!((y - yuv[0]).abs() <= 1.0, "{rgb:?} Y {y} at {i}");
            }
            for cy in 0..och {
                for cx in 0..ocw {
                    // Alpha at the chroma sample: the luma-sized alpha near it.
                    let a = sa[(2 * cy).min(oh - 1) * ow + (2 * cx).min(ow - 1)] / 255.0;
                    let i = cy * ocw + cx;
                    let u = su[i] * a + yuv[1] * (1.0 - a);
                    let v = sv[i] * a + yuv[2] * (1.0 - a);
                    assert!(
                        (u - yuv[1]).abs() <= 1.5 && (v - yuv[2]).abs() <= 1.5,
                        "{rgb:?} U {u} V {v}"
                    );
                }
            }
            // Far from the shape the colour is constant black.
            assert_eq!(py[0], 16);
            assert_eq!((pu[0], pv[0]), (128, 128));
        }
    }

    #[test]
    fn transparent_samples_near_an_edge_take_its_colour() {
        let (w, h) = (64u32, 40u32);
        let mut c = Canvas::new(w, h);
        // One red pixel at (30, 20).
        let i = ((20 * w + 30) * 4) as usize;
        c.px[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
        let mut out = vec![0; frame_len(w, h, true)];
        to_yuva(&c, None, &mut out).unwrap();
        let y = |x: u32, r: u32| out[(r * w + x) as usize];
        assert_eq!(y(30, 20), 63);
        assert_eq!(y(30 + 16, 20 + 16), 63, "within reach, diagonally");
        assert_eq!(y(30 - 16, 20), 63);
        assert_eq!(y(30 + 17, 20), 16, "beyond reach");
        assert_eq!(y(30, 20 + 17), 16);
        assert_eq!(
            out[frame_len(w, h, false) + (20 * w + 31) as usize],
            0,
            "alpha stays 0"
        );
    }

    #[test]
    fn hashes_of_a_large_frame() {
        // The same bytes on every platform: integers only. A transparent band exercises the
        // fill, a touched rectangle the copying.
        let (w, h) = (1280u32, 720u32);
        let mut data = noise(frame_len(w, h, true), 12345);
        let a0 = frame_len(w, h, false);
        data[a0 + 300 * w as usize..a0 + 420 * w as usize].fill(0);
        let p = Planes {
            w,
            h,
            data: &data,
            alpha: true,
        };
        let mut c = Canvas::new(w, h);
        to_rgba(
            &p,
            Rect {
                x: 3,
                y: 5,
                w: 1201,
                h: 707,
            },
            &mut c,
        )
        .unwrap();
        let mut t = Touched::new(w, h);
        t.rect(Rect {
            x: 101,
            y: 51,
            w: 333,
            h: 401,
        });
        let mut yuv = vec![0; frame_len(w, h, false)];
        to_yuv(&c, Some((&p, &t)), &mut yuv).unwrap();
        let mut yuva = vec![0; frame_len(w, h, true)];
        to_yuva(&c, None, &mut yuva).unwrap();
        assert_eq!(
            [fnv(&c.px), fnv(&yuv), fnv(&yuva)],
            [
                7789546970688917956,
                2377422715813002830,
                3521235977612321525
            ]
        );
    }

    #[test]
    fn an_opaque_canvas_gives_the_same_colours_with_alpha() {
        let (w, h) = (37u32, 23u32);
        let data = noise(frame_len(w, h, false), 5);
        let p = Planes {
            w,
            h,
            data: &data,
            alpha: false,
        };
        let mut c = Canvas::new(w, h);
        to_rgba(&p, Rect::full(w, h), &mut c).unwrap();
        let mut t = Touched::new(w, h);
        t.rect(Rect {
            x: 3,
            y: 4,
            w: 11,
            h: 9,
        });
        for keep in [None, Some((&p, &t))] {
            let mut yuv = vec![0; frame_len(w, h, false)];
            to_yuv(&c, keep, &mut yuv).unwrap();
            let mut yuva = vec![0; frame_len(w, h, true)];
            to_yuva(&c, keep, &mut yuva).unwrap();
            assert_eq!(yuva[..yuv.len()], yuv[..]);
            assert!(yuva[yuv.len()..].iter().all(|&a| a == 255));
        }
    }

    #[test]
    fn wrong_sizes_are_errors() {
        let c = Canvas::new(4, 4);
        assert!(to_yuv(&c, None, &mut [0; 10]).is_err());
        assert!(to_yuva(&c, None, &mut [0; 24]).is_err());
        let data = flat(4, 2, [16, 128, 128], None);
        let p = Planes {
            w: 4,
            h: 2,
            data: &data,
            alpha: false,
        };
        let mut c = Canvas::new(4, 4);
        assert!(to_rgba(&p, Rect::full(4, 2), &mut c).is_err());
        let t = Touched::new(4, 4);
        let mut out = vec![0; frame_len(4, 4, false)];
        assert!(to_yuv(&c, Some((&p, &t)), &mut out).is_err());
    }
}
