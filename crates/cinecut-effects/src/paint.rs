//! Frames of an effect: its layers at a time, drawn and laid over each other.

use crate::draw::{self, Fault, Job};
use crate::facts::{Part, Shows, TextBox, TreeFacts};
use crate::library::Library;
use crate::limits;
use crate::look::Baked;
use crate::yuv::{Rect, Touched};
use cinecut_core::look::{Grade, Look, Lut};
use cinecut_core::time::Time;
use cinecut_lang::fx::{Bound, Drawn, FxError, Layer, LayerKind, LayerOp, Place};
use resvg::tiny_skia::Transform;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

/// Pixels: premultiplied RGBA, 8 bits, encoded BT.709, rows without padding.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Canvas {
    /// A transparent canvas.
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas {
            w,
            h,
            px: vec![0; w as usize * h as usize * 4],
        }
    }
}

/// Draws one drawing over nothing, at the size of `out` (`out.w` x `out.h`; smaller than the
/// frame for previews, the same composition). `frame`: the project's frame, the drawing's
/// units.
pub fn draw(
    drawn: &Drawn,
    library: &Library,
    frame: (u32, u32),
    out: &mut Canvas,
) -> Result<(), FxError> {
    let start = || drawn.locate(0);
    sizes(frame, (out.w, out.h)).map_err(|m| FxError::new(start(), m))?;
    let job = Job {
        svg: &drawn.svg,
        library,
        frame,
    };
    let buf = std::mem::take(&mut out.px);
    out.px = draw::render(job, (out.w, out.h), None, buf).map_err(|f| error(f, drawn, &start()))?;
    Ok(())
}

/// Everything that would make [`draw`] fail, without drawing.
pub fn check_drawing(drawn: &Drawn, library: &Library, frame: (u32, u32)) -> Result<(), FxError> {
    let start = drawn.locate(0);
    sizes(frame, frame).map_err(|m| FxError::new(start.clone(), m))?;
    let job = Job {
        svg: &drawn.svg,
        library,
        frame,
    };
    draw::check(job).map_err(|f| error(f, drawn, &start))
}

/// Everything that would make painting the effect fail at `at`, without drawing (for checks at
/// eval): its drawings, and the LUTs it names, which must be in `library`. A layer that shows the
/// clip's picture is fine here; a [`Painter`] has none (see `Composer`).
pub fn check(bound: &Bound, library: &Library, at: Time) -> Result<(), FxError> {
    let stage = bound.stage();
    let frame = (stage.width, stage.height);
    sizes(frame, frame).map_err(|m| FxError::new(Place::default(), m))?;
    for layer in bound.frame(at, library)? {
        if let LayerKind::Picture(i) = layer.kind
            && i != 0
        {
            return Err(only_own_picture(&layer.place));
        }
        for op in &layer.ops {
            if let LayerOp::Lut(lut) = op
                && library.cube(&lut.fingerprint).is_none()
            {
                return Err(lut_missing(lut, &layer.place));
            }
        }
        if let LayerKind::Drawing(drawn) = &layer.kind {
            let job = Job {
                svg: &drawn.svg,
                library,
                frame,
            };
            draw::check(job).map_err(|f| error(f, drawn, &layer.place))?;
        }
    }
    Ok(())
}

fn only_own_picture(place: &Place) -> FxError {
    FxError::new(
        place.clone(),
        "only the clip's own picture can be shown (picture); other inputs do not exist yet",
    )
}

fn lut_missing(lut: &Lut, place: &Place) -> FxError {
    FxError::new(place.clone(), format!("the LUT {} is not loaded", lut.path))
}

/// An error that is about no place in a template.
pub(crate) fn fault(message: impl Into<String>) -> FxError {
    FxError::new(Place::default(), message)
}

pub(crate) fn sizes(frame: (u32, u32), out: (u32, u32)) -> Result<(), String> {
    let ok = |(w, h): (u32, u32)| {
        (1..=limits::CANVAS_SIDE).contains(&w) && (1..=limits::CANVAS_SIDE).contains(&h)
    };
    if !ok(frame) {
        return Err(format!(
            "a frame of {}x{} pixels cannot be drawn; drawings take 1 to {} pixels a side",
            frame.0,
            frame.1,
            limits::CANVAS_SIDE
        ));
    }
    if !ok(out) {
        return Err(format!(
            "a picture of {}x{} pixels cannot be drawn; 1 to {} pixels a side",
            out.0,
            out.1,
            limits::CANVAS_SIDE
        ));
    }
    Ok(())
}

