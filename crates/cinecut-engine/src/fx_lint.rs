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
//!   picture, judged by `perception::video::flashes`. The clips are drawn together on up to
//!   [`THREADS`] threads, which take blocks of [`BLOCK`] frames in turn and look at the cancel
//!   token before each (a cancelled run keeps no answer); at most twice as many clips as threads
//!   are open at once. A grid does not depend on where a block starts, so the answers are those
//!   of one thread. Clips whose layers change fewer than eight times in every second are not
//!   drawn at all; neither are overlays too small to flash.
//! - `BAD_EFFECT` (an error): a frame that cannot be drawn (eval checks only the first, middle and
//!   last), at the first such frame, with how many of the frames checked fail; or a clip whose
//!   drawing and effects cannot be prepared, when validation has not said so. The frames that
//!   could be read are still judged for texts; no part is called empty then.
//! - One definition, one finding: the findings of an effect (or a drawing made by one) about the
//!   same place and the same problem on several clips are one, at the first clip, naming up to
//!   three more. `EFFECT_EMPTY` of an effect that works on other clips says so. Inline and file
//!   drawings, one asset each, keep their own findings.
//! - Answers are kept by the key of the paint's pictures (`Prepared::key`) and the frames they
//!   cover, bounded. A paint whose files cannot be loaded gives no answers (`MISSING_*` says
//!   why); a project without drawings and effects costs nothing here.

use crate::Engine;
use cinecut_effects::{Composer, Facts, FrameError, Library, Shows, sample_frames};
use cinecut_lang::fx::{FxError, Place};
use cinecut_media::CancelToken;
use cinecut_model::effect::DrawingSource;
use cinecut_model::plan::{Paint, paint_of};
use cinecut_model::project::{Clip, PlacedKind, Project, Transform};
use cinecut_model::time::Rate;
use cinecut_model::validate::{self, Diagnostic, Severity};
use cinecut_perception::video::{FLASH_CELLS, Flashing, Grid, flashes};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Answers of each kind kept between calls.
const KEPT: usize = 256;
/// The longer side of the frames drawn for flashes.
const SMALL: u32 = 160;
/// Frames where the layers change, checked besides the samples before a part is called empty.
pub const EXTRA_FRAMES: usize = 400;
/// Frames drawn for flashes as one piece of work, between two looks at the cancel token.
pub const BLOCK: i64 = 64;
/// Threads that draw frames for flashes: the cores, at most as many as the painters use.
pub const THREADS: usize = 6;

/// A shown clip's paint with its files loaded, the key of its pictures and the frames shown.
type Prepared = (Box<Paint>, Arc<Library>, String, i64);

/// The key of a clip's facts.
fn facts_key(key: &str, paint: &Paint, shown: i64) -> String {
    format!("{key}/{}/{shown}", paint.clip_frames)
}

/// Threads that draw and read frames: the cores, at most [`THREADS`].
fn lint_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(THREADS)
}

/// What drawing every frame of a clip found: its flashing runs, or the first frame that cannot
/// be drawn.
type FlashAnswer = Result<Vec<Flashing>, FrameError>;

/// A clip whose flashes are reported: its answer kept from before, or what is needed to draw it.
struct Pending {
    paint: Box<Paint>,
    library: Arc<Library>,
    /// The key of its answer.
    key: String,
    shown: i64,
    overlay: bool,
    answer: Option<Arc<FlashAnswer>>,
}

/// Drawing for flashes was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cancelled;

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
    flashes: Kept<Arc<FlashAnswer>>,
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
/// (read only when a part looked empty at every sample), and what could not be read.
#[derive(Debug, Default)]
struct ClipFacts {
    samples: Vec<(i64, Facts)>,
    extra: Vec<(i64, Facts)>,
    failure: Option<Failure>,
}

/// Why frames of a paint cannot be read.
#[derive(Debug)]
enum Failure {
    /// Its composer cannot be built.
    Prepare(FxError),
    /// The first frame that fails, and how many of the frames checked fail.
    Frames {
        first: FrameError,
        failed: usize,
        checked: usize,
    },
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

/// A finding of one clip, and what makes it the same finding on another clip.
struct Found {
    diag: Diagnostic,
    /// Findings of one group are about one definition and one problem: they become one.
    group: Option<String>,
    /// The part an `EFFECT_EMPTY` is about ("effect tag"), to say where it does work.
    part: Option<String>,
}

impl Found {
    fn new(diag: Diagnostic, group: Option<String>) -> Found {
        Found {
            diag,
            group,
            part: None,
        }
    }
}

/// What the clips of one lint found, before the findings about one definition are joined.
#[derive(Default)]
struct Findings {
    found: Vec<Found>,
    /// For each effect or drawn effect ("effect tag", "drawing tag"): the clips where it was
    /// judged for `EFFECT_EMPTY`, and those where it was empty.
    judged: BTreeMap<String, BTreeSet<String>>,
    empty: BTreeMap<String, BTreeSet<String>>,
}

impl Findings {
    fn push(&mut self, f: Found) {
        self.found.push(f);
    }

