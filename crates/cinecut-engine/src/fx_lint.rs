//! Lint of drawings and effects (P12.5), on the frames the timeline shows of each painted clip.
//!
//! - What a frame shows is read from its parsed drawings without drawing them
//!   (`cinecut_effects::Composer::facts`), at evenly spread samples: about 5 a second, at most
//!   39 a clip, so a long clip costs what a short one does.
//! - `TEXT_TOO_SMALL` and `TEXT_OUTSIDE_SAFE_AREA` judge the texts of drawings with the
//!   thresholds of titles. Boxes and sizes are placed by the overlay's transform at each sample
//!   (keys included); what its crop or opacity hides does not count. A text is outside when it
//!   leaves the 90 % area in more than half of the samples where it shows (a slide-in is not);
//!   its size is the one it shows in the most samples.
//! - `EFFECT_EMPTY`: a drawn source that shows nothing, an effect that shows nothing although
//!   its picture does, or one that only shows its picture unchanged, in every sample and in every
//!   frame where the layers change (up to [`EXTRA_FRAMES`]).
//! - `FLASHING`, only for an explicit lint and an export: small frames drawn over a neutral grey
//!   picture, judged by `perception::video::flashes`. Clips whose layers change fewer than eight
//!   times in every second are not drawn at all; neither are overlays too small to flash.
//! - Answers are kept by the key of the paint's pictures (`Prepared::key`) and the frames they
//!   cover, bounded. A paint whose files cannot be loaded gives no answers (`MISSING_*` says
//!   why); a project without drawings and effects costs nothing here.

use crate::Engine;
use cinecut_core::effect::DrawingSource;
use cinecut_core::plan::{Paint, paint_of};
use cinecut_core::project::{Clip, PlacedKind, Project, Transform};
use cinecut_core::time::Rate;
use cinecut_core::validate::{self, Diagnostic, Severity};
use cinecut_effects::{Composer, Facts, Library, Shows, sample_frames};
use cinecut_lang::fx::Place;
use cinecut_perception::video::{FLASH_CELLS, Flashing, flashes};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Answers of each kind kept between calls.
const KEPT: usize = 256;
/// The longer side of the frames drawn for flashes.
const SMALL: u32 = 160;
/// Frames where the layers change, checked besides the samples before a part is called empty.
pub const EXTRA_FRAMES: usize = 400;

/// What the lint of drawings and effects has done since the engine started: for tests and
/// measurements.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LintWork {
    /// Painted clips whose files were loaded and keyed.
    pub prepared: usize,
    /// Composers built (each compiles and binds the clip's drawing and effects).
    pub composers: usize,
    /// Frames whose facts were read.
    pub facts: usize,
    /// Frames whose brightness was computed for flashes.
    pub grids: usize,
    /// Time spent.
    pub time: Duration,
}

/// The answers of the lint of drawings and effects, kept in the engine between calls.
#[derive(Debug, Clone, Default)]
pub(crate) struct Answers {
    facts: Kept<Arc<ClipFacts>>,
    flashes: Kept<Arc<Vec<Flashing>>>,
    work: LintWork,
}