/// A fault of a drawing as an error at its place in the template, or at the layer.
fn error(f: Fault, drawn: &Drawn, fallback: &Place) -> FxError {
    let place = f.byte.map_or_else(|| fallback.clone(), |b| drawn.locate(b));
    FxError::new(place, f.message)
}

/// How the drawings of a [`Stack`] land on its canvas.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Fit {
    /// The frame scaled to the output.
    Frame,
    /// Drawn by `transform` from the frame's units to output pixels, and nothing outside
    /// `clip`: a drawn source cropped and fitted before its effects.
    Placed { transform: Transform, clip: Rect },
}

/// Lays the layers of one effect over each other at one output size. Shared by threads.
pub(crate) struct Stack {
    library: Arc<Library>,
    frame: (u32, u32),
    size: (u32, u32),
    fit: Fit,
    cache: Mutex<Cache>,
    spare: Mutex<Vec<Vec<u8>>>,
    /// For facts: from the frame's units to the frame's pixels, and where they can be seen.
    facts_at: (Transform, [f32; 4]),
    /// Facts of the latest drawings, by their SVG text.
    facts: Mutex<VecDeque<(Arc<str>, Arc<TreeFacts>)>>,
}

/// Facts of drawings kept per stack.
const FACTS: usize = 16;

/// Buffers kept for drawings that are not cached.
const SPARE: usize = 2;
/// Texts remembered without pixels, to see which come again.
const SEEN: usize = 16;
/// Memory for cached pictures.
const CACHE_BYTES: usize = 96 << 20;

/// Pictures of drawings whose text came again. A text drawn once is only remembered; when it
/// comes a second time its picture is kept, and later frames with the same text (a title that
/// stands still) copy it instead of drawing it again. Threads that ask for a picture that is
/// being drawn wait for it.
struct Cache {
    capacity: usize,
    seen: VecDeque<u64>,
    entries: VecDeque<Entry>,
}

type Cell = Arc<OnceLock<Result<Arc<Vec<u8>>, Fault>>>;

struct Entry {
    hash: u64,
    svg: Arc<str>,
    cell: Cell,
}

enum Pixels {
    Shared(Arc<Vec<u8>>),
    Owned(Vec<u8>),
}

impl Pixels {
    fn bytes(&self) -> &[u8] {
        match self {
            Pixels::Shared(p) => p,
            Pixels::Owned(p) => p,
        }
    }

    fn into_owned(self) -> Vec<u8> {
        match self {
            Pixels::Owned(p) => p,
            Pixels::Shared(p) => p.as_ref().clone(),
        }
    }
}

/// An operation on the colours of a layer, ready for its pixels.
enum Colour {
    Grade(Box<GradeTable>),
    Cube(Arc<Baked>),
}

impl Colour {
    fn apply(&self, px: &mut [u8]) {
        match self {
            Colour::Grade(t) => {
                for p in px.as_chunks_mut::<4>().0 {
                    t.apply(p);
                }
            }
            Colour::Cube(c) => c.apply(px),
        }
    }
}

impl Stack {
    pub fn new(library: Arc<Library>, frame: (u32, u32), size: (u32, u32), fit: Fit) -> Stack {
        let bytes = (size.0 as usize * size.1 as usize * 4).max(1);
        Stack {
            library,
            frame,
            size,
            fit,
            cache: Mutex::new(Cache {
                capacity: (CACHE_BYTES / bytes).min(8),
                seen: VecDeque::new(),
                entries: VecDeque::new(),
            }),
            spare: Mutex::new(Vec::new()),
            facts_at: (
                Transform::identity(),
                [0.0, 0.0, frame.0 as f32, frame.1 as f32],
            ),
            facts: Mutex::new(VecDeque::new()),
        }
    }

    /// Where facts of its drawings lie in the frame: `at` maps the frame's units to the frame's
    /// pixels, `visible` (x0, y0, x1, y1) is what can be seen of them.
    pub fn facts_at(mut self, at: Transform, visible: [f32; 4]) -> Stack {
        self.facts_at = (at, visible);
        self
    }