    /// One finding per group, at its first clip on the timeline, naming the other clips.
    fn join(self) -> Vec<Diagnostic> {
        let Findings {
            found,
            judged,
            empty,
        } = self;
        let mut out = Vec::new();
        let mut groups: BTreeMap<String, Vec<Found>> = BTreeMap::new();
        for f in found {
            match &f.group {
                Some(g) => groups.entry(g.clone()).or_default().push(f),
                None => out.push(f.diag),
            }
        }
        for (_, mut members) in groups {
            members.sort_by(|a, b| {
                (a.diag.range.map(|r| r.0))
                    .cmp(&b.diag.range.map(|r| r.0))
                    .then_with(|| a.diag.object.cmp(&b.diag.object))
            });
            let mut members = members.into_iter();
            let Some(first) = members.next() else {
                continue;
            };
            let mut others: Vec<String> = Vec::new();
            for m in members {
                if m.diag.object != first.diag.object && !others.contains(&m.diag.object) {
                    others.push(m.diag.object);
                }
            }
            let mut d = first.diag;
            if !others.is_empty() {
                d.message
                    .push_str(&format!("; also on {}", more_clips(&others)));
            }
            if let Some(part) = &first.part {
                let works = judged.get(part).map_or(0, |j| {
                    j.iter()
                        .filter(|c| empty.get(part).is_none_or(|e| !e.contains(*c)))
                        .count()
                });
                if works > 0 {
                    let these = if others.is_empty() {
                        "this use"
                    } else {
                        "these uses"
                    };
                    let (clips, use_) = if works == 1 {
                        ("clip", "uses")
                    } else {
                        ("clips", "use")
                    };
                    d.message.push_str(&format!(
                        "; it works on {works} other {clips} that {use_} it, so look at the arguments of {these}"
                    ));
                }
            }
            out.push(d);
        }
        out
    }
}

/// "5 more clips: clip_2, clip_3, clip_4, …": at most three names.
fn more_clips(names: &[String]) -> String {
    let n = names.len();
    let named: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
    let rest = if n > 3 { ", …" } else { "" };
    let clips = if n == 1 { "clip" } else { "clips" };
    format!("{n} more {clips}: {}{rest}", named.join(", "))
}

/// The definition a part of a paint comes from, when it is one shared by clips: "effect tag",
/// "drawing tag" for a clip made by an effect; `None` for an inline or file drawing.
fn definition(paint: &Paint, effect: Option<usize>) -> Option<String> {
    match effect {
        Some(i) => paint.fx.get(i).map(|u| format!("effect {}", u.effect)),
        None => match paint.drawing.as_ref().map(|d| &d.source) {
            Some(DrawingSource::Effect { name }) => Some(format!("drawing {name}")),
            _ => None,
        },
    }
}

/// The definitions a paint is made of, when every part is one shared by clips.
fn definitions(paint: &Paint) -> Option<String> {
    let drawn = match paint.drawing.as_ref().map(|d| &d.source) {
        None => String::new(),
        Some(DrawingSource::Effect { name }) => name.clone(),
        Some(_) => return None,
    };
    let effects: Vec<&str> = paint.fx.iter().map(|u| u.effect.as_str()).collect();
    Some(format!("{drawn} | {}", effects.join(" | ")))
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

/// Whether a finding meets the timeline frames `range` (every finding meets none).
fn meets(d: &Diagnostic, range: Option<(i64, i64)>, fps: Rate) -> bool {
    let Some((from, to)) = range else {
        return true;
    };
    let (from, to) = (fps.frames_to_time(from), fps.frames_to_time(to));
    d.range.is_none_or(|(s, e)| s < to && e > from)
}

/// A project with a drawing or an effect somewhere.
fn has_paint(p: &Project) -> bool {
    p.assets.values().any(|a| a.is_drawn()) || p.clips.values().any(|c| !c.fx.is_empty())
}

impl Engine {
    /// Lint as eval shows it: the drawings and effects of the timeline judged without flashes,
    /// then the project's policy.
    pub(crate) fn lint_full(&mut self, p: &Project) -> Vec<Diagnostic> {
        // Without flashes nothing waits for a cancel.
        self.lint_all(p, None).unwrap_or_default()
    }

    /// Lint with flashes too (`inspect q=lint`); `Err` when `cancel` stopped the drawing.
    pub(crate) fn lint_with_flashes(
        &mut self,
        p: &Project,
        cancel: &CancelToken,
    ) -> Result<Vec<Diagnostic>, Cancelled> {
        self.lint_all(p, Some(cancel))
    }

    fn lint_all(
        &mut self,
        p: &Project,
        flashes: Option<&CancelToken>,
    ) -> Result<Vec<Diagnostic>, Cancelled> {
        let mut out = crate::lint::checks(
            p,
            &self.cache,
            self.transcriber.as_ref().map(|t| t.key()),
            self.backend().map(|b| b.caps.tonemap),
        );
        if has_paint(p) {
            let started = Instant::now();
            let mut found = Findings::default();
            let clips = shown_clips(p);
            let prepared: Vec<_> = clips.iter().map(|s| self.prepared(p, s)).collect();
            let fresh = self.read_all_facts(p, &clips, &prepared);
            // Where the findings of each clip end, and its flashes to report.
            let mut ends = Vec::with_capacity(clips.len());
            let mut pending = Vec::with_capacity(clips.len());
            for (s, prep) in clips.iter().zip(prepared) {
                pending.push(prep.and_then(|prep| {
                    self.lint_clip(p, s, prep, &fresh, flashes.is_some(), &out, &mut found)
                }));
                ends.push(found.found.len());
            }
            let drawn = match flashes {
                Some(cancel) => self.draw_flashes(p, &mut pending, cancel),
                None => Ok(()),
            };
            self.fx_lint.work.time += started.elapsed();
            drawn?;
            // The findings of each clip, then those of its flashes, clip by clip.
            let fps = p.settings.fps;
            let mut each = std::mem::take(&mut found.found).into_iter();
            let mut start = 0;
            for ((s, end), pend) in clips.iter().zip(ends).zip(&pending) {
                found.found.extend(each.by_ref().take(end - start));
                start = end;
                if let Some(pend) = pend {
                    flash_findings(pend, s, fps, &mut found.found);
                }
            }
            out.extend(found.join());
        }
        validate::apply_policy(p, &mut out);
        Ok(out)
    }

    /// Only the findings of drawing every frame for flashes (`FLASHING`, and `BAD_EFFECT` for a
    /// frame that cannot be drawn) that meet the timeline frames `range` (all without one), after
    /// the project's policy: for an export.
    pub(crate) fn lint_flashing(
        &mut self,
        p: &Project,
        range: Option<(i64, i64)>,
        cancel: &CancelToken,
    ) -> Result<Vec<Diagnostic>, Cancelled> {
        let mut out = Vec::new();
        if has_paint(p) {
            let started = Instant::now();
            let clips = shown_clips(p);
            let mut pending: Vec<Option<Pending>> =
                clips.iter().map(|s| self.flash_pending(p, s)).collect();
            let drawn = self.draw_flashes(p, &mut pending, cancel);
            self.fx_lint.work.time += started.elapsed();
            drawn?;
            let fps = p.settings.fps;
            let mut found = Findings::default();
            for (s, pend) in clips.iter().zip(&pending) {
                if let Some(pend) = pend {
                    flash_findings(pend, s, fps, &mut found.found);
                }
            }
            found.found.retain(|f| meets(&f.diag, range, fps));
            out = found.join();
        }
        validate::apply_policy(p, &mut out);
        Ok(out)
    }

    /// What the lint of drawings and effects has done so far.
    pub fn lint_work(&self) -> LintWork {
        self.fx_lint.work
    }

    /// The paint of a shown clip with its files loaded, the key of its pictures and the frames
    /// shown; `None` when there is nothing to judge or a file cannot be loaded.
    fn prepared(&mut self, p: &Project, s: &Shown) -> Option<Prepared> {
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

    /// The facts of the prepared clips that are not kept, read together on up to [`THREADS`]
    /// threads, by their key; each is kept too.
    fn read_all_facts(
        &mut self,
        p: &Project,
        clips: &[Shown],
        prepared: &[Option<Prepared>],
    ) -> HashMap<String, Arc<ClipFacts>> {
        let fps = p.settings.fps;
        let mut todo: Vec<(String, &Paint, &Arc<Library>, i64, bool)> = Vec::new();
        let mut keys = BTreeSet::new();
        for (s, prep) in clips.iter().zip(prepared) {
            let Some((paint, library, key, shown)) = prep else {
                continue;
            };
            let key = facts_key(key, paint, *shown);
            if self.fx_lint.facts.get(&key).is_none() && keys.insert(key.clone()) {
                todo.push((key, &**paint, library, *shown, s.overlay));
            }
        }
        let mut fresh = HashMap::new();
        if todo.is_empty() {
            return fresh;
        }
        // Facts are cheap and eval needs them: nothing cancels them.
        let never = CancelToken::new();
        let read = in_parallel(
            &todo,
            lint_threads(),
            &never,
            |&(_, paint, library, shown, overlay)| {
                let mut work = LintWork::default();
                let mut slot = None;
                let size = small_size(paint.frame);
                let facts = match build(paint, library, size, overlay, &mut work, &mut slot) {
                    Ok(c) => read_facts(c, shown, fps, &mut work),
                    Err(e) => ClipFacts {
                        failure: Some(Failure::Prepare(e.clone())),
                        ..ClipFacts::default()
                    },
                };
                (Arc::new(facts), work)
            },
        );
        for ((key, ..), (facts, work)) in todo.into_iter().zip(read.unwrap_or_default()) {
            self.fx_lint.work.composers += work.composers;
            self.fx_lint.work.facts += work.facts;
            self.fx_lint.facts.put(key.clone(), Arc::clone(&facts));
            fresh.insert(key, facts);
        }
        fresh
    }

    /// The findings of one clip's facts; its flashes to report when `flashes`.
    #[allow(
        clippy::too_many_arguments,
        reason = "the parts of one clip's lint, passed once"
    )]
    fn lint_clip(
        &mut self,
        p: &Project,
        s: &Shown,
        (paint, library, key, shown): Prepared,
        fresh: &HashMap<String, Arc<ClipFacts>>,
        flashes: bool,
        said: &[Diagnostic],
        out: &mut Findings,
    ) -> Option<Pending> {
        let c = p.clips.get(&s.clip)?;
        let fps = p.settings.fps;
        let frame = paint.frame;
        let mut composer: Option<Result<Composer, FxError>> = None;
        let facts_key = facts_key(&key, &paint, shown);
        let kept = (fresh.get(&facts_key).cloned()).or_else(|| self.fx_lint.facts.get(&facts_key));
        let facts = match kept {
            Some(f) => f,
            None => {
                let work = &mut self.fx_lint.work;
                let size = small_size(frame);
                let f = match build(&paint, &library, size, s.overlay, work, &mut composer) {
                    Ok(c) => read_facts(c, shown, fps, work),
                    Err(e) => ClipFacts {
                        failure: Some(Failure::Prepare(e.clone())),
                        ..ClipFacts::default()
                    },
                };
                let f = Arc::new(f);
                self.fx_lint.facts.put(facts_key, Arc::clone(&f));
                f
            }
        };
        let placings: HashMap<i64, Option<Placing>> = (facts.samples.iter())
            .chain(&facts.extra)
            .map(|(n, _)| (*n, placing(c, s.overlay, frame, fps, *n)))
            .collect();
        judge_failure(p, &paint, s, shown, &facts, said, out);
        judge_texts(p, &paint, s, &facts, &placings, out);
        judge_parts(p, &paint, s, shown, &facts, out);
        // A clip whose frames cannot be read is not drawn either: it has its error.
        if !flashes || facts.failure.is_some() {
            return None;
        }
        self.pending(p, s, paint, library, &key, shown)
    }

    /// The flashes of a clip to report before an export.
    fn flash_pending(&mut self, p: &Project, s: &Shown) -> Option<Pending> {
        let (paint, library, key, shown) = self.prepared(p, s)?;
        // Frames that cannot be read have their error from the lint before the render.
        let facts_key = facts_key(&key, &paint, shown);
        if (self.fx_lint.facts.get(&facts_key)).is_some_and(|f| f.failure.is_some()) {
            return None;
        }
        self.pending(p, s, paint, library, &key, shown)
    }

    /// The flashes of a clip: its kept answer, or what is needed to draw it; `None` for an
    /// overlay that never covers the area of a flash.
    fn pending(
        &self,
        p: &Project,
        s: &Shown,
        paint: Box<Paint>,
        library: Arc<Library>,
        key: &str,
        shown: i64,
    ) -> Option<Pending> {
        let c = p.clips.get(&s.clip)?;
        let fps = p.settings.fps;
        if s.overlay {
            let largest = sample_frames(shown, fps)
                .into_iter()
                .filter_map(|n| placing(c, true, paint.frame, fps, n))
                .map(|pl| pl.area)
                .fold(0.0, f64::max);
            if largest < FLASH_CELLS as f64 / 64.0 {
                return None;
            }
        }
        let key = format!("{key}/{shown}/{}", s.overlay);
        let answer = self.fx_lint.flashes.get(&key);
        Some(Pending {
            paint,
            library,
            key,
            shown,
            overlay: s.overlay,
            answer,
        })
    }

    /// Draws the clips of `pending` that have no answer yet, together, and keeps their answers;
    /// nothing is kept when `cancel` stops it.
    fn draw_flashes(
        &mut self,
        p: &Project,
        pending: &mut [Option<Pending>],
        cancel: &CancelToken,
    ) -> Result<(), Cancelled> {
        // Each answer once: clips with the same key share it.
        let mut todo: Vec<usize> = Vec::new();
        let mut keys: BTreeSet<&str> = BTreeSet::new();
        for (i, pend) in pending.iter().enumerate() {
            if let Some(pend) = pend
                && pend.answer.is_none()
                && keys.insert(&pend.key)
            {
                todo.push(i);
            }
        }
        if todo.is_empty() {
            return Ok(());
        }
        let answers = {
            let jobs: Vec<&Pending> = todo.iter().filter_map(|&i| pending[i].as_ref()).collect();
            draw_all(&jobs, p.settings.fps, cancel, &mut self.fx_lint.work)?
        };
        let mut found: HashMap<String, Arc<FlashAnswer>> = HashMap::new();
        for (&i, answer) in todo.iter().zip(answers) {
            // A composer that cannot be built has its error from the facts or from eval.
            if let (Some(pend), Some(answer)) = (&pending[i], answer) {
                let answer = Arc::new(answer);
                self.fx_lint
                    .flashes
                    .put(pend.key.clone(), Arc::clone(&answer));
                found.insert(pend.key.clone(), answer);
            }
        }
        for pend in pending.iter_mut().flatten() {
            if pend.answer.is_none() {
                pend.answer = found.get(&pend.key).cloned();
            }
        }
        Ok(())
    }
}

/// The findings of a clip's flashes: `FLASHING` for each run, or `BAD_EFFECT` for a frame that
/// cannot be drawn.
fn flash_findings(pend: &Pending, s: &Shown, fps: Rate, out: &mut Vec<Found>) {
    let paint = &*pend.paint;
    let runs = match pend.answer.as_deref() {
        None => return,
        Some(Ok(runs)) => runs,
        Some(Err(e)) => {
            out.push(cannot_draw(
                paint,
                s,
                fps,
                e,
                "found while drawing every frame for flashes".into(),
            ));
            return;
        }
    };
    let at = |n: usize| fps.frames_to_time(s.start + n as i64);
    let parts = definitions(paint);
    for r in runs {
        let group = (parts.as_ref()).map(|d| format!("FLASHING\n{d}\n{}", r.flashes));
        out.push(Found::new(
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
            group,
        ));
    }
}

/// The composer of `paint`, built once per call at the small size of flashes (facts do not
/// depend on the size), or why it cannot be built.
fn build<'c>(
    paint: &Paint,
    library: &Arc<Library>,
    size: (u32, u32),
    alpha: bool,
    work: &mut LintWork,
    slot: &'c mut Option<Result<Composer, FxError>>,
) -> Result<&'c Composer, &'c FxError> {
    let built = slot.get_or_insert_with(|| {
        work.composers += 1;
        Composer::new(paint, Arc::clone(library), size, alpha)
    });
    built.as_ref()
}