/// A map that forgets its oldest entries beyond [`KEPT`].
#[derive(Debug, Clone)]
struct Kept<T> {
    map: HashMap<String, T>,
    order: VecDeque<String>,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Kept {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T: Clone> Kept<T> {
    fn get(&self, key: &str) -> Option<T> {
        self.map.get(key).cloned()
    }

    fn put(&mut self, key: String, value: T) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > KEPT {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

/// Facts of the frames of one paint: at the samples, and at frames where its layers change
/// (read only when a part looked empty at every sample).
#[derive(Debug, Default)]
struct ClipFacts {
    samples: Vec<(i64, Facts)>,
    extra: Vec<(i64, Facts)>,
}

/// A painted clip as the timeline first shows it.
struct Shown {
    clip: String,
    /// Timeline frame of its frame 0.
    start: i64,
    /// Its frames the timeline shows, from 0.
    frames: i64,
    overlay: bool,
}

/// Where the painted frame of a clip lands in the frame at one of its frames.
#[derive(Debug, Clone, Copy)]
struct Placing {
    scale: (f64, f64),
    offset: (f64, f64),
    /// The part of the painted frame that is shown (x0, y0, x1, y1).
    window: [f64; 4],
    /// The overlay's scale (1 on V1).
    user_scale: f64,
    /// Its share of the frame's area.
    area: f64,
}

impl Placing {
    fn rect(&self, r: [f32; 4]) -> [f64; 4] {
        let [x, y, w, h] = r.map(f64::from);
        [
            self.offset.0 + x * self.scale.0,
            self.offset.1 + y * self.scale.1,
            w * self.scale.0,
            h * self.scale.1,
        ]
    }

    /// The box meets the shown part of the painted frame.
    fn shows(&self, r: [f32; 4]) -> bool {
        let [x, y, w, h] = r.map(f64::from);
        let [x0, y0, x1, y1] = self.window;
        x < x1 && x + w > x0 && y < y1 && y + h > y0
    }
}

/// The placing of clip frame `n`; `None` when the overlay is invisible then.
fn placing(c: &Clip, overlay: bool, frame: (u32, u32), fps: Rate, n: i64) -> Option<Placing> {
    let (fw, fh) = (f64::from(frame.0), f64::from(frame.1));
    if !overlay {
        return Some(Placing {
            scale: (1.0, 1.0),
            offset: (0.0, 0.0),
            window: [0.0, 0.0, fw, fh],
            user_scale: 1.0,
            area: 1.0,
        });
    }
    let tr = c.transform_at(fps.frames_to_time(n)).unwrap_or_default();
    if tr.opacity <= 0.0 {
        return None;
    }
    // With effects the crop is the paint's; the overlay places the painted frame uncut.
    let crop = if c.fx.is_empty() { tr.crop } else { [0.0; 4] };
    let r = Transform { crop, ..tr }.rect(frame, frame)?;
    let (cx, cy, cw, ch) = r.crop;
    let (cx, cy, cw, ch) = (
        f64::from(cx),
        f64::from(cy),
        f64::from(cw.max(1)),
        f64::from(ch.max(1)),
    );
    let (sx, sy) = (f64::from(r.w) / cw, f64::from(r.h) / ch);
    let (x, y) = (r.x as f64, r.y as f64);
    let seen_w = (x + f64::from(r.w)).min(fw) - x.max(0.0);
    let seen_h = (y + f64::from(r.h)).min(fh) - y.max(0.0);
    Some(Placing {
        scale: (sx, sy),
        offset: (x - cx * sx, y - cy * sy),
        window: [cx, cy, cx + cw, cy + ch],
        user_scale: tr.scale,
        area: (seen_w.max(0.0) * seen_h.max(0.0)) / (fw * fh),
    })
}

/// The size of the frames drawn for flashes: the frame's shape, its longer side [`SMALL`].
fn small_size((w, h): (u32, u32)) -> (u32, u32) {
    let (w, h) = (w.max(1), h.max(1));
    if w >= h {
        let sh = (u64::from(SMALL) * u64::from(h) / u64::from(w)).max(2) as u32;
        (SMALL, sh)
    } else {
        let sw = (u64::from(SMALL) * u64::from(w) / u64::from(h)).max(2) as u32;
        (sw, SMALL)
    }
}

/// True when some second holds at least eight changes: only then can a cell move eight times.
fn may_flash(changes: &[i64], fps: Rate) -> bool {
    let second = i64::from(fps.num.div_ceil(fps.den.max(1)));
    changes.windows(8).any(|w| w[7] - w[0] < second)
}

/// Every painted clip, once, where the timeline first shows it.
fn shown_clips(p: &Project) -> Vec<Shown> {
    let mut out: Vec<Shown> = Vec::new();
    let mut add = |clip: &str, start: i64, frames: i64, overlay: bool| {
        let painted = p.clips.get(clip).is_some_and(|c| p.is_painted(c));
        if painted && !out.iter().any(|s| s.clip == clip && s.overlay == overlay) {
            out.push(Shown {
                clip: clip.to_string(),
                start,
                frames,
                overlay,
            });
        }
    };
    for x in p.layout() {
        if let PlacedKind::Clip { clip, .. } = &x.kind {
            add(clip, x.start, x.frames, false);
        }
    }
    for x in p.overlay_layout() {
        add(&x.clip, x.start, x.frames, true);
    }
    out
}

/// The findings that meet the timeline frames `range` (all of them without one).
pub(crate) fn in_range(
    diags: Vec<Diagnostic>,
    range: Option<(i64, i64)>,
    fps: Rate,
) -> Vec<Diagnostic> {
    let Some((from, to)) = range else {
        return diags;
    };
    let (from, to) = (fps.frames_to_time(from), fps.frames_to_time(to));
    diags
        .into_iter()
        .filter(|d| d.range.is_none_or(|(s, e)| s < to && e > from))
        .collect()
}

/// A project with a drawing or an effect somewhere.
fn has_paint(p: &Project) -> bool {
    p.assets.values().any(|a| a.is_drawn()) || p.clips.values().any(|c| !c.fx.is_empty())
}

impl Engine {
    /// Lint with the drawings and effects of the timeline judged, then the project's policy.
    /// `flashing`: judge flashes too (an explicit lint, an export).
    pub(crate) fn lint_full(&mut self, p: &Project, flashing: bool) -> Vec<Diagnostic> {
        let mut out = crate::lint::checks(
            p,
            &self.cache,
            self.transcriber.as_ref().map(|t| t.key()),
            self.backend().map(|b| b.caps.tonemap),
        );
        if has_paint(p) {
            let started = Instant::now();
            for s in shown_clips(p) {
                self.lint_clip(p, &s, flashing, &mut out);
            }
            self.fx_lint.work.time += started.elapsed();
        }
        validate::apply_policy(p, &mut out);
        out
    }

    /// Only the `FLASHING` findings, after the project's policy (for an export).
    pub(crate) fn lint_flashing(&mut self, p: &Project) -> Vec<Diagnostic> {
        let mut out = Vec::new();
        if has_paint(p) {
            let started = Instant::now();
            for s in shown_clips(p) {
                self.lint_clip_flashing(p, &s, &mut out);
            }
            self.fx_lint.work.time += started.elapsed();
        }
        validate::apply_policy(p, &mut out);
        out
    }

    /// What the lint of drawings and effects has done so far.
    pub fn lint_work(&self) -> LintWork {
        self.fx_lint.work
    }

    /// The paint of a shown clip with its files loaded, the key of its pictures and the frames
    /// shown; `None` when there is nothing to judge or a file cannot be loaded.
    fn prepared(
        &mut self,
        p: &Project,
        s: &Shown,
    ) -> Option<(Box<Paint>, Arc<Library>, String, i64)> {
        let c = p.clips.get(&s.clip)?;
        let paint = paint_of(p, c)?;
        let shown = s.frames.min(paint.clip_frames);
        if shown <= 0 {
            return None;
        }
        self.fx_lint.work.prepared += 1;
        let prepared = self
            .shelf
            .prepare(&self.fs, &self.base_dir, [&*paint])
            .ok()?;
        let key = prepared.key(&paint)?.to_string();
        Some((paint, Arc::clone(&prepared.library), key, shown))
    }

    fn lint_clip(&mut self, p: &Project, s: &Shown, flashing: bool, out: &mut Vec<Diagnostic>) {
        let Some((paint, library, key, shown)) = self.prepared(p, s) else {
            return;
        };
        let Some(c) = p.clips.get(&s.clip) else {
            return;
        };
        let fps = p.settings.fps;
        let frame = paint.frame;
        let mut composer: Option<Composer> = None;
        let facts_key = format!("{key}/{}/{shown}", paint.clip_frames);
        let facts = match self.fx_lint.facts.get(&facts_key) {
            Some(f) => f,
            None => {
                let work = &mut self.fx_lint.work;
                let size = small_size(frame);
                let f = Arc::new(
                    build(&paint, &library, size, s.overlay, work, &mut composer)
                        .map(|c| read_facts(c, shown, fps, work))
                        .unwrap_or_default(),
                );
                self.fx_lint.facts.put(facts_key, Arc::clone(&f));
                f
            }
        };
        let placings: HashMap<i64, Option<Placing>> = (facts.samples.iter())
            .chain(&facts.extra)
            .map(|(n, _)| (*n, placing(c, s.overlay, frame, fps, *n)))
            .collect();
        judge_texts(p, &paint, s, &facts, &placings, out);
        judge_parts(p, &paint, s, shown, &facts, out);
        if flashing {
            self.flashing(p, s, &paint, &library, &key, shown, &mut composer, out);
        }
    }

    fn lint_clip_flashing(&mut self, p: &Project, s: &Shown, out: &mut Vec<Diagnostic>) {
        let Some((paint, library, key, shown)) = self.prepared(p, s) else {
            return;
        };
        let mut composer = None;
        self.flashing(p, s, &paint, &library, &key, shown, &mut composer, out);
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the parts of one clip's lint, passed once"
    )]
    fn flashing(
        &mut self,
        p: &Project,
        s: &Shown,
        paint: &Paint,
        library: &Arc<Library>,
        key: &str,
        shown: i64,
        composer: &mut Option<Composer>,
        out: &mut Vec<Diagnostic>,
    ) {
        let Some(c) = p.clips.get(&s.clip) else {
            return;
        };
        let fps = p.settings.fps;
        // An overlay that never covers the area of a flash cannot flash.
        if s.overlay {
            let largest = sample_frames(shown, fps)
                .into_iter()
                .filter_map(|n| placing(c, true, paint.frame, fps, n))
                .map(|pl| pl.area)
                .fold(0.0, f64::max);
            if largest < FLASH_CELLS as f64 / 64.0 {
                return;
            }
        }
        let flash_key = format!("{key}/{shown}/{}", s.overlay);
        let runs = match self.fx_lint.flashes.get(&flash_key) {
            Some(r) => r,
            None => {
                let work = &mut self.fx_lint.work;
                let size = small_size(paint.frame);
                let runs = build(paint, library, size, s.overlay, work, composer)
                    .map(|c| flash_runs(c, shown, fps, work))
                    .unwrap_or_default();
                let runs = Arc::new(runs);
                self.fx_lint.flashes.put(flash_key, Arc::clone(&runs));
                runs
            }
        };
        let at = |n: usize| fps.frames_to_time(s.start + n as i64);
        for r in runs.iter() {
            out.push(
                Diagnostic::new(
                    Severity::Warn,
                    "FLASHING",
                    s.clip.clone(),
                    format!(
                        "its drawings and effects flash up to {} times in one second over a tenth of the frame or more; more than 3 flashes a second can trigger seizures (WCAG 2.3.1): slow them to at most 3 a second, make the flashing part smaller or lower its contrast. Judged over a neutral grey picture: the footage itself, what lies under an overlay and saturated red flashes are not judged",
                        r.flashes
                    ),
                )
                .at(at(r.first), at(r.last + 1)),
            );
        }
    }
}

/// The composer of `paint`, built once per call at the small size of flashes (facts do not
/// depend on the size); `None` when it cannot be built (eval reports why).
fn build<'c>(
    paint: &Paint,
    library: &Arc<Library>,
    size: (u32, u32),
    alpha: bool,
    work: &mut LintWork,
    slot: &'c mut Option<Composer>,
) -> Option<&'c Composer> {
    if slot.is_none() {
        work.composers += 1;
        *slot = Composer::new(paint, Arc::clone(library), size, alpha).ok();
    }
    slot.as_ref()
}

/// Facts at the samples of the `shown` frames, and at the frames where the layers change when
/// a part looks empty at every sample. A frame that cannot be read is left out (eval checks
/// frames, renders report the rest).
fn read_facts(c: &Composer, shown: i64, fps: Rate, work: &mut LintWork) -> ClipFacts {
    let mut read = |frames: &[i64]| -> Vec<(i64, Facts)> {
        work.facts += frames.len();
        frames
            .iter()
            .filter_map(|&n| c.facts(n).ok().map(|f| (n, f)))
            .collect()
    };
    let samples_at = sample_frames(shown, fps);
    let samples = read(&samples_at);
    let empty = |f: &Facts| {
        f.source.as_ref().is_some_and(|s| s.shows == Shows::Nothing)
            || f.effects.iter().any(|e| e.shows != Shows::Something)
    };
    let mut extra = Vec::new();
    if !samples.is_empty() && samples.iter().all(|(_, f)| empty(f)) {
        let changes: Vec<i64> = c
            .changes(0..shown)
            .unwrap_or_default()
            .into_iter()
            .filter(|n| !samples_at.contains(n))
            .collect();
        let step = changes.len().div_ceil(EXTRA_FRAMES).max(1);
        let picked: Vec<i64> = changes.into_iter().step_by(step).collect();
        extra = read(&picked);
    }
    ClipFacts { samples, extra }
}

/// The flashing runs of the `shown` frames, by frame.
fn flash_runs(c: &Composer, shown: i64, fps: Rate, work: &mut LintWork) -> Vec<Flashing> {
    let Ok(changes) = c.changes(0..shown) else {
        return Vec::new();
    };
    if !may_flash(&changes, fps) {
        return Vec::new();
    }
    let Ok(grids) = c.luminance(0..shown) else {
        return Vec::new();
    };
    work.grids += grids.len();
    flashes(&grids, fps)
}

/// "effect lower" or "drawing".
fn part_name(paint: &Paint, effect: Option<usize>) -> String {
    match effect.and_then(|i| paint.fx.get(i)) {
        Some(u) => format!("effect {}", u.effect),
        None => match paint.drawing.as_ref().map(|d| &d.source) {
            Some(DrawingSource::Effect { name }) => format!("drawing {name}"),
            _ => "drawing".to_string(),
        },
    }
}

/// "effect lower, line 4:7 of its definition", "drawing, line 3:12 of its SVG" or "drawing,
/// cards/card.svg line 3:12".
fn whom(paint: &Paint, effect: Option<usize>, place: &Place) -> String {
    let part = part_name(paint, effect);
    let drawn_by_effect = matches!(
        paint.drawing.as_ref().map(|d| &d.source),
        Some(DrawingSource::Effect { .. })
    );
    let of = match (&place.file, effect.is_some() || drawn_by_effect) {
        (Some(_), _) => "",
        (None, true) => " of its definition",
        (None, false) => " of its SVG",
    };
    format!("{part}, {place}{of}")
}

/// A text of a definition: the part it belongs to, its file and line and column.
type TextKey = (Option<usize>, Option<String>, u32, u32);

/// A text where one sample shows it.
struct Seen {
    n: i64,
    rect: [f64; 4],
    font_px: f64,
    text: String,
    user_scale: f64,
}

fn judge_texts(
    p: &Project,
    paint: &Paint,
    s: &Shown,
    facts: &ClipFacts,
    placings: &HashMap<i64, Option<Placing>>,
    out: &mut Vec<Diagnostic>,
) {
    let fps = p.settings.fps;
    let frame = (p.settings.width, p.settings.height);
    let (fw, fh) = (f64::from(frame.0), f64::from(frame.1));
    // Each text of the definitions, by its place.
    let mut texts: BTreeMap<TextKey, (Place, Vec<Seen>)> = BTreeMap::new();
    for (n, f) in &facts.samples {
        let Some(Some(pl)) = placings.get(n) else {
            continue;
        };
        for t in &f.texts {
            if !pl.shows(t.rect) {
                continue;
            }
            let key = (
                t.effect,
                t.place.file.clone(),
                t.place.span.line,
                t.place.span.col,
            );
            let entry = texts
                .entry(key)
                .or_insert_with(|| (t.place.clone(), Vec::new()));
            entry.1.push(Seen {
                n: *n,
                rect: pl.rect(t.rect),
                font_px: f64::from(t.font_px) * (pl.scale.0 * pl.scale.1).sqrt(),
                text: t.text.clone(),
                user_scale: pl.user_scale,
            });
        }
    }
    let at = |n: i64| fps.frames_to_time(s.start + n);
    let short = frame.0.min(frame.1);
    for ((effect, ..), (place, seen)) in texts {
        let whom = whom(paint, effect, &place);
        let outside: Vec<&Seen> = seen
            .iter()
            .filter(|v| {
                let [x, y, w, h] = v.rect;
                x < fw * 0.05 || y < fh * 0.05 || x + w > fw * 0.95 || y + h > fh * 0.95
            })
            .collect();
        if let (true, Some(first), Some(last)) = (
            outside.len() * 2 > seen.len(),
            outside.first(),
            outside.last(),
        ) {
            let [x, y, w, h] = last.rect;
            out.push(
                Diagnostic::new(
                    Severity::Warn,
                    "TEXT_OUTSIDE_SAFE_AREA",
                    s.clip.clone(),
                    format!(
                        "text \"{}\" ({whom}): box at ({x:.0}, {y:.0}) size {w:.0}x{h:.0} leaves the 90% title-safe area of {}x{} in {} of the {} sampled frames that show it; move it inward or shorten it",
                        last.text,
                        frame.0,
                        frame.1,
                        outside.len(),
                        seen.len()
                    ),
                )
                .at(at(first.n), at(last.n + 1)),
            );
        }
        // The size shown in the most samples (to half a pixel; a tie takes the larger).
        let mut sizes: BTreeMap<i64, Vec<&Seen>> = BTreeMap::new();
        for v in &seen {
            sizes
                .entry((v.font_px * 2.0).round() as i64)
                .or_default()
                .push(v);
        }
        let Some((_, most)) = sizes.iter().max_by_key(|(_, v)| v.len()) else {
            continue;
        };
        let (Some(first), Some(last)) = (most.first(), most.last()) else {
            continue;
        };
        let px = first.font_px;
        let size = px / f64::from(short);
        if size >= crate::lint::TEXT_MIN_SIZE {
            continue;
        }
        let factor = crate::lint::TEXT_MIN_SIZE / size.max(1e-6);
        let larger = if s.overlay && first.user_scale < 1.0 {
            format!(
                ", or show the overlay larger (scale {:.2})",
                first.user_scale
            )
        } else {
            String::new()
        };
        out.push(
            Diagnostic::new(
                Severity::Warn,
                "TEXT_TOO_SMALL",
                s.clip.clone(),
                format!(
                    "text \"{}\" ({whom}): font height {:.1}% of the shorter side of the frame ({px:.0} px at {short}p) is below {:.1}%; hard to read on small screens — make its font-size {factor:.1}x larger{larger}",
                    first.text,
                    size * 100.0,
                    crate::lint::TEXT_MIN_SIZE * 100.0
                ),
            )
            .at(at(first.n), at(last.n + 1)),
        );
    }
}

/// `(x, y) size WxH` of a box.
fn boxed([x, y, w, h]: [f32; 4]) -> String {
    format!("({x:.0}, {y:.0}) size {w:.0}x{h:.0}")
}

/// The union of boxes.
fn union(boxes: impl Iterator<Item = [f32; 4]>) -> Option<[f32; 4]> {
    boxes.fold(None, |acc: Option<[f32; 4]>, [x, y, w, h]| {
        Some(match acc {
            None => [x, y, w, h],
            Some([ax, ay, aw, ah]) => {
                let (x0, y0) = (ax.min(x), ay.min(y));
                let (x1, y1) = ((ax + aw).max(x + w), (ay + ah).max(y + h));
                [x0, y0, x1 - x0, y1 - y0]
            }
        })
    })
}

fn judge_parts(
    p: &Project,
    paint: &Paint,
    s: &Shown,
    shown: i64,
    facts: &ClipFacts,
    out: &mut Vec<Diagnostic>,
) {
    let all: Vec<&Facts> = (facts.samples.iter())
        .chain(&facts.extra)
        .map(|(_, f)| f)
        .collect();
    if all.is_empty() {
        return;
    }
    let fps = p.settings.fps;
    let range = (
        fps.frames_to_time(s.start),
        fps.frames_to_time(s.start + shown),
    );
    let checked = all.len();
    let frame = format!("{}x{}", paint.frame.0, paint.frame.1);
    let empty = |code_msg: String| {
        Diagnostic::new(Severity::Warn, "EFFECT_EMPTY", s.clip.clone(), code_msg)
            .at(range.0, range.1)
    };
    // The drawn source.
    let sources: Vec<_> = all.iter().filter_map(|f| f.source.as_ref()).collect();
    let source_empty =
        sources.len() == checked && sources.iter().all(|p| p.shows == Shows::Nothing);
    if source_empty {
        let place = if paint.crop == [0.0; 4] || paint.fx.is_empty() {
            format!("outside the {frame} frame")
        } else {
            "outside its cropped picture".to_string()
        };
        let msg = match union(sources.iter().filter_map(|p| p.outside)) {
            Some(b) => format!(
                "the {} shows nothing in all {checked} frames checked: what it draws lies {place}, at {} px of the frame; move it into the frame (check the viewBox and the coordinates)",
                part_name(paint, None),
                boxed(b)
            ),
            None => format!(
                "the {} shows nothing in all {checked} frames checked: every shape is transparent, unpainted or hidden; give it a fill or a stroke, or remove the clip",
                part_name(paint, None)
            ),
        };
        out.push(empty(msg));
    }
    for (i, u) in paint.fx.iter().enumerate() {
        let parts: Vec<_> = all.iter().filter_map(|f| f.effects.get(i)).collect();
        if parts.len() != checked {
            continue;
        }
        let definition = format!("inspect q=effects id={}", u.effect);
        if parts.iter().all(|e| e.shows == Shows::PictureOnly) {
            out.push(empty(format!(
                "effect {} changes nothing: it shows the clip's picture as it is in all {checked} frames checked; remove it from the clip, or check what it draws (opacity, conditions; {definition})",
                u.effect
            )));
            continue;
        }
        // Nothing, although its picture shows something in some frame.
        let input_seen = all.iter().any(|f| match i.checked_sub(1) {
            Some(j) => f.effects.get(j).is_some_and(|e| e.shows != Shows::Nothing),
            None => f.source.as_ref().is_none_or(|s| s.shows != Shows::Nothing),
        });
        if input_seen && parts.iter().all(|e| e.shows == Shows::Nothing) {
            let lies = match union(parts.iter().filter_map(|e| e.outside)) {
                Some(b) => format!(
                    "; what it draws lies outside the {frame} frame, at {} px",
                    boxed(b)
                ),
                None => String::new(),
            };
            out.push(empty(format!(
                "effect {} shows nothing in all {checked} frames checked: it hides the clip's picture and draws nothing visible{lies}; show `picture` in it or draw inside the frame ({definition})",
                u.effect
            )));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_changes_in_a_second_may_flash() {
        let fps = Rate { num: 25, den: 1 };
        assert!(may_flash(&[0, 3, 6, 9, 12, 15, 18, 21], fps));
        assert!(may_flash(&[0, 3, 6, 9, 12, 15, 18, 24], fps));
        assert!(!may_flash(&[0, 3, 6, 9, 12, 15, 18, 25], fps));
        assert!(!may_flash(&[0, 1, 2, 3, 4, 5, 6], fps));
        assert!(!may_flash(&[0], fps));
    }

    #[test]
    fn small_frames_keep_the_shape() {
        assert_eq!(small_size((1920, 1080)), (160, 90));
        assert_eq!(small_size((1080, 1920)), (90, 160));
        assert_eq!(small_size((640, 480)), (160, 120));
    }

    #[test]
    fn answers_forget_the_oldest() {
        let mut k: Kept<usize> = Kept::default();
        for i in 0..KEPT + 3 {
            k.put(i.to_string(), i);
        }
        assert_eq!(k.get("0"), None);
        assert_eq!(k.get("2"), None);
        assert_eq!(k.get("3"), Some(3));
        assert_eq!(k.map.len(), KEPT);
        k.put("3".into(), 30);
        assert_eq!((k.get("3"), k.order.len()), (Some(30), KEPT));
    }
}