    /// What its layers show, without drawing, and their visible texts. `picture`: `None` when
    /// there is no picture (a drawn source), else whether the picture shows anything.
    pub fn facts(
        &self,
        layers: &[Layer],
        picture: Option<bool>,
        effect: Option<usize>,
    ) -> Result<(Part, Vec<TextBox>), FxError> {
        let mut draws = false;
        let mut changed = false;
        let mut shown = 0;
        let mut outside: Option<[f32; 4]> = None;
        let mut texts = Vec::new();
        for layer in layers {
            if let LayerKind::Picture(i) = layer.kind
                && i != 0
            {
                return Err(only_own_picture(&layer.place));
            }
            let mut opacity = 1.0;
            let mut colours = false;
            for op in &layer.ops {
                match op {
                    LayerOp::Opacity(k) => opacity *= k.clamp(0.0, 1.0),
                    LayerOp::Grade(g) => colours |= !g.is_neutral(),
                    LayerOp::Lut(l) => colours |= l.mix > 0.0,
                }
            }
            if opacity <= 0.0 {
                continue;
            }
            match &layer.kind {
                LayerKind::Fill(rgba) => draws |= rgba[3] > 0,
                LayerKind::Drawing(drawn) => {
                    let f = self.tree_facts(drawn, &layer.place)?;
                    draws |= f.draws;
                    if let Some([x0, y0, x1, y1]) = f.outside {
                        let o = outside.get_or_insert([x0, y0, x1, y1]);
                        *o = [o[0].min(x0), o[1].min(y0), o[2].max(x1), o[3].max(y1)];
                    }
                    texts.extend(f.texts.iter().map(|t| {
                        TextBox {
                            rect: t.rect,
                            font_px: t.font_px,
                            text: t.text.clone(),
                            effect,
                            place: t
                                .byte
                                .map_or_else(|| layer.place.clone(), |b| drawn.locate(b)),
                        }
                    }));
                }
                LayerKind::Picture(_) => {
                    if picture.is_none() {
                        return Err(FxError::new(
                            layer.place.clone(),
                            "picture: this effect shows the clip's picture, and here there is none",
                        ));
                    }
                    shown += 1;
                    changed |= opacity < 1.0 || colours;
                }
            }
        }
        let shows = match picture {
            _ if draws => Shows::Something,
            None | Some(false) => Shows::Nothing,
            Some(true) if shown == 0 => Shows::Nothing,
            Some(true) if changed || shown > 1 => Shows::Something,
            Some(true) => Shows::PictureOnly,
        };
        let outside = outside.map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0, y1 - y0]);
        Ok((Part { shows, outside }, texts))
    }

    /// Facts of one drawing, from the latest ones when its text came before.
    fn tree_facts(&self, drawn: &Drawn, place: &Place) -> Result<Arc<TreeFacts>, FxError> {
        if let Ok(cache) = self.facts.lock()
            && let Some((_, f)) = cache.iter().find(|(svg, _)| **svg == *drawn.svg)
        {
            return Ok(f.clone());
        }
        let job = Job {
            svg: &drawn.svg,
            library: &self.library,
            frame: self.frame,
        };
        let (at, visible) = self.facts_at;
        let f = Arc::new(draw::facts(job, at, visible).map_err(|e| error(e, drawn, place))?);
        if let Ok(mut cache) = self.facts.lock() {
            if cache.len() >= FACTS {
                cache.pop_front();
            }
            cache.push_back((Arc::from(drawn.svg.as_str()), f.clone()));
        }
        Ok(f)
    }

    /// The layers bottom first into `out` (overwritten), over nothing. `picture`: what a
    /// `picture` layer shows, at the output size. `touched` marks what the layers changed of
    /// the picture: pixels under a drawing or fill with alpha above 0, and everything when the
    /// picture is not shown as it is (an operation changes it at this frame, it is shown twice,
    /// or not at all).
    pub fn compose(
        &self,
        layers: &[Layer],
        picture: Option<&Canvas>,
        out: &mut Canvas,
        mut touched: Option<&mut Touched>,
        looks: &Looks,
    ) -> Result<(), FxError> {
        let n = self.size.0 as usize * self.size.1 as usize * 4;
        out.w = self.size.0;
        out.h = self.size.1;
        out.px.resize(n, 0);
        let mut empty = true;
        let mut shown = false;
        for layer in layers {
            let mut opacity = 1.0;
            let mut colours = Vec::new();
            for op in &layer.ops {
                match op {
                    LayerOp::Opacity(k) => opacity *= k.clamp(0.0, 1.0),
                    LayerOp::Grade(g) if g.is_neutral() => {}
                    LayerOp::Grade(g) => colours.push(Colour::Grade(Box::new(GradeTable::new(g)))),
                    LayerOp::Lut(lut) if lut.mix <= 0.0 => {}
                    LayerOp::Lut(lut) => colours.push(Colour::Cube(looks.lut(lut, &layer.place)?)),
                }
            }
            if let LayerKind::Picture(i) = layer.kind
                && i != 0
            {
                return Err(only_own_picture(&layer.place));
            }
            // A layer that is not seen costs nothing.
            if opacity <= 0.0 {
                continue;
            }
            let k = (opacity * 65_536.0).round() as u32;
            match &layer.kind {
                LayerKind::Fill(rgba) => {
                    let mut c = premultiply(*rgba);
                    for op in &colours {
                        op.apply(&mut c[..]);
                    }
                    if c[3] > 0
                        && let Some(t) = touched.as_deref_mut()
                    {
                        t.everything();
                    }
                    fill(&mut out.px, c, k, empty);
                }
                LayerKind::Drawing(drawn) => {
                    let mut pixels = self.drawing(drawn, &layer.place)?;
                    if !colours.is_empty() {
                        let mut own = pixels.into_owned();
                        for op in &colours {
                            op.apply(&mut own);
                        }
                        pixels = Pixels::Owned(own);
                    }
                    if let Some(t) = touched.as_deref_mut() {
                        pixels = self.cover(t, pixels)?;
                    }
                    over(&mut out.px, pixels.bytes(), k, empty);
                    self.give_back(pixels);
                }
                LayerKind::Picture(_) => {
                    let Some(p) = picture else {
                        return Err(FxError::new(
                            layer.place.clone(),
                            "picture: this effect shows the clip's picture, and here there is none",
                        ));
                    };
                    if (p.w, p.h) != self.size {
                        return Err(fault(format!(
                            "the picture is {}x{}, the frame {}x{}",
                            p.w, p.h, self.size.0, self.size.1
                        )));
                    }
                    if let Some(t) = touched.as_deref_mut()
                        && (shown || k < 65_536 || !colours.is_empty())
                    {
                        t.everything();
                    }
                    shown = true;
                    if colours.is_empty() {
                        over(&mut out.px, &p.px, k, empty);
                    } else {
                        let mut own = self.buffer();
                        own.clear();
                        own.extend_from_slice(&p.px);
                        for op in &colours {
                            op.apply(&mut own);
                        }
                        over(&mut out.px, &own, k, empty);
                        self.give_back(Pixels::Owned(own));
                    }
                }
            }
            empty = false;
        }
        if empty {
            out.px.fill(0);
        }
        if picture.is_some()
            && !shown
            && let Some(t) = touched
        {
            t.everything();
        }
        if let Fit::Placed { clip, .. } = self.fit {
            clear_outside(&mut out.px, self.size, clip);
        }
        Ok(())
    }

    /// Marks the pixels a drawing covers. `Touched::cover` takes a canvas: an owned picture
    /// lends its buffer, a cached one is copied (0.2 ms at 1080p).
    fn cover(&self, t: &mut Touched, pixels: Pixels) -> Result<Pixels, FxError> {
        let (w, h) = self.size;
        let px = match pixels {
            Pixels::Owned(px) => px,
            Pixels::Shared(p) => {
                let mut own = self.buffer();
                own.clear();
                own.extend_from_slice(&p);
                let canvas = Canvas { w, h, px: own };
                let done = t.cover(&canvas);
                self.give_back(Pixels::Owned(canvas.px));
                done.map_err(fault)?;
                return Ok(Pixels::Shared(p));
            }
        };
        let canvas = Canvas { w, h, px };
        t.cover(&canvas).map_err(fault)?;
        Ok(Pixels::Owned(canvas.px))
    }

    fn buffer(&self) -> Vec<u8> {
        self.spare
            .lock()
            .ok()
            .and_then(|mut s| s.pop())
            .unwrap_or_default()
    }

    fn give_back(&self, pixels: Pixels) {
        if let Pixels::Owned(buf) = pixels
            && let Ok(mut spare) = self.spare.lock()
            && spare.len() < SPARE
        {
            spare.push(buf);
        }
    }

    /// The pixels of a drawing at this stack's size, from the cache when its text came before.
    fn drawing(&self, drawn: &Drawn, place: &Place) -> Result<Pixels, FxError> {
        let mut hasher = std::hash::DefaultHasher::new();
        drawn.svg.hash(&mut hasher);
        let hash = hasher.finish();
        let cell = {
            let mut cache = self.cache.lock().map_err(|_| {
                FxError::new(
                    place.clone(),
                    "the picture cache was left broken by a failed draw",
                )
            })?;
            cache.cell(hash, &drawn.svg)
        };
        let render = || {
            let job = Job {
                svg: &drawn.svg,
                library: &self.library,
                frame: self.frame,
            };
            let at = match self.fit {
                Fit::Frame => None,
                Fit::Placed { transform, .. } => Some(transform),
            };
            let mut px = draw::render(job, self.size, at, self.buffer())?;
            if let Fit::Placed { clip, .. } = self.fit {
                clear_outside(&mut px, self.size, clip);
            }
            Ok(px)
        };
        match cell {
            Some(cell) => cell
                .get_or_init(|| render().map(Arc::new))
                .clone()
                .map(Pixels::Shared)
                .map_err(|f| error(f, drawn, place)),
            None => render()
                .map(Pixels::Owned)
                .map_err(|f| error(f, drawn, place)),
        }
    }
}