/// The frames that failed so far: the first by frame, and how many of how many checked.
#[derive(Default)]
struct Failed {
    first: Option<FrameError>,
    failed: usize,
    checked: usize,
}

impl Failed {
    fn add(&mut self, e: FrameError) {
        self.failed += 1;
        if self.first.as_ref().is_none_or(|f| e.frame < f.frame) {
            self.first = Some(e);
        }
    }

    fn failure(self) -> Option<Failure> {
        let (failed, checked) = (self.failed, self.checked);
        self.first.map(|first| Failure::Frames {
            first,
            failed,
            checked,
        })
    }
}

/// Facts at the samples of the `shown` frames, and at the frames where the layers change when
/// a part looks empty at every sample (and no frame failed); the frames that cannot be read.
fn read_facts(c: &Composer, shown: i64, fps: Rate, work: &mut LintWork) -> ClipFacts {
    let mut failed = Failed::default();
    let mut read = |frames: &[i64], failed: &mut Failed| -> Vec<(i64, Facts)> {
        work.facts += frames.len();
        failed.checked += frames.len();
        (frames.iter())
            .filter_map(|&n| match c.facts(n) {
                Ok(f) => Some((n, f)),
                Err(e) => {
                    failed.add(e);
                    None
                }
            })
            .collect()
    };
    let samples_at = sample_frames(shown, fps);
    let samples = read(&samples_at, &mut failed);
    let empty = |f: &Facts| {
        f.source.as_ref().is_some_and(|s| s.shows == Shows::Nothing)
            || f.effects.iter().any(|e| e.shows != Shows::Something)
    };
    let mut extra = Vec::new();
    if failed.first.is_none() && !samples.is_empty() && samples.iter().all(|(_, f)| empty(f)) {
        match c.changes(0..shown) {
            Ok(changes) => {
                let changes: Vec<i64> = (changes.into_iter())
                    .filter(|n| !samples_at.contains(n))
                    .collect();
                let step = changes.len().div_ceil(EXTRA_FRAMES).max(1);
                let picked: Vec<i64> = changes.into_iter().step_by(step).collect();
                extra = read(&picked, &mut failed);
            }
            Err(e) => {
                failed.checked += 1;
                failed.add(e);
            }
        }
    }
    ClipFacts {
        samples,
        extra,
        failure: failed.failure(),
    }
}