/// Makes every pixel outside `clip` transparent.
fn clear_outside(px: &mut [u8], (w, h): (u32, u32), clip: Rect) {
    let (w, h) = (w as usize, h as usize);
    let x0 = (clip.x as usize).min(w);
    let x1 = (clip.x as usize + clip.w as usize).min(w);
    let y0 = (clip.y as usize).min(h);
    let y1 = (clip.y as usize + clip.h as usize).min(h);
    for (y, row) in px.chunks_exact_mut(w * 4).enumerate() {
        if y < y0 || y >= y1 || x0 >= x1 {
            row.fill(0);
        } else {
            row[..x0 * 4].fill(0);
            row[x1 * 4..].fill(0);
        }
    }
}

/// Looks and LUTs baked into cubes, each once. Shared by threads.
pub(crate) struct Looks {
    library: Arc<Library>,
    baked: Mutex<HashMap<String, Arc<Baked>>>,
}

/// Cubes kept; the table starts again when it is full.
const LOOKS: usize = 32;

impl Looks {
    pub fn new(library: Arc<Library>) -> Looks {
        Looks {
            library,
            baked: Mutex::new(HashMap::new()),
        }
    }

    /// A clip's look: its grade, then its LUT blended by the mix.
    pub fn look(&self, look: &Look) -> Result<Arc<Baked>, FxError> {
        let cube = match &look.lut {
            Some(l) => Some((self.cube(l, &Place::default())?, l.mix)),
            None => None,
        };
        self.bake(look.key(), &look.grade, cube)
    }

    /// `lut(…)` on a layer.
    fn lut(&self, lut: &Lut, place: &Place) -> Result<Arc<Baked>, FxError> {
        let cube = self.cube(lut, place)?;
        self.bake(
            format!("lut {}@{}", lut.fingerprint, lut.mix),
            &Grade::default(),
            Some((cube, lut.mix)),
        )
    }

    fn cube(&self, lut: &Lut, place: &Place) -> Result<&cinecut_perception::look::Cube, FxError> {
        self.library
            .cube(&lut.fingerprint)
            .ok_or_else(|| lut_missing(lut, place))
    }

    fn bake(
        &self,
        key: String,
        grade: &Grade,
        lut: Option<(&cinecut_perception::look::Cube, f64)>,
    ) -> Result<Arc<Baked>, FxError> {
        if let Ok(b) = self.baked.lock()
            && let Some(c) = b.get(&key)
        {
            return Ok(c.clone());
        }
        let c = Arc::new(Baked::new(grade, lut));
        if let Ok(mut b) = self.baked.lock() {
            if b.len() >= LOOKS {
                b.clear();
            }
            b.insert(key, c.clone());
        }
        Ok(c)
    }
}

/// Draws the frames of one effect at one output size, over nothing. Shared by threads.
pub struct Painter {
    bound: Bound,
    stack: Stack,
    looks: Looks,
}