/// The answers of `jobs`, in their order: `None` where the composer cannot be built. The clips
/// are drawn in groups of twice as many as there are threads, so that memory stays bounded.
fn draw_all(
    jobs: &[&Pending],
    fps: Rate,
    cancel: &CancelToken,
    work: &mut LintWork,
) -> Result<Vec<Option<FlashAnswer>>, Cancelled> {
    let threads = lint_threads();
    let mut out = Vec::with_capacity(jobs.len());
    for group in jobs.chunks(2 * threads) {
        out.extend(draw_group(group, fps, threads, cancel, work)?);
    }
    Ok(out)
}

/// The answers of a group of clips: first where their layers change, block by block; then, for
/// the clips that may flash, the brightness of every frame, block by block.
fn draw_group(
    jobs: &[&Pending],
    fps: Rate,
    threads: usize,
    cancel: &CancelToken,
    work: &mut LintWork,
) -> Result<Vec<Option<FlashAnswer>>, Cancelled> {
    let built = AtomicUsize::new(0);
    let composers: Vec<OnceLock<Option<Composer>>> = jobs.iter().map(|_| OnceLock::new()).collect();
    // Built by the first thread that needs it, at the small size.
    let composer = |j: usize| -> Option<&Composer> {
        let job = jobs[j];
        let slot = composers[j].get_or_init(|| {
            built.fetch_add(1, Ordering::Relaxed);
            let size = small_size(job.paint.frame);
            Composer::new(&job.paint, Arc::clone(&job.library), size, job.overlay).ok()
        });
        slot.as_ref()
    };
    let blocks = |j: usize| {
        (0..jobs[j].shown)
            .step_by(BLOCK as usize)
            .map(move |from| (j, from, (from + BLOCK).min(jobs[j].shown)))
    };
    // The frames where the layers change; a block's first frame against the frame before it.
    let items: Vec<(usize, i64, i64)> = (0..jobs.len()).flat_map(blocks).collect();
    let changed = in_parallel(&items, threads, cancel, |&(j, from, to)| {
        let c = composer(j)?;
        Some(match from {
            0 => c.changes(0..to),
            _ => c.changes(from - 1..to).map(|mut v| {
                v.retain(|&n| n >= from);
                v
            }),
        })
    })?;
    let mut changes: Vec<Option<Result<Vec<i64>, FrameError>>> =
        jobs.iter().map(|_| Some(Ok(Vec::new()))).collect();
    for (&(j, ..), block) in items.iter().zip(changed) {
        joined(&mut changes[j], block);
    }
    let mut answers: Vec<Option<FlashAnswer>> = Vec::with_capacity(jobs.len());
    let mut draw = Vec::new();
    for (j, c) in changes.into_iter().enumerate() {
        answers.push(match c {
            None => None,
            Some(Err(e)) => Some(Err(e)),
            Some(Ok(c)) if !may_flash(&c, fps) => Some(Ok(Vec::new())),
            Some(Ok(_)) => {
                draw.push(j);
                None
            }
        });
    }
    // The brightness of every frame of the clips that may flash.
    let items: Vec<(usize, i64, i64)> = draw.iter().flat_map(|&j| blocks(j)).collect();
    let drawn = in_parallel(&items, threads, cancel, |&(j, from, to)| {
        Some(composer(j)?.luminance(from..to))
    })?;
    let mut grids: Vec<Option<Result<Vec<Grid>, FrameError>>> =
        jobs.iter().map(|_| Some(Ok(Vec::new()))).collect();
    for (&(j, ..), block) in items.iter().zip(drawn) {
        if let Some(Ok(g)) = &block {
            work.grids += g.len();
        }
        joined(&mut grids[j], block);
    }
    for &j in &draw {
        answers[j] = match grids[j].take() {
            None => None,
            Some(Err(e)) => Some(Err(e)),
            Some(Ok(g)) => Some(Ok(flashes(&g, fps))),
        };
    }
    work.composers += built.into_inner();
    Ok(answers)
}