impl std::fmt::Debug for Painter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Painter")
            .field("effect", &self.bound.effect().name())
            .field("size", &self.stack.size)
            .finish()
    }
}

impl Painter {
    /// `size`: the output, the frame's size or smaller with the same shape for previews.
    pub fn new(bound: Bound, library: Arc<Library>, size: (u32, u32)) -> Painter {
        let s = bound.stage();
        Painter {
            stack: Stack::new(library.clone(), (s.width, s.height), size, Fit::Frame),
            looks: Looks::new(library),
            bound,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        self.stack.size
    }

    /// The effect at time `at` (since its start), over nothing. `out` is overwritten. An effect
    /// that shows the clip's picture needs a `Composer`.
    pub fn paint(&self, at: Time, out: &mut Canvas) -> Result<(), FxError> {
        sizes(self.stack.frame, self.stack.size).map_err(fault)?;
        let layers = self.bound.frame(at, &*self.stack.library)?;
        self.stack.compose(&layers, None, out, None, &self.looks)
    }
}

impl Cache {
    /// The cell of a text that came before, or `None` the first time (and always when not even
    /// one picture fits the memory of the cache).
    fn cell(&mut self, hash: u64, svg: &str) -> Option<Cell> {
        if self.capacity == 0 {
            return None;
        }
        if let Some(i) = self
            .entries
            .iter()
            .position(|e| e.hash == hash && *e.svg == *svg)
        {
            let e = self.entries.remove(i)?;
            let cell = e.cell.clone();
            self.entries.push_back(e);
            return Some(cell);
        }
        if self.seen.contains(&hash) {
            let cell: Cell = Arc::new(OnceLock::new());
            self.entries.push_back(Entry {
                hash,
                svg: Arc::from(svg),
                cell: cell.clone(),
            });
            while self.entries.len() > self.capacity {
                self.entries.pop_front();
            }
            return Some(cell);
        }
        self.seen.push_back(hash);
        if self.seen.len() > SEEN {
            self.seen.pop_front();
        }
        None
    }
}

pub(crate) fn premultiply([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    let m = |c: u8| div255(u32::from(c) * u32::from(a)) as u8;
    [m(r), m(g), m(b), a]
}

/// `x / 255`, rounded, for `x` up to 255 * 255.
#[inline]
fn div255(x: u32) -> u32 {
    (x + 128 + ((x + 128) >> 8)) >> 8
}

/// `c * k / 65536`, rounded; `k` is at most 65536.
#[inline]
fn scale(c: u8, k: u32) -> u32 {
    (u32::from(c) * k + 32_768) >> 16
}

/// Lays premultiplied `src`, times `k` / 65536, over `dst`; `first`: `dst` is empty.
fn over(dst: &mut [u8], src: &[u8], k: u32, first: bool) {
    if first && k >= 65_536 {
        dst.copy_from_slice(src);
        return;
    }
    let pairs = dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0);
    for (d, s) in pairs {
        if *s == [0, 0, 0, 0] {
            if first {
                *d = [0, 0, 0, 0];
            }
            continue;
        }
        let s = s.map(|c| scale(c, k));
        let inv = if first { 0 } else { 255 - s[3] };
        for (d, s) in d.iter_mut().zip(s) {
            *d = (s + div255(u32::from(*d) * inv)).min(255) as u8;
        }
    }
}

/// Lays one premultiplied colour, times `k` / 65536, over all of `dst`.
fn fill(dst: &mut [u8], c: [u8; 4], k: u32, first: bool) {
    let s = c.map(|c| scale(c, k));
    let inv = if first { 0 } else { 255 - s[3] };
    for d in dst.as_chunks_mut::<4>().0 {
        for (d, s) in d.iter_mut().zip(s) {
            *d = (s + div255(u32::from(*d) * inv)).min(255) as u8;
        }
    }
}

/// A grade for 8-bit values: white balance, exposure and contrast per channel from tables, then
/// saturation, exactly as `cinecut_perception::look::grade_rgb` computes them.
struct GradeTable {
    pre: [[f64; 256]; 3],
    saturation: f64,
}

impl GradeTable {
    fn new(g: &Grade) -> GradeTable {
        use cinecut_perception::look::{from_linear, mid_grey, to_linear};
        let gain = 2f64.powf(g.exposure);
        let wb = [1.0 + 0.2 * g.temp, 1.0 - 0.2 * g.tint, 1.0 - 0.2 * g.temp];
        let p = mid_grey();
        let mut pre = [[0.0; 256]; 3];
        for (i, table) in pre.iter_mut().enumerate() {
            for (v, out) in table.iter_mut().enumerate() {
                let c = from_linear((to_linear(v as f64 / 255.0) * wb[i] * gain).clamp(0.0, 1.0));
                *out = p + (c - p) * g.contrast;
            }
        }
        GradeTable {
            pre,
            saturation: g.saturation,
        }
    }

    /// Grades one premultiplied pixel.
    fn apply(&self, px: &mut [u8; 4]) {
        let a = u32::from(px[3]);
        if a == 0 {
            return;
        }
        let opaque = a == 255;
        let straight = |c: u8| {
            if opaque {
                usize::from(c)
            } else {
                ((u32::from(c) * 255 + a / 2) / a).min(255) as usize
            }
        };
        let c = [
            self.pre[0][straight(px[0])],
            self.pre[1][straight(px[1])],
            self.pre[2][straight(px[2])],
        ];
        let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        for i in 0..3 {
            let v = (y + (c[i] - y) * self.saturation).clamp(0.0, 1.0);
            let straight = (v * 255.0).round() as u32;
            px[i] = if opaque {
                straight as u8
            } else {
                div255(straight * a) as u8
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_helpers_are_exact() {
        for x in 0..=255 * 255 {
            assert_eq!(div255(x), (f64::from(x) / 255.0).round() as u32, "{x}");
        }
        assert_eq!(scale(200, 65_536), 200);
        assert_eq!(scale(200, 32_768), 100);
    }

    #[test]
    fn layers_lie_over_each_other_like_porter_duff() {
        let mut dst = vec![0u8; 8];
        fill(&mut dst, premultiply([255, 0, 0, 255]), 65_536, true);
        assert_eq!(&dst[..4], &[255, 0, 0, 255]);
        // Half-transparent white over red.
        over(&mut dst, &[128, 128, 128, 128, 0, 0, 0, 0], 65_536, false);
        assert_eq!(&dst[..4], &[255, 128, 128, 255]);
        assert_eq!(&dst[4..], &[255, 0, 0, 255]);
        // Opacity 0.5 of an opaque blue on an empty canvas.
        let mut d = vec![9u8; 4];
        over(&mut d, &[0, 0, 255, 255], 32_768, true);
        assert_eq!(d, vec![0, 0, 128, 128]);
    }

    #[test]
    fn the_grade_table_agrees_with_the_grade_of_looks() {
        let g = Grade {
            exposure: 0.7,
            contrast: 1.3,
            saturation: 0.4,
            temp: 0.5,
            tint: -0.3,
        };
        let t = GradeTable::new(&g);
        for &rgb in &[[255u8, 0, 0], [10, 200, 90], [128, 128, 128], [0, 0, 0]] {
            let mut px = [rgb[0], rgb[1], rgb[2], 255];
            t.apply(&mut px);
            let want = cinecut_perception::look::grade_rgb(&g, rgb.map(|c| f64::from(c) / 255.0))
                .map(|c| (c * 255.0).round() as u8);
            assert_eq!(&px[..3], &want[..], "{rgb:?}");
        }
    }

    #[test]
    fn a_text_is_kept_when_it_comes_again() {
        let mut c = Cache {
            capacity: 2,
            seen: VecDeque::new(),
            entries: VecDeque::new(),
        };
        assert!(c.cell(1, "a").is_none());
        let first = c.cell(1, "a").unwrap();
        let again = c.cell(1, "a").unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        // The same hash with another text is another picture.
        assert!(c.cell(1, "b").is_some());
        assert!(c.cell(2, "c").is_none());
        assert!(c.cell(2, "c").is_some());
        assert_eq!(c.entries.len(), 2, "bounded");
    }
}