/// Adds a block's answer to a clip's, in the order of the blocks: the first failure stays, and
/// a composer that cannot be built (`None`) is no answer.
fn joined<T>(
    all: &mut Option<Result<Vec<T>, FrameError>>,
    block: Option<Result<Vec<T>, FrameError>>,
) {
    match (all.as_mut(), block) {
        (Some(Ok(_)), None) => *all = None,
        (Some(Ok(v)), Some(Ok(more))) => v.extend(more),
        (Some(Ok(_)), Some(Err(e))) => *all = Some(Err(e)),
        _ => {}
    }
}

/// `f` of each item, on this thread and up to `threads - 1` more, which take the items in turn
/// and look at `cancel` before each; the answers in the order of the items.
fn in_parallel<T: Sync, R: Send>(
    items: &[T],
    threads: usize,
    cancel: &CancelToken,
    f: impl Fn(&T) -> R + Sync,
) -> Result<Vec<R>, Cancelled> {
    let next = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    let work = || {
        while !cancel.is_cancelled() {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(i) else {
                break;
            };
            let r = f(item);
            if let Ok(mut slot) = slots[i].lock() {
                *slot = Some(r);
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads.min(items.len()) {
            // The stack of the calling thread, for the evaluation of deep expressions; a thread
            // that cannot be started leaves its share to the others.
            let _ = std::thread::Builder::new()
                .name("cinecut-lint".into())
                .stack_size(8 << 20)
                .spawn_scoped(s, work);
        }
        work();
    });
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    slots
        .into_iter()
        .map(|s| s.into_inner().ok().flatten().ok_or(Cancelled))
        .collect()
}

/// `BAD_EFFECT` for frame `e.frame` of a clip, at that moment of the timeline.
fn cannot_draw(paint: &Paint, s: &Shown, fps: Rate, e: &FrameError, how: String) -> Found {
    let at = fps.frames_to_time(s.start + e.frame);
    let part = if e.error.place.span.line == 0 {
        part_name(paint, e.part)
    } else {
        whom(paint, e.part, &e.error.place)
    };
    let group = definition(paint, e.part)
        .map(|d| format!("BAD_EFFECT\n{d}\n{}\n{}", e.error.place, e.error.message));
    Found::new(
        Diagnostic::new(
            Severity::Error,
            "BAD_EFFECT",
            s.clip.clone(),
            format!(
                "frame {} of the clip cannot be drawn ({part}): {}; {how}; change the expression or the drawing so that every frame can be drawn",
                e.frame, e.error.message
            ),
        )
        .at(at, fps.frames_to_time(s.start + e.frame + 1)),
        group,
    )
}

/// `BAD_EFFECT` for frames that cannot be read, or a composer that cannot be built when no
/// error of validation is about the clip, its asset or its effects already.
fn judge_failure(
    p: &Project,
    paint: &Paint,
    s: &Shown,
    shown: i64,
    facts: &ClipFacts,
    said: &[Diagnostic],
    out: &mut Findings,
) {
    let fps = p.settings.fps;
    match &facts.failure {
        None => {}
        Some(Failure::Frames {
            first,
            failed,
            checked,
        }) => out.push(cannot_draw(
            paint,
            s,
            fps,
            first,
            format!("{failed} of the {checked} frames checked fail"),
        )),
        Some(Failure::Prepare(e)) => {
            let asset = p.clips.get(&s.clip).map(|c| c.asset.as_str());
            let said = said.iter().any(|d| {
                d.severity == Severity::Error
                    && (d.object == s.clip
                        || Some(d.object.as_str()) == asset
                        || paint.effects.contains_key(&d.object))
            });
            if !said {
                out.push(Found::new(
                    Diagnostic::new(
                        Severity::Error,
                        "BAD_EFFECT",
                        s.clip.clone(),
                        format!("its drawing and effects cannot be prepared: {e}"),
                    )
                    .at(
                        fps.frames_to_time(s.start),
                        fps.frames_to_time(s.start + shown),
                    ),
                    None,
                ));
            }
        }
    }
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
    out: &mut Findings,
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
    // Clips share a finding about a text of one definition when the problem is the same; an
    // overlay shown smaller has its own, since its fix differs.
    let def = |effect: Option<usize>| definition(paint, effect);
    let scale = |v: &Seen| {
        if s.overlay && v.user_scale < 1.0 {
            format!("{:.2}", v.user_scale)
        } else {
            "1".to_string()
        }
    };
    for ((effect, ..), (place, seen)) in texts {
        let whom = whom(paint, effect, &place);
        let outside: Vec<&Seen> = seen
            .iter()
            .filter(|v| {
                let [x, y, w, h] = v.rect;
                x < fw * 0.05 || y < fh * 0.05 || x + w > fw * 0.95 || y + h > fh * 0.95
            })
            .collect();
        // Counted in frames: an element may show several texts in one (in a loop). A frame is
        // outside when one of them leaves the area.
        let frames_out = outside.iter().map(|v| v.n).collect::<BTreeSet<_>>().len();
        let frames_seen = seen.iter().map(|v| v.n).collect::<BTreeSet<_>>().len();
        if let (true, Some(first), Some(last)) = (
            frames_out * 2 > frames_seen,
            outside.first(),
            outside.last(),
        ) {
            let [x, y, w, h] = last.rect;
            let group = def(effect)
                .map(|d| format!("TEXT_OUTSIDE_SAFE_AREA\n{d}\n{place}\n{}", scale(last)));
            out.push(Found::new(
                Diagnostic::new(
                    Severity::Warn,
                    "TEXT_OUTSIDE_SAFE_AREA",
                    s.clip.clone(),
                    format!(
                        "text \"{}\"{} ({whom}): box at ({x:.0}, {y:.0}) size {w:.0}x{h:.0} leaves the 90% title-safe area of {}x{} in {} of the {} sampled frames that show it; move it inward or shorten it",
                        last.text,
                        more_texts(&outside, last),
                        frame.0,
                        frame.1,
                        frames_out,
                        frames_seen
                    ),
                )
                .at(at(first.n), at(last.n + 1)),
                group,
            ));
        }
        // The size shown in the most samples (to half a pixel; a tie takes the larger).
        let mut sizes: BTreeMap<i64, Vec<&Seen>> = BTreeMap::new();
        for v in &seen {
            sizes
                .entry((v.font_px * 2.0).round() as i64)
                .or_default()
                .push(v);
        }
        let Some((bucket, most)) = sizes.iter().max_by_key(|(_, v)| v.len()) else {
            continue;
        };
        let (Some(first), Some(last)) = (most.first(), most.last()) else {
            continue;
        };
        let px = first.font_px;
        let size = px / f64::from(short);
        // Within a millionth of the limit passes: a font-size written from the advice below may
        // land a rounding error short of it.
        if size * (1.0 + 1e-6) >= crate::lint::TEXT_MIN_SIZE {
            continue;
        }
        // Rounded up to hundredths, so that a font-size made this much larger is large enough.
        let factor = ((crate::lint::TEXT_MIN_SIZE / size.max(1e-6) * 100.0) - 1e-6).ceil() / 100.0;
        let larger = if s.overlay && first.user_scale < 1.0 {
            format!(
                ", or show the overlay larger (scale {:.2})",
                first.user_scale
            )
        } else {
            String::new()
        };
        let group = def(effect)
            .map(|d| format!("TEXT_TOO_SMALL\n{d}\n{place}\n{}\n{bucket}", scale(first)));
        out.push(Found::new(
            Diagnostic::new(
                Severity::Warn,
                "TEXT_TOO_SMALL",
                s.clip.clone(),
                format!(
                    "text \"{}\"{} ({whom}): font height {:.1}% of the shorter side of the frame ({px:.0} px at {short}p) is below {:.1}%; hard to read on small screens — make its font-size {factor:.2}x larger{larger}",
                    first.text,
                    more_texts(most, first),
                    size * 100.0,
                    crate::lint::TEXT_MIN_SIZE * 100.0
                ),
            )
            .at(at(first.n), at(last.n + 1)),
            group,
        ));
    }
}

/// " and 2 more texts of this element" when `seen` shows texts other than the one named.
fn more_texts(seen: &[&Seen], named: &Seen) -> String {
    let others = (seen.iter().map(|v| v.text.as_str()))
        .filter(|t| *t != named.text)
        .collect::<BTreeSet<_>>()
        .len();
    match others {
        0 => String::new(),
        1 => " and 1 more text of this element".to_string(),
        n => format!(" and {n} more texts of this element"),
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
    out: &mut Findings,
) {
    let all: Vec<&Facts> = (facts.samples.iter())
        .chain(&facts.extra)
        .map(|(_, f)| f)
        .collect();
    // Frames that failed may show what the others do not.
    if all.is_empty() || facts.failure.is_some() {
        return;
    }
    let fps = p.settings.fps;
    let range = (
        fps.frames_to_time(s.start),
        fps.frames_to_time(s.start + shown),
    );
    let checked = all.len();
    let frame = format!("{}x{}", paint.frame.0, paint.frame.1);
    // A finding about a shared definition, grouped by its kind of emptiness.
    let mut empty = |part: Option<String>, kind: &str, msg: String| {
        let diag = Diagnostic::new(Severity::Warn, "EFFECT_EMPTY", s.clip.clone(), msg)
            .at(range.0, range.1);
        if let Some(d) = &part {
            (out.empty.entry(d.clone()).or_default()).insert(s.clip.clone());
        }
        out.push(Found {
            diag,
            group: (part.as_ref()).map(|d| format!("EFFECT_EMPTY\n{d}\n{kind}")),
            part,
        });
    };
    let mut judged: Vec<String> = Vec::new();
    // The drawn source.
    let sources: Vec<_> = all.iter().filter_map(|f| f.source.as_ref()).collect();
    let source_empty =
        sources.len() == checked && sources.iter().all(|p| p.shows == Shows::Nothing);
    if sources.len() == checked
        && let Some(d) = definition(paint, None)
    {
        judged.push(d);
    }
    if source_empty {
        let place = if paint.crop == [0.0; 4] || paint.fx.is_empty() {
            format!("outside the {frame} frame")
        } else {
            "outside its cropped picture".to_string()
        };
        let outside = union(sources.iter().filter_map(|p| p.outside));
        let kind = if outside.is_some() {
            "outside"
        } else {
            "hidden"
        };
        let msg = match outside {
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
        empty(definition(paint, None), kind, msg);
    }
    for (i, u) in paint.fx.iter().enumerate() {
        let parts: Vec<_> = all.iter().filter_map(|f| f.effects.get(i)).collect();
        if parts.len() != checked {
            continue;
        }
        let part = definition(paint, Some(i));
        judged.extend(part.clone());
        let definition = format!("inspect q=effects id={}", u.effect);
        if parts.iter().all(|e| e.shows == Shows::PictureOnly) {
            empty(
                part,
                "unchanged",
                format!(
                    "effect {} changes nothing: it shows the clip's picture as it is in all {checked} frames checked; remove it from the clip, or check what it draws (opacity, conditions; {definition})",
                    u.effect
                ),
            );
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
            empty(
                part,
                "nothing",
                format!(
                    "effect {} shows nothing in all {checked} frames checked: it hides the clip's picture and draws nothing visible{lies}; show `picture` in it or draw inside the frame ({definition})",
                    u.effect
                ),
            );
        }
    }
    for d in judged {
        out.judged.entry(d).or_default().insert(s.clip.clone());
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

    #[test]
    fn work_in_parallel_keeps_the_order_and_stops_when_cancelled() {
        let items: Vec<i64> = (0..200).collect();
        let squares: Vec<i64> = items.iter().map(|n| n * n).collect();
        let never = CancelToken::new();
        for threads in [1, 2, 3, 6] {
            assert_eq!(
                in_parallel(&items, threads, &never, |&n| n * n),
                Ok(squares.clone())
            );
        }
        assert_eq!(in_parallel(&[] as &[i64], 6, &never, |&n| n), Ok(vec![]));
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(in_parallel(&items, 3, &cancel, |&n| n), Err(Cancelled));
    }

    #[test]
    fn the_first_failing_block_of_a_clip_is_its_answer() {
        let bad = |frame| FrameError {
            frame,
            part: None,
            error: FxError::new(Place::default(), "no"),
        };
        let mut all = Some(Ok(Vec::new()));
        joined(&mut all, Some(Ok(vec![1, 2])));
        joined(&mut all, Some(Err(bad(70))));
        joined(&mut all, Some(Ok(vec![3])));
        joined(&mut all, Some(Err(bad(140))));
        assert_eq!(all, Some(Err(bad(70))));
        let mut all = Some(Ok(Vec::new()));
        joined(&mut all, Some(Ok(vec![1])));
        joined(&mut all, None);
        joined(&mut all, Some(Ok(vec![2])));
        assert_eq!(all, None::<Result<Vec<i32>, FrameError>>);
    }
}
