//! Evaluation of a parsed `Program` against a working copy of a `Project`.
//!
//! Evaluation never touches media directly: importing a file and looking up indexed analysis
//! go through the `Host` trait, implemented by the engine. Evaluation is all-or-nothing: the
//! caller commits the returned project only when evaluation (and validation) succeed.

use crate::ast::{Arg, BinOp, Call, Expr, ExprKind, Program, Span, StmtKind};
use crate::error::{LangError, suggest};
use crate::fx::{Bound, FxError, Place};
use cinecut_model::duck::{DUCK_FADE, Duck};
use cinecut_model::fx::ImageFile;
use cinecut_model::look::{Grade, Look, Lut};
use cinecut_model::project::{
    AUDIO_TRACK, Anchor, Annotation, Asset, Clip, Curve, Ease, Item, Key, MAX_AUDIO_TRACK,
    MAX_VIDEO_TRACK, PosKey, Project, Scalar, TEXT_TRACK, Title, TitlePos, TrackKind,
    TransitionKind, audio_track_number, overlay_track_number,
};
use cinecut_model::subtitle::{self, SubtitleSource, Subtitles};
use cinecut_model::text::{FaceChoice, FontFile, Preset, Shadow, TextLook, TextStyle, Weight};
use cinecut_model::time::{Rate, Speed, Time, div_round};
use cinecut_model::transcript::{Transcript, find_phrase};

mod effects;

/// The item lists of every audio track.
fn audio_items(p: &mut Project) -> Vec<&mut Vec<Item>> {
    p.timeline
        .tracks
        .iter_mut()
        .filter(|t| t.kind == TrackKind::Audio)
        .map(|t| &mut t.items)
        .collect()
}

/// Services the evaluator needs from the engine.
pub trait Host {
    /// Probe and fingerprint a media file. Returns an `Asset` whose `id` is ignored.
    fn import(&mut self, path: &str) -> Result<Asset, String>;
    /// Indexed shot ranges for an asset, or `None` when it has not been analyzed yet.
    fn shots(&mut self, asset: &Asset) -> Option<Vec<(Time, Time)>>;
    /// The asset's speech transcript, or `None` when it has not been transcribed (never
    /// transcribes during evaluation).
    fn transcript(&mut self, asset: &Asset) -> Option<Transcript>;
    /// Read a subtitle file (`.srt`/`.vtt`) allowed by the filesystem policy: its canonical
    /// path and its text.
    fn read_subtitles(&mut self, path: &str) -> Result<(String, String), String>;
    /// Check a `.cube` LUT allowed by the filesystem policy: its canonical path and content
    /// fingerprint (an error when it is not a readable LUT).
    fn read_lut(&mut self, path: &str) -> Result<(String, String), String>;
    /// Check a face of a font file allowed by the filesystem policy (an error when the file is
    /// not a readable font, or `face` does not name exactly one of its faces).
    fn read_font(&mut self, path: &str, face: Option<&FaceChoice>) -> Result<FontFile, String>;
    /// Beat times (source time) of an asset's audio, or `None` when its audio has not been
    /// analyzed (empty: analyzed, no clear pulse).
    fn beats(&mut self, asset: &Asset) -> Option<Vec<Time>>;
    /// The text of a drawing template or a pack allowed by the filesystem policy: UTF-8, at most
    /// `kind.max_bytes()`, with one of `kind.extensions()`. `path` is relative to the project
    /// folder (paths relative to a pack are already joined) or absolute.
    fn read_text(&mut self, path: &str, kind: TextFile) -> Result<String, String> {
        let _ = kind;
        Err(format!(
            "cannot read '{path}': drawings and packs are not available here"
        ))
    }
    /// A PNG or JPEG picture allowed by the filesystem policy: canonical path, content
    /// fingerprint and size.
    fn read_image(&mut self, path: &str) -> Result<ImageFile, String> {
        Err(format!(
            "cannot read the image '{path}': images are not available here"
        ))
    }
    /// Everything that would fail when drawing frame `at` of `fx`, without drawing it.
    fn check_frame(&mut self, fx: &Bound, at: Time) -> Result<(), FxError> {
        let _ = (fx, at);
        Err(FxError::new(
            Place::default(),
            "drawings cannot be checked here",
        ))
    }
}

/// Which text file [`Host::read_text`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFile {
    /// The SVG template of a drawing, or of `draw("file.svg")` inside an effect.
    Drawing,
    /// A file of effect definitions, read by `import()`.
    Pack,
}

impl TextFile {
    /// The largest file, in bytes.
    pub fn max_bytes(self) -> usize {
        cinecut_model::effect::MAX_SOURCE_BYTES
    }

    /// The extensions it may have, lower case.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            TextFile::Drawing => &["svg"],
            TextFile::Pack => &["cine"],
        }
    }
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub project: Project,
    /// Query results and informational messages produced by the script.
    pub notes: Vec<String>,
}

/// Parameters of `title()` and `subtitles()` that set how the text looks.
const TEXT_PARAMS: &[&str] = &[
    "style",
    "size",
    "color",
    "bg",
    "weight",
    "font",
    "face",
    "outline",
    "outline_color",
    "shadow",
    "radius",
    "padding",
    "line_height",
    "margin",
];

pub const FUNCTIONS: &[&str] = &[
    "project",
    "load",
    "gap",
    "timeline",
    "append",
    "insert",
    "remove",
    "del",
    "annotate",
    "lint_policy",
    "dur",
    "shot",
    "shots",
    "music",
    "remove_music",
    "place",
    "split",
    "roll",
    "slip",
    "marker",
    "remove_markers",
    "sequence",
    "dissolve",
    "dip",
    "wipe",
    "slide",
    "title",
    "remove_title",
    "subtitles",
    "remove_subtitles",
    "grade",
    "lut",
    "beat",
    "start",
    "end",
    "draw",
    "image",
    "font",
    "import",
];
/// Functions and operations added with drawings and effects: old scripts may use these words as
/// names of their own values, so they stay allowed as names.
const NEW_NAMES: &[&str] = &["draw", "image", "font", "import", "remove_effects"];

/// Whether a script may give `name` to a value (`name = …`): letters, digits and `_`, not
/// starting with a digit, at most 64 bytes, and neither `true`, `false` nor a function or an
/// operation of Cine-Pipe. The functions that came with drawings and effects (`draw`, `image`,
/// `font`, `import`, `remove_effects`) may still be names, so scripts written before them keep
/// working.
pub fn is_assignable(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
        && name.len() <= 64
        && !built_in(name)
}

/// A word a script cannot assign to.
fn built_in(name: &str) -> bool {
    (FUNCTIONS.contains(&name) || PIPE_OPS.contains(&name)) && !NEW_NAMES.contains(&name)
        || matches!(name, "true" | "false")
}
pub const PIPE_OPS: &[&str] = &[
    "loudness",
    "trim",
    "shot",
    "phrase",
    "mute",
    "volume",
    "fade_in",
    "fade_out",
    "fade",
    "transform",
    "speed",
    "trim_in",
    "trim_out",
    "grade",
    "lut",
    "remove_effects",
];
const UNITS: &str = "s, ms, f (timeline frames), min, db, %";
const MAX_STEPS: usize = 200_000;
const MAX_LIST: usize = 2_000;
/// Default gain of a music bed, so it sits under dialogue and source sound.
pub const DEFAULT_MUSIC_DB: f64 = -18.0;

#[derive(Debug, Clone)]
struct ClipVal {
    /// The stored clip this value came from, if any.
    id: Option<String>,
    clip: Clip,
}

// A clip is large (about 260 bytes since it holds its effects); values are short-lived, and
// boxing it would change every pattern of the evaluator.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
enum Val {
    Time(Time),
    /// A plain number; `exact` keeps the exact time when it came from a unitless literal.
    Num(f64, Option<Time>),
    Str(String),
    Bool(bool),
    List(Vec<Val>),
    Asset(String),
    Clip(ClipVal),
    Gap(Time),
    /// A dissolve of the given length, placed between two clips by timeline()/append()/insert().
    Transition(TransitionKind, Time),
    Ann(String),
    /// A title (by id) on the T1 track.
    Title(String),
    /// A nested sequence (by id).
    Seq(String),
    /// A time that follows a V1 clip (`start(c) + 1s`).
    At(Anchor),
    /// A picture file for a drawing or an effect (`image("logo.png")`).
    Image(Box<ImageFile>),
    /// A face of a font file for a drawing or an effect (`font("My.ttf")`).
    Font(Box<FontFile>),
    Unit,
}

impl Val {
    fn kind(&self) -> &'static str {
        match self {
            Val::Time(_) => "time",
            Val::Num(..) => "number",
            Val::Str(_) => "string",
            Val::Bool(_) => "boolean",
            Val::List(_) => "list",
            Val::Asset(_) => "asset",
            Val::Clip(_) => "clip",
            Val::Gap(_) => "gap",
            Val::Transition(..) => "transition",
            Val::Ann(_) => "annotation",
            Val::Title(_) => "title",
            Val::Seq(_) => "sequence",
            Val::At(_) => "anchor",
            Val::Image(_) => "image",
            Val::Font(_) => "font",
            Val::Unit => "nothing",
        }
    }
}

pub fn eval_program(
    base: &Project,
    program: &Program,
    host: &mut dyn Host,
) -> Result<Outcome, LangError> {
    eval_program_in(base, program, "", host)
}

/// [`eval_program`] with the text of the script, so that errors inside drawings written in it
/// point at their places in the script.
pub(crate) fn eval_program_in(
    base: &Project,
    program: &Program,
    src: &str,
    host: &mut dyn Host,
) -> Result<Outcome, LangError> {
    let mut ev = Ev {
        p: base.clone(),
        host,
        notes: Vec::new(),
        steps: 0,
        src,
        fx: effects::State::default(),
    };
    for stmt in &program.stmts {
        match &stmt.kind {
            StmtKind::Assign { name, expr } => {
                ev.check_bindable(name, stmt.span)?;
                let v = ev.expr(expr, Some(name))?;
                ev.bind(name, v, expr.span)?;
            }
            StmtKind::Expr(expr) => {
                let v = ev.expr(expr, None)?;
                if let Some(note) = ev.describe_result(&v, expr) {
                    ev.notes.push(note);
                }
            }
            StmtKind::Effect(decl) => ev.define(decl, stmt.span)?,
        }
    }
    // Items anchored to V1 clips follow them; drawings no clip uses go, the others follow the
    // settings.
    ev.p.follow_anchors();
    ev.p.settle_drawings();
    ev.check_effects(base)?;
    // Subtitles built from transcripts follow the edit: rebuild them from the final V1.
    if let Some(SubtitleSource::Transcripts { assets }) =
        ev.p.subtitles.as_ref().map(|s| s.source.clone())
    {
        let cues = ev.transcript_cues(&assets);
        if let Some(st) = ev.p.subtitles.as_mut() {
            st.cues = cues;
        }
    }
    Ok(Outcome {
        project: ev.p,
        notes: ev.notes,
    })
}

struct Ev<'h> {
    p: Project,
    host: &'h mut dyn Host,
    notes: Vec<String>,
    steps: usize,
    /// The text of the script, when known.
    src: &'h str,
    fx: effects::State,
}

struct Args {
    fname: String,
    span: Span,
    pos: Vec<(Val, Span)>,
    kw: Vec<(String, Val, Span)>,
}

impl Args {
    fn check(&self, max_pos: usize, allowed: &[&str]) -> Result<(), LangError> {
        if self.pos.len() > max_pos {
            let (_, sp) = &self.pos[max_pos];
            return Err(LangError::new(
                *sp,
                format!(
                    "{}() takes at most {max_pos} positional argument(s), got {}",
                    self.fname,
                    self.pos.len()
                ),
            ));
        }
        for (k, _, sp) in &self.kw {
            if !allowed.contains(&k.as_str()) {
                let hint = suggest(k, allowed.iter().copied());
                let list = if allowed.is_empty() {
                    "none".to_string()
                } else {
                    allowed.join(", ")
                };
                return Err(LangError::new(
                    *sp,
                    format!(
                        "{}() has no argument '{k}'{hint}; accepted: {list}",
                        self.fname
                    ),
                ));
            }
        }
        for (i, name) in allowed.iter().enumerate() {
            if i < self.pos.len()
                && let Some((_, _, sp)) = self.kw.iter().find(|(k, _, _)| k == name)
            {
                return Err(LangError::new(
                    *sp,
                    format!(
                        "{}(): '{name}' given both by position and by name",
                        self.fname
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Positional `idx` or keyword `name` (positional order follows `allowed`).
    fn get(&self, idx: usize, name: &str) -> Option<(Val, Span)> {
        if let Some((v, s)) = self.pos.get(idx) {
            return Some((v.clone(), *s));
        }
        self.kw
            .iter()
            .find(|(k, _, _)| k == name)
            .map(|(_, v, s)| (v.clone(), *s))
    }

    fn req(&self, idx: usize, name: &str) -> Result<(Val, Span), LangError> {
        self.get(idx, name).ok_or_else(|| {
            LangError::new(
                self.span,
                format!("{}() is missing argument '{name}'", self.fname),
            )
        })
    }

    fn kw(&self, name: &str) -> Option<(Val, Span)> {
        self.kw
            .iter()
            .find(|(k, _, _)| k == name)
            .map(|(_, v, s)| (v.clone(), *s))
    }
}

impl Ev<'_> {
    fn step(&mut self, span: Span) -> Result<(), LangError> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return Err(LangError::new(
                span,
                format!("evaluation exceeded {MAX_STEPS} steps"),
            ));
        }
        Ok(())
    }

    fn fps(&self) -> Rate {
        self.p.settings.fps
    }

    fn taken(&self, name: &str) -> bool {
        self.p.clips.contains_key(name)
            || self.p.assets.contains_key(name)
            || self.p.annotations.contains_key(name)
            || self.p.titles.contains_key(name)
            || self.p.sequences.contains_key(name)
            || self.p.values.contains_key(name)
    }

    fn fresh(&mut self, kind: &str) -> String {
        loop {
            let id = match kind {
                "clip" => self.p.next_clip_id(),
                "asset" => self.p.next_asset_id(),
                _ => self.p.next_annotation_id(),
            };
            if !self.taken(&id) {
                return id;
            }
        }
    }

    fn check_bindable(&self, name: &str, span: Span) -> Result<(), LangError> {
        if is_assignable(name) {
            return Ok(());
        }
        let msg = if built_in(name) {
            format!("'{name}' is a built-in name and cannot be assigned")
        } else if name.len() > 64 {
            "names are limited to 64 characters".to_string()
        } else {
            format!(
                "'{name}' is not a name: use letters, digits and '_', not starting with a digit"
            )
        };
        Err(LangError::new(span, msg))
    }

    fn bind(&mut self, name: &str, v: Val, span: Span) -> Result<(), LangError> {
        let conflict = |what: &str| {
            LangError::new(
                span,
                format!("'{name}' is already {what}; choose another name or del(\"{name}\") first"),
            )
        };
        match v {
            Val::Clip(cv) => {
                if self.p.assets.contains_key(name) {
                    return Err(conflict("an asset"));
                }
                if self.p.sequences.contains_key(name) {
                    return Err(conflict("a sequence"));
                }
                if self.p.annotations.contains_key(name) {
                    return Err(conflict("an annotation"));
                }
                self.p.values.remove(name);
                let mut clip = cv.clip;
                clip.id = name.to_string();
                self.p.clips.insert(name.to_string(), clip);
            }
            Val::Asset(id) => {
                if id != name {
                    return Err(LangError::new(
                        span,
                        format!("asset '{id}' already has a name; refer to it as '{id}'"),
                    ));
                }
            }
            Val::Ann(id) => {
                if id != name {
                    return Err(LangError::new(
                        span,
                        format!("annotation '{id}' already has a name; refer to it as '{id}'"),
                    ));
                }
            }
            Val::Title(id) | Val::Seq(id) => {
                if id != name {
                    return Err(LangError::new(
                        span,
                        format!("'{id}' already has a name; refer to it as '{id}'"),
                    ));
                }
            }
            Val::Time(t) => self.bind_scalar(name, Scalar::Time(t), span)?,
            Val::Num(n, _) => self.bind_scalar(name, Scalar::Number(n), span)?,
            Val::Str(s) => self.bind_scalar(name, Scalar::Text(s), span)?,
            Val::Bool(_) => {
                return Err(LangError::new(span, "booleans cannot be stored in a name"));
            }
            Val::At(_) => {
                return Err(LangError::new(
                    span,
                    "start()/end() follow a clip only inside at= (place, music, title); for a fixed time use dur() or a marker",
                ));
            }
            Val::Gap(_) | Val::Transition(..) => {
                return Err(LangError::new(
                    span,
                    "gap() and dissolve() can only be used inside timeline()/append()/insert()",
                ));
            }
            Val::List(_) => {
                return Err(LangError::new(
                    span,
                    "lists cannot be stored in a name; pass the items to timeline() directly",
                ));
            }
            Val::Image(_) | Val::Font(_) => {
                return Err(LangError::new(
                    span,
                    "images and fonts cannot be stored in a name; give image(\"…\") or font(\"…\") to draw() or the effect directly",
                ));
            }
            Val::Unit => {
                return Err(LangError::new(
                    span,
                    "this statement returns nothing to assign",
                ));
            }
        }
        Ok(())
    }

    fn bind_scalar(&mut self, name: &str, s: Scalar, span: Span) -> Result<(), LangError> {
        if self.p.clips.contains_key(name)
            || self.p.assets.contains_key(name)
            || self.p.annotations.contains_key(name)
        {
            return Err(LangError::new(
                span,
                format!("'{name}' already names a clip, asset or annotation"),
            ));
        }
        self.p.values.insert(name.to_string(), s);
        Ok(())
    }

    fn describe_result(&self, v: &Val, expr: &Expr) -> Option<String> {
        let label = match &expr.kind {
            // The observation already shows the A2 line.
            ExprKind::Call(c)
                if matches!(c.name.as_str(), "music" | "title" | "place" | "marker") =>
            {
                return None;
            }
            ExprKind::Call(c) => c.name.clone(),
            ExprKind::Ident(n) => n.clone(),
            _ => "value".into(),
        };
        match v {
            Val::Unit
            | Val::Asset(_)
            | Val::Ann(_)
            | Val::Title(_)
            | Val::Seq(_)
            | Val::Image(_)
            | Val::Font(_) => None,
            Val::Time(t) => Some(format!("{label} = {t}")),
            Val::Num(n, _) => Some(format!("{label} = {n}")),
            Val::Str(s) => Some(format!("{label} = \"{s}\"")),
            Val::Bool(b) => Some(format!("{label} = {b}")),
            Val::Clip(c) => Some(format!("{label} = {}", self.clip_summary(&c.clip))),
            Val::Gap(t) => Some(format!("{label} = gap({t})")),
            Val::Transition(k, t) => Some(format!("{label} = {}", transition_call(*k, *t))),
            Val::List(l) => Some(format!("{label} = list of {}", l.len())),
            Val::At(a) => Some(format!(
                "{label} = {}({}){}",
                if a.end { "end" } else { "start" },
                a.clip,
                if a.offset.0 == 0 {
                    String::new()
                } else if a.offset.is_negative() {
                    format!(" - {}", Time(-a.offset.0))
                } else {
                    format!(" + {}", a.offset)
                }
            )),
        }
    }

    fn clip_summary(&self, c: &Clip) -> String {
        let frames = c.frames(self.fps());
        let speed = if c.speed.is_one() {
            String::new()
        } else {
            format!(" at {}", c.speed)
        };
        format!("{} {}..{} ({frames}f{speed})", c.asset, c.src_in, c.src_out)
    }

    // ---- expressions ----

    fn expr(&mut self, e: &Expr, bind: Option<&str>) -> Result<Val, LangError> {
        self.step(e.span)?;
        match &e.kind {
            ExprKind::Num { text, unit } => self.literal(text, unit.as_deref(), e.span),
            ExprKind::Clock(c) => parse_clock(c)
                .map(Val::Time)
                .map_err(|m| LangError::new(e.span, m)),
            ExprKind::Str(s) => Ok(Val::Str(s.clone())),
            ExprKind::Bool(b) => Ok(Val::Bool(*b)),
            ExprKind::Ident(name) => self.resolve(name, e.span),
            ExprKind::List(items) => {
                if items.len() > MAX_LIST {
                    return Err(LangError::new(
                        e.span,
                        format!("list longer than {MAX_LIST} items"),
                    ));
                }
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(self.expr(it, None)?);
                }
                Ok(Val::List(out))
            }
            ExprKind::Neg(inner) => match self.expr(inner, None)? {
                Val::Time(t) => Ok(Val::Time(Time(-t.0))),
                Val::Num(n, exact) => Ok(Val::Num(-n, exact.map(|t| Time(-t.0)))),
                other => Err(LangError::new(
                    e.span,
                    format!("cannot negate a {}", other.kind()),
                )),
            },
            ExprKind::Binary { op, .. } if !op.is_arith() => Err(only_in_effects(e.span)),
            ExprKind::Not(_) => Err(only_in_effects(e.span)),
            ExprKind::Binary { op, lhs, rhs } => {
                // A left chain (`a + b - c …`) is walked in a loop, not by recursion, so that
                // its length cannot exhaust the stack; order of steps and values is unchanged.
                let mut chain = vec![(e.span, *op, &**rhs)];
                let mut first = &**lhs;
                while let ExprKind::Binary { op, lhs, rhs } = &first.kind {
                    self.step(first.span)?;
                    if !op.is_arith() {
                        return Err(only_in_effects(first.span));
                    }
                    chain.push((first.span, *op, &**rhs));
                    first = lhs;
                }
                let mut acc = self.expr(first, None)?;
                for (span, op, rhs) in chain.into_iter().rev() {
                    let b = self.expr(rhs, None)?;
                    acc = arith(op, acc, b).map_err(|m| LangError::new(span, m))?;
                }
                Ok(acc)
            }
            ExprKind::Call(call) => {
                let args = self.args(call, None)?;
                self.call(call, args, bind)
            }
            ExprKind::Pipe { base, op } => {
                // A chain of operations is walked in a loop too (see Binary).
                let mut chain = vec![(&**base, op)];
                let mut first = &**base;
                while let ExprKind::Pipe { base, op } = &first.kind {
                    self.step(first.span)?;
                    chain.push((&**base, op));
                    first = base;
                }
                if let ExprKind::Call(c) = &first.kind {
                    let op = chain.last().map_or(op, |(_, op)| *op);
                    if c.name == "music" {
                        return Err(LangError::new(
                            op.span,
                            "music() places its clip on A2 directly; pipe the source instead: music(song | trim(...)), with volume=/fade_in=/fade_out= inside music()",
                        ));
                    }
                    if c.name == "place" {
                        return Err(LangError::new(
                            op.span,
                            "place() puts its clip on a track directly; pipe the source instead: place(c | transform(...), at=...)",
                        ));
                    }
                }
                let mut v = self.expr(first, None)?;
                for (base, op) in chain.into_iter().rev() {
                    let args = self.args(op, Some((v, base.span)))?;
                    v = self.pipe(op, args)?;
                }
                Ok(v)
            }
        }
    }

    fn args(&mut self, call: &Call, first: Option<(Val, Span)>) -> Result<Args, LangError> {
        let mut pos = Vec::new();
        let mut kw: Vec<(String, Val, Span)> = Vec::new();
        if let Some(f) = first {
            pos.push(f);
        }
        for Arg { name, value, span } in &call.args {
            let v = self.expr(value, None)?;
            match name {
                Some(n) => {
                    if kw.iter().any(|(k, _, _)| k == n) {
                        return Err(LangError::new(
                            *span,
                            format!("{}(): argument '{n}' given twice", call.name),
                        ));
                    }
                    kw.push((n.clone(), v, *span));
                }
                None => pos.push((v, *span)),
            }
        }
        Ok(Args {
            fname: call.name.clone(),
            span: call.span,
            pos,
            kw,
        })
    }

    fn literal(&self, text: &str, unit: Option<&str>, span: Span) -> Result<Val, LangError> {
        let err = |m: String| LangError::new(span, m);
        let secs = |t: &str| Time::parse_secs(t).map_err(|e| err(e.0));
        let num: f64 = text
            .parse()
            .map_err(|_| err(format!("invalid number '{text}'")))?;
        match unit {
            None => Ok(Val::Num(num, Time::parse_secs(text).ok())),
            Some("s") => Ok(Val::Time(secs(text)?)),
            Some("ms") => Ok(Val::Time(Time(
                div_round(secs(text)?.0 as i128, 1000) as i64
            ))),
            Some("min" | "m") => {
                let t = secs(text)?;
                t.0.checked_mul(60)
                    .map(|v| Val::Time(Time(v)))
                    .ok_or_else(|| err("time out of range".into()))
            }
            Some("f") => {
                if text.contains('.') {
                    return Err(err(format!(
                        "frame counts must be whole numbers, got '{text}f'"
                    )));
                }
                let n: i64 = text
                    .parse()
                    .map_err(|_| err(format!("invalid frame count '{text}'")))?;
                Ok(Val::Time(self.fps().frames_to_time(n)))
            }
            Some("db") => Ok(Val::Num(num, None)),
            Some("%") => Ok(Val::Num(num / 100.0, None)),
            Some(other) => Err(err(format!("unknown unit '{other}' (use {UNITS})"))),
        }
    }

    fn resolve(&self, name: &str, span: Span) -> Result<Val, LangError> {
        if let Some(c) = self.p.clips.get(name) {
            return Ok(Val::Clip(ClipVal {
                id: Some(name.to_string()),
                clip: c.clone(),
            }));
        }
        if self.p.assets.contains_key(name) {
            return Ok(Val::Asset(name.to_string()));
        }
        if self.p.annotations.contains_key(name) {
            return Ok(Val::Ann(name.to_string()));
        }
        if self.p.titles.contains_key(name) {
            return Ok(Val::Title(name.to_string()));
        }
        if self.p.sequences.contains_key(name) {
            return Ok(Val::Seq(name.to_string()));
        }
        if let Some(v) = self.p.values.get(name) {
            return Ok(match v {
                Scalar::Time(t) => Val::Time(*t),
                Scalar::Number(n) => Val::Num(*n, None),
                Scalar::Text(s) => Val::Str(s.clone()),
            });
        }
        let names = self
            .p
            .clips
            .keys()
            .chain(self.p.assets.keys())
            .chain(self.p.annotations.keys())
            .chain(self.p.titles.keys())
            .chain(self.p.values.keys())
            .map(|s| s.as_str());
        let hint = suggest(name, names.chain(FUNCTIONS.iter().copied()));
        let call_hint = if FUNCTIONS.contains(&name) || PIPE_OPS.contains(&name) {
            format!(" ('{name}' is a function: call it as {name}(...))")
        } else {
            String::new()
        };
        Err(LangError::new(
            span,
            format!("unknown name '{name}'{hint}{call_hint}"),
        ))
    }

    // ---- conversions ----

    fn to_time(&self, v: &Val, span: Span, what: &str) -> Result<Time, LangError> {
        match v {
            Val::Time(t) => Ok(*t),
            Val::At(a) => self
                .p
                .clip_edge(&a.clip, a.end)
                .map(|t| t.saturating_add(a.offset))
                .ok_or_else(|| LangError::new(span, format!("'{}' is not on V1", a.clip))),
            Val::Num(_, Some(t)) => Ok(*t),
            Val::Num(n, None) => Time::from_secs_f64(*n)
                .ok_or_else(|| LangError::new(span, format!("{what}: invalid time {n}"))),
            other => Err(LangError::new(
                span,
                format!(
                    "{what} must be a time (e.g. 2.5s, 500ms, 48f, 01:15.5), got a {}",
                    other.kind()
                ),
            )),
        }
    }

    /// An `at=` argument: a time from 0, or an anchor (`start(c) + 1s`), which is kept so the
    /// item follows the clip.
    fn at_arg(&self, v: &Val, span: Span) -> Result<(Time, Option<Anchor>), LangError> {
        let t = self.to_time(v, span, "at")?;
        if t.is_negative() {
            return Err(LangError::new(span, "at must not be negative"));
        }
        Ok((
            t,
            match v {
                Val::At(a) => Some(a.clone()),
                _ => None,
            },
        ))
    }

    /// Remember (or forget) that item `id` follows a V1 clip.
    fn anchor(&mut self, id: &str, a: Option<Anchor>) {
        match a {
            Some(a) => {
                self.p.anchors.insert(id.to_string(), a);
            }
            None => {
                self.p.anchors.remove(id);
            }
        }
    }

    fn to_num(&self, v: &Val, span: Span, what: &str) -> Result<f64, LangError> {
        match v {
            Val::Num(n, _) if n.is_finite() => Ok(*n),
            other => Err(LangError::new(
                span,
                format!("{what} must be a number, got a {}", other.kind()),
            )),
        }
    }

    /// The time of beat `n` (from 1): of an asset in source time, of a placed clip (on an
    /// audio track or V1) in timeline time, counting the beats inside the clip.
    fn beat(&mut self, v: Val, sp: Span, n: usize) -> Result<Val, LangError> {
        let (asset_id, clip) = match &v {
            Val::Asset(id) => (id.clone(), None),
            Val::Clip(ClipVal { id: Some(id), clip }) => {
                (clip.asset.clone(), Some((id.clone(), clip.clone())))
            }
            other => {
                return Err(LangError::new(
                    sp,
                    format!(
                        "beat() takes an asset or a named, placed clip, got a {}",
                        other.kind()
                    ),
                ));
            }
        };
        let asset = self.asset(&asset_id).clone();
        let beats = self.host.beats(&asset).ok_or_else(|| {
            LangError::new(
                sp,
                format!("beat() needs the audio analysis of '{asset_id}': inspect q=asset id={asset_id} analyze=true"),
            )
        })?;
        if beats.is_empty() {
            return Err(LangError::new(
                sp,
                format!("'{asset_id}' has no clear beat"),
            ));
        }
        let Some((id, c)) = clip else {
            return beats.get(n - 1).copied().map(Val::Time).ok_or_else(|| {
                LangError::new(sp, format!("'{asset_id}' has {} beats", beats.len()))
            });
        };
        // Where the clip plays on the timeline.
        let start = if let Some(x) = self.p.audio_layout().into_iter().find(|x| x.clip == id) {
            x.start
        } else if let Some(x) = self
            .p
            .layout()
            .into_iter()
            .find(|x| matches!(&x.kind, cinecut_model::project::PlacedKind::Clip { clip, .. } if *clip == id))
        {
            self.p.settings.fps.frames_to_time(x.start)
        } else {
            return Err(LangError::new(
                sp,
                format!("'{id}' is not on the timeline: place it first (music(), timeline())"),
            ));
        };
        let inside: Vec<Time> = beats
            .into_iter()
            .filter(|b| *b >= c.src_in && *b < c.src_out)
            .collect();
        let b = inside
            .get(n - 1)
            .copied()
            .ok_or_else(|| LangError::new(sp, format!("'{id}' has {} beats", inside.len())))?;
        Ok(Val::Time(start.saturating_add(
            c.speed.timeline(b.saturating_sub(c.src_in)),
        )))
    }

    /// `grade(...)` / `lut(...)` applied to a look. `grade()` resets the grade, `grade(k=v)`
    /// changes only the values given; `lut("f.cube", mix=)` sets the LUT, `lut(mix=)` changes
    /// the mix, `lut()` removes it. A neutral result is `None`.
    fn look(
        &mut self,
        current: Option<Look>,
        op: &str,
        a: &Args,
        span: Span,
    ) -> Result<Option<Look>, LangError> {
        let mut look = current.unwrap_or_default();
        if op == "grade" {
            a.check(0, &["exposure", "contrast", "saturation", "temp", "tint"])?;
            if a.kw.is_empty() {
                look.grade = Grade::default();
            }
            let g = &mut look.grade;
            for (name, slot) in [
                ("exposure", &mut g.exposure),
                ("contrast", &mut g.contrast),
                ("saturation", &mut g.saturation),
                ("temp", &mut g.temp),
                ("tint", &mut g.tint),
            ] {
                if let Some((v, sp)) = a.kw(name) {
                    *slot = self.to_num(&v, sp, name)?;
                }
            }
            return Ok(look.non_neutral());
        }
        a.check(1, &["file", "mix"])?;
        let mix = match a.kw("mix") {
            Some((v, sp)) => Some(self.to_num(&v, sp, "mix (0..1 or 0%..100%)")?),
            None => None,
        };
        match a.get(0, "file") {
            Some((v, sp)) => {
                let file = self.to_str(&v, sp, "LUT file")?.to_string();
                let (path, fingerprint) = self
                    .host
                    .read_lut(&file)
                    .map_err(|e| LangError::new(sp, e))?;
                look.lut = Some(Lut {
                    path,
                    fingerprint,
                    mix: mix.unwrap_or(1.0),
                });
            }
            None => match (mix, look.lut.as_mut()) {
                (None, _) => look.lut = None,
                (Some(m), Some(l)) => l.mix = m,
                (Some(_), None) => {
                    return Err(LangError::new(
                        span,
                        "lut(mix=) changes the mix of a LUT: give the file first, lut(\"look.cube\")",
                    ));
                }
            },
        }
        Ok(look.non_neutral())
    }

    fn to_str<'v>(&self, v: &'v Val, span: Span, what: &str) -> Result<&'v str, LangError> {
        match v {
            Val::Str(s) => Ok(s),
            other => Err(LangError::new(
                span,
                format!("{what} must be a string in quotes, got a {}", other.kind()),
            )),
        }
    }

    fn to_bool(&self, v: &Val, span: Span, what: &str) -> Result<bool, LangError> {
        match v {
            Val::Bool(b) => Ok(*b),
            other => Err(LangError::new(
                span,
                format!("{what} must be true or false, got a {}", other.kind()),
            )),
        }
    }

    fn asset(&self, id: &str) -> &Asset {
        &self.p.assets[id]
    }

    // ---- calls ----

    fn call(&mut self, call: &Call, a: Args, bind: Option<&str>) -> Result<Val, LangError> {
        let span = call.span;
        match call.name.as_str() {
            // Without a clip on the left: the whole frame (before titles).
            "grade" | "lut" => {
                let look = self.p.settings.look.take();
                self.p.settings.look = self.look(look, &call.name, &a, span)?;
                Ok(Val::Unit)
            }
            "project" => {
                a.check(1, &["name", "fps", "size", "sample_rate", "loudness"])?;
                if let Some((v, sp)) = a.get(0, "name") {
                    self.p.name = self.to_str(&v, sp, "name")?.to_string();
                }
                if let Some((v, sp)) = a.kw("fps") {
                    self.p.settings.fps = match &v {
                        Val::Str(s) => Rate::parse(s).map_err(|e| LangError::new(sp, e.0))?,
                        Val::Num(n, _) => {
                            Rate::parse(&format!("{n}")).map_err(|e| LangError::new(sp, e.0))?
                        }
                        other => {
                            return Err(LangError::new(
                                sp,
                                format!(
                                    "fps must be a number or \"30000/1001\", got a {}",
                                    other.kind()
                                ),
                            ));
                        }
                    };
                }
                if let Some((v, sp)) = a.kw("size") {
                    match &v {
                        Val::List(l) if l.len() == 2 => {
                            let w = self.to_num(&l[0], sp, "size width")?;
                            let h = self.to_num(&l[1], sp, "size height")?;
                            if w.fract() != 0.0
                                || h.fract() != 0.0
                                || w < 1.0
                                || h < 1.0
                                || w > 16384.0
                                || h > 16384.0
                            {
                                return Err(LangError::new(
                                    sp,
                                    "size must be whole positive pixels, e.g. size=(1920,1080)",
                                ));
                            }
                            self.p.settings.width = w as u32;
                            self.p.settings.height = h as u32;
                        }
                        _ => {
                            return Err(LangError::new(
                                sp,
                                "size must be (width, height), e.g. size=(1920,1080)",
                            ));
                        }
                    }
                }
                if let Some((v, sp)) = a.kw("sample_rate") {
                    let n = self.to_num(&v, sp, "sample_rate")?;
                    if n.fract() != 0.0 || n <= 0.0 || n > 384_000.0 {
                        return Err(LangError::new(
                            sp,
                            "sample_rate must be a whole number of Hz",
                        ));
                    }
                    self.p.settings.sample_rate = n as u32;
                }
                if let Some((v, sp)) = a.kw("loudness") {
                    // A target in LUFS (validated: BAD_LOUDNESS), or false to turn it off.
                    self.p.settings.loudness = match &v {
                        Val::Bool(false) => None,
                        _ => Some(self.to_num(&v, sp, "loudness (LUFS, e.g. -14, or false)")?),
                    };
                }
                Ok(Val::Unit)
            }
            "load" => {
                a.check(1, &["path"])?;
                let (v, sp) = a.req(0, "path")?;
                let path = self.to_str(&v, sp, "path")?.to_string();
                self.load(&path, bind, sp)
            }
            "dip" | "wipe" | "slide" => {
                let opt = if call.name == "dip" { "color" } else { "dir" };
                a.check(1, &["dur", opt])?;
                let (v, sp) = a.req(0, "dur")?;
                let t = self.to_time(&v, sp, &format!("{} duration", call.name))?;
                if t.0 <= 0 {
                    return Err(LangError::new(
                        sp,
                        format!("{} duration must be positive", call.name),
                    ));
                }
                let (which, wsp) = match a.get(1, opt) {
                    Some((v, sp)) => (self.to_str(&v, sp, opt)?.to_string(), sp),
                    None => (
                        if opt == "color" { "black" } else { "left" }.to_string(),
                        sp,
                    ),
                };
                let allowed: &[&str] = if opt == "color" {
                    &["black", "white"]
                } else {
                    &["left", "right", "up", "down"]
                };
                if !allowed.contains(&which.as_str()) {
                    return Err(LangError::new(
                        wsp,
                        format!("{}: {opt} is one of {}", call.name, allowed.join(", ")),
                    ));
                }
                let kind = TransitionKind::parse(&format!("{}_{which}", call.name))
                    .ok_or_else(|| LangError::new(wsp, "unknown transition"))?;
                Ok(Val::Transition(kind, t))
            }
            "gap" | "dissolve" => {
                a.check(1, &["dur"])?;
                let (v, sp) = a.req(0, "dur")?;
                let t = self.to_time(&v, sp, &format!("{} duration", call.name))?;
                if t.0 <= 0 {
                    return Err(LangError::new(
                        sp,
                        format!("{} duration must be positive", call.name),
                    ));
                }
                Ok(if call.name == "gap" {
                    Val::Gap(t)
                } else {
                    Val::Transition(TransitionKind::Dissolve, t)
                })
            }
            "timeline" | "append" => {
                a.check(usize::MAX, &[])?;
                let mut items = Vec::new();
                for (v, sp) in &a.pos {
                    self.collect_items(v.clone(), *sp, &mut items)?;
                }
                let track = &mut self.p.main_track_mut().items;
                if call.name == "timeline" {
                    *track = items;
                } else {
                    track.extend(items);
                }
                Ok(Val::Unit)
            }
            "insert" => {
                a.check(1, &["item", "at", "before", "after"])?;
                let (v, sp) = a.req(0, "item")?;
                let mut items = Vec::new();
                self.collect_items(v, sp, &mut items)?;
                let len = self.p.main_track().items.len();
                let idx = if let Some((v, sp)) = a.kw("at") {
                    let n = self.to_num(&v, sp, "at")?;
                    if n.fract() != 0.0 || n < 1.0 || n > (len + 1) as f64 {
                        return Err(LangError::new(
                            sp,
                            format!("at must be a position 1..{} (1 = first)", len + 1),
                        ));
                    }
                    n as usize - 1
                } else if let Some((v, sp)) = a.kw("before") {
                    self.position_of(&v, sp)?
                } else if let Some((v, sp)) = a.kw("after") {
                    self.position_of(&v, sp)? + 1
                } else {
                    return Err(LangError::new(
                        span,
                        "insert() needs at=N, before=clip or after=clip",
                    ));
                };
                let track = &mut self.p.main_track_mut().items;
                for (k, it) in items.into_iter().enumerate() {
                    track.insert(idx + k, it);
                }
                Ok(Val::Unit)
            }
            "remove" => {
                a.check(1, &["item"])?;
                let (v, sp) = a.req(0, "item")?;
                // A removed clip takes the dissolves that touched it along.
                match &v {
                    Val::Clip(ClipVal { id: Some(id), .. }) => {
                        let hits: Vec<usize> = (0..self.p.main_track().items.len())
                            .filter(|&i| {
                                matches!(&self.p.main_track().items[i], Item::Clip { clip } if clip == id)
                            })
                            .collect();
                        let placed = self.unplace(id);
                        if hits.is_empty() && placed == 0 {
                            return Err(LangError::new(
                                sp,
                                format!("clip '{id}' is not on V1 or an overlay track"),
                            ));
                        }
                        self.p.remove_v1_items(&hits);
                    }
                    Val::Seq(id) => {
                        let hits: Vec<usize> = (0..self.p.main_track().items.len())
                            .filter(|&i| {
                                matches!(&self.p.main_track().items[i], Item::Sequence { sequence } if sequence == id)
                            })
                            .collect();
                        if hits.is_empty() {
                            return Err(LangError::new(
                                sp,
                                format!("sequence '{id}' is not on V1"),
                            ));
                        }
                        self.p.remove_v1_items(&hits);
                    }
                    Val::Num(n, _) => {
                        let len = self.p.main_track().items.len();
                        if n.fract() != 0.0 || *n < 1.0 || *n > len as f64 {
                            return Err(LangError::new(sp, format!("position must be 1..{len}")));
                        }
                        self.p.remove_v1_items(&[*n as usize - 1]);
                    }
                    other => {
                        return Err(LangError::new(
                            sp,
                            format!(
                                "remove() takes a named clip or a 1-based position, got a {}",
                                other.kind()
                            ),
                        ));
                    }
                }
                Ok(Val::Unit)
            }
            "del" => {
                a.check(1, &["name"])?;
                let (v, sp) = a.req(0, "name")?;
                let name = match &v {
                    Val::Str(s) => s.clone(),
                    Val::Clip(ClipVal { id: Some(id), .. })
                    | Val::Asset(id)
                    | Val::Ann(id)
                    | Val::Seq(id) => id.clone(),
                    other => {
                        return Err(LangError::new(
                            sp,
                            format!("del() takes a name, got a {}", other.kind()),
                        ));
                    }
                };
                self.delete(&name, sp)?;
                Ok(Val::Unit)
            }
            "annotate" => self.annotate(a, bind),
            "draw" => self.draw(call, a),
            "image" => self.image(a),
            "font" => self.font(a),
            "import" => self.import(a),
            "music" => self.music(a, bind),
            "place" => self.place(a, bind),
            "split" => self.split(a),
            "roll" | "slip" => self.roll_slip(&call.name, a),
            "marker" => self.marker(a),
            "sequence" => {
                a.check(usize::MAX, &[])?;
                let Some(name) = bind else {
                    return Err(LangError::new(
                        span,
                        "sequence() must be assigned to a name: s = sequence(a, b)",
                    ));
                };
                if self.p.clips.contains_key(name)
                    || self.p.assets.contains_key(name)
                    || self.p.annotations.contains_key(name)
                    || self.p.titles.contains_key(name)
                {
                    return Err(LangError::new(
                        span,
                        format!("'{name}' is already used; choose another name"),
                    ));
                }
                let mut items = Vec::new();
                for (v, sp) in &a.pos {
                    self.collect_items(v.clone(), *sp, &mut items)?;
                }
                if items.is_empty() {
                    return Err(LangError::new(span, "sequence() needs at least one item"));
                }
                self.p.values.remove(name);
                self.p.sequences.insert(name.to_string(), items);
                if self.p.sequence_cycle(name) {
                    return Err(LangError::new(
                        span,
                        format!("sequence '{name}' would contain itself"),
                    ));
                }
                Ok(Val::Seq(name.to_string()))
            }
            "remove_markers" => {
                a.check(1, &["label"])?;
                match a.get(0, "label") {
                    None => self.p.markers.clear(),
                    Some((v, sp)) => {
                        let label = self.to_str(&v, sp, "marker label")?.to_string();
                        let before = self.p.markers.len();
                        self.p.markers.retain(|m| m.label != label);
                        if self.p.markers.len() == before {
                            return Err(LangError::new(sp, format!("no marker \"{label}\"")));
                        }
                    }
                }
                Ok(Val::Unit)
            }
            "subtitles" => self.subtitles(a),
            "remove_subtitles" => {
                a.check(0, &[])?;
                self.p.subtitles = None;
                Ok(Val::Unit)
            }
            "title" => self.title(a, bind),
            "remove_title" => {
                a.check(1, &["title"])?;
                match a.get(0, "title") {
                    None => self.p.text_track_mut().items.clear(),
                    Some((v, sp)) => {
                        let id = match &v {
                            Val::Title(id) | Val::Str(id) => id.clone(),
                            other => {
                                return Err(LangError::new(
                                    sp,
                                    format!("remove_title() takes a title, got a {}", other.kind()),
                                ));
                            }
                        };
                        let track = &mut self.p.text_track_mut().items;
                        let before = track.len();
                        track.retain(|i| !matches!(i, Item::Title { title, .. } if *title == id));
                        if track.len() == before {
                            self.p.prune_empty_tracks();
                            return Err(LangError::new(
                                sp,
                                format!("'{id}' is not on {TEXT_TRACK}"),
                            ));
                        }
                    }
                }
                self.p.prune_empty_tracks();
                Ok(Val::Unit)
            }
            "remove_music" => {
                a.check(1, &["clip"])?;
                match a.get(0, "clip") {
                    None => audio_items(&mut self.p).into_iter().for_each(|t| t.clear()),
                    Some((v, sp)) => {
                        let id = match &v {
                            Val::Clip(ClipVal { id: Some(id), .. }) => id.clone(),
                            Val::Str(s) => s.clone(),
                            other => {
                                return Err(LangError::new(
                                    sp,
                                    format!(
                                        "remove_music() takes a named music clip, got a {}",
                                        other.kind()
                                    ),
                                ));
                            }
                        };
                        let mut found = false;
                        for track in audio_items(&mut self.p) {
                            let before = track.len();
                            track
                                .retain(|i| !matches!(i, Item::Placed { clip, .. } if *clip == id));
                            found |= track.len() != before;
                        }
                        if !found {
                            self.p.prune_empty_tracks();
                            return Err(LangError::new(
                                sp,
                                format!("'{id}' is not on an audio track"),
                            ));
                        }
                    }
                }
                self.p.prune_empty_tracks();
                Ok(Val::Unit)
            }
            "lint_policy" => {
                a.check(0, &["min_clip", "ignore"])?;
                if let Some((v, sp)) = a.kw("min_clip") {
                    self.p.settings.lint.min_clip = self.to_time(&v, sp, "min_clip")?;
                }
                if let Some((v, sp)) = a.kw("ignore") {
                    let Val::List(items) = v else {
                        return Err(LangError::new(
                            sp,
                            "ignore must be a list of lint codes, e.g. [\"GAP\"]",
                        ));
                    };
                    let mut codes = Vec::new();
                    for it in &items {
                        codes.push(self.to_str(it, sp, "lint code")?.to_ascii_uppercase());
                    }
                    self.p.settings.lint.ignore = codes;
                }
                Ok(Val::Unit)
            }
            "dur" => {
                a.check(1, &["of"])?;
                match a.get(0, "of") {
                    None => Ok(Val::Time(self.p.duration())),
                    Some((v, sp)) => match v {
                        Val::Asset(id) => Ok(Val::Time(self.asset(&id).video_duration())),
                        Val::Clip(c) => Ok(Val::Time(
                            self.fps().frames_to_time(c.clip.frames(self.fps())),
                        )),
                        Val::Ann(id) => {
                            let n = &self.p.annotations[&id];
                            Ok(Val::Time(n.end.saturating_sub(n.start)))
                        }
                        Val::Seq(id) => Ok(Val::Time(
                            self.fps().frames_to_time(self.p.sequence_frames(&id)),
                        )),
                        other => Err(LangError::new(
                            sp,
                            format!(
                                "dur() takes an asset, clip, sequence or annotation, got a {}",
                                other.kind()
                            ),
                        )),
                    },
                }
            }
            "shot" => {
                a.check(2, &["asset", "n"])?;
                let (v, sp) = a.req(0, "asset")?;
                let (n, nsp) = a.req(1, "n")?;
                self.shot(v, sp, n, nsp)
            }
            "start" | "end" => {
                a.check(1, &["clip"])?;
                let (v, sp) = a.req(0, "clip")?;
                let Val::Clip(ClipVal { id: Some(id), .. }) = v else {
                    return Err(LangError::new(
                        sp,
                        format!(
                            "{}() takes a named clip on V1, got a {}",
                            call.name,
                            v.kind()
                        ),
                    ));
                };
                if self.p.clip_edge(&id, false).is_none() {
                    return Err(LangError::new(
                        sp,
                        format!("'{id}' is not on V1; at=start(c) follows V1 clips"),
                    ));
                }
                Ok(Val::At(Anchor {
                    clip: id,
                    end: call.name == "end",
                    offset: Time::ZERO,
                }))
            }
            "beat" => {
                a.check(2, &["of", "n"])?;
                let (v, sp) = a.req(0, "of")?;
                let (n, nsp) = a.req(1, "n")?;
                let n = self.to_num(&n, nsp, "n (1 = the first beat)")?;
                if n < 1.0 || n.fract() != 0.0 {
                    return Err(LangError::new(nsp, "n counts beats from 1"));
                }
                self.beat(v, sp, n as usize)
            }
            "shots" => {
                a.check(1, &["asset"])?;
                let (v, sp) = a.req(0, "asset")?;
                let Val::Asset(id) = v else {
                    return Err(LangError::new(
                        sp,
                        format!("shots() takes an asset, got a {}", v.kind()),
                    ));
                };
                let asset = self.asset(&id).clone();
                let shots = self
                    .host
                    .shots(&asset)
                    .ok_or_else(|| LangError::new(sp, not_analyzed(&id)))?;
                let list: Vec<String> = shots
                    .iter()
                    .enumerate()
                    .map(|(i, (s, e))| {
                        format!("#{} {}-{}", i + 1, s.clock_short(), e.clock_short())
                    })
                    .collect();
                self.notes.push(format!(
                    "shots({id}) = {} [{}]",
                    shots.len(),
                    list.join(" ")
                ));
                Ok(Val::Unit)
            }
            other if self.is_effect(other) => self.effect_clip(call, a),
            other => {
                let hint = if PIPE_OPS.contains(&other) {
                    format!(" ('{other}' is a pipe operation: write `x | {other}(...)`)")
                } else {
                    suggest(other, FUNCTIONS.iter().copied())
                };
                Err(LangError::new(
                    span,
                    format!(
                        "unknown function '{other}'{hint}; functions: {}",
                        FUNCTIONS.join(", ")
                    ),
                ))
            }
        }
    }

    /// An operation on a clip. One that trims it, or changes where or how fast its source
    /// plays, starts the clock of its effects again: an effect belongs to the clip.
    fn pipe(&mut self, op: &Call, a: Args) -> Result<Val, LangError> {
        let before = match a.pos.first() {
            Some((Val::Clip(c), _)) if !c.clip.fx.is_empty() => {
                Some((c.clip.src_in, c.clip.src_out, c.clip.speed))
            }
            _ => None,
        };
        let mut out = self.pipe_op(op, a)?;
        if let (Some(old), Val::Clip(c)) = (before, &mut out)
            && (c.clip.src_in, c.clip.src_out, c.clip.speed) != old
        {
            c.clip.restart_effects();
        }
        Ok(out)
    }

    fn pipe_op(&mut self, op: &Call, a: Args) -> Result<Val, LangError> {
        let span = op.span;
        let (base, bsp) = a.pos[0].clone();
        // Operations on assets other than trim/shot first take the whole asset as a clip.
        let mut cv = match (&base, op.name.as_str()) {
            (Val::Asset(_), "trim" | "shot" | "phrase") => None,
            (Val::Asset(id), _) => {
                let len = self.asset(id).video_duration();
                Some(ClipVal {
                    id: None,
                    clip: Clip::new("", id.clone(), Time::ZERO, len),
                })
            }
            (Val::Clip(c), _) => Some(c.clone()),
            (Val::Seq(id), name) if self.is_effect(name) => {
                return Err(LangError::new(
                    span,
                    format!(
                        "effects go on clips, and the sequence '{id}' has no picture of its own: put {name} on its clips, sequence(a | {name}(…), b | {name}(…))"
                    ),
                ));
            }
            (other, _) => {
                return Err(LangError::new(
                    bsp,
                    format!(
                        "'| {}' needs an asset or clip on the left, got a {}",
                        op.name,
                        other.kind()
                    ),
                ));
            }
        };
        let shift = |a: &Args| Args {
            fname: a.fname.clone(),
            span: a.span,
            pos: a.pos[1..].to_vec(),
            kw: a.kw.clone(),
        };
        let rest = shift(&a);
        match op.name.as_str() {
            "trim" => {
                rest.check(2, &["from", "to", "dur"])?;
                let (asset_id, origin, limit, template) = match &base {
                    Val::Asset(id) => (
                        id.clone(),
                        Time::ZERO,
                        self.asset(id).video_duration(),
                        None,
                    ),
                    Val::Clip(c) => (
                        c.clip.asset.clone(),
                        c.clip.src_in,
                        c.clip.src_out,
                        Some(c.clip.clone()),
                    ),
                    _ => unreachable_kind(bsp)?,
                };
                let (fv, fsp) = rest.req(0, "from")?;
                let from = self.to_time(&fv, fsp, "trim from")?;
                let to = match (rest.get(1, "to"), rest.kw("dur")) {
                    (Some(_), Some((_, sp))) => {
                        return Err(LangError::new(
                            sp,
                            "trim() takes either to= or dur=, not both",
                        ));
                    }
                    (Some((v, sp)), None) => self.to_time(&v, sp, "trim to")?,
                    (None, Some((v, sp))) => {
                        let d = self.to_time(&v, sp, "trim dur")?;
                        from.checked_add(d)
                            .ok_or_else(|| LangError::new(sp, "time out of range"))?
                    }
                    (None, None) => limit.saturating_sub(origin),
                };
                if to <= from {
                    return Err(LangError::new(
                        span,
                        format!("trim end {to} must be after start {from}"),
                    ));
                }
                let src_in = origin.saturating_add(from);
                let src_out = origin.saturating_add(to);
                if src_in < origin || src_out > limit {
                    let what = if template.is_some() { "clip" } else { "source" };
                    return Err(LangError::new(
                        span,
                        format!(
                            "trim {from}..{to} is outside the {what} (0..{}; asset '{asset_id}' is {} long)",
                            limit.saturating_sub(origin),
                            self.asset(&asset_id).video_duration()
                        ),
                    ));
                }
                let mut clip = template
                    .unwrap_or_else(|| Clip::new("", asset_id.clone(), Time::ZERO, Time::ZERO));
                clip.src_in = src_in;
                clip.src_out = src_out;
                Ok(Val::Clip(ClipVal { id: None, clip }))
            }
            "shot" => {
                rest.check(1, &["n"])?;
                let (n, nsp) = rest.req(0, "n")?;
                self.shot(base, bsp, n, nsp)
            }
            "phrase" => self.phrase(&base, bsp, &rest),
            "mute" => {
                rest.check(1, &["on"])?;
                let on = match rest.get(0, "on") {
                    Some((v, sp)) => self.to_bool(&v, sp, "mute")?,
                    None => true,
                };
                if let Some(c) = cv.as_mut() {
                    c.clip.mute = on;
                    c.id = None;
                }
                Ok(Val::Clip(cv.ok_or_else(|| {
                    LangError::new(span, "mute needs a clip")
                })?))
            }
            "loudness" => {
                rest.check(1, &["lufs"])?;
                let mut c = cv.ok_or_else(|| LangError::new(span, "loudness needs a clip"))?;
                c.id = None;
                let (v, sp) = rest.req(0, "lufs")?;
                c.clip.level = match &v {
                    Val::Bool(false) => None,
                    _ => Some(self.to_num(&v, sp, "loudness (LUFS, e.g. -21, or false)")?),
                };
                Ok(Val::Clip(c))
            }
            "volume" => {
                rest.check(1, &["db", "keys", "ease"])?;
                let ease = self.ease_arg(&rest)?;
                let mut c = cv.ok_or_else(|| LangError::new(span, "volume needs a clip"))?;
                c.id = None;
                match (rest.get(0, "db"), rest.kw("keys")) {
                    (Some(_), Some((_, sp))) => {
                        return Err(LangError::new(
                            sp,
                            "volume() takes a gain or keys=, not both",
                        ));
                    }
                    (None, None) => {
                        return Err(LangError::new(
                            span,
                            "volume() needs a gain (-6db) or keys=[(0s, -20db), (2s, 0db)]",
                        ));
                    }
                    (Some((v, sp)), None) => {
                        c.clip.gain_db = self.to_num(&v, sp, "volume (dB, e.g. -6db)")?;
                        c.clip.keys.volume.clear();
                    }
                    (None, Some((v, sp))) => {
                        let mut keys = Vec::new();
                        for (at, val, vsp, curve) in self.key_list(&v, sp, "volume keys", ease)? {
                            keys.push(Key {
                                at,
                                v: self.to_num(&val, vsp, "volume key (dB)")?,
                                curve,
                            });
                        }
                        c.clip.keys.volume = keys;
                        c.clip.gain_db = 0.0;
                    }
                }
                Ok(Val::Clip(c))
            }
            "trim_in" | "trim_out" => {
                rest.check(1, &["by"])?;
                let (v, sp) = rest.req(0, "by")?;
                let d = self.to_time(&v, sp, "trim amount (timeline time, e.g. +0.5s or -12f)")?;
                let mut c = cv.ok_or_else(|| LangError::new(span, "trim needs a clip"))?;
                c.id = None;
                let ds = c.clip.speed.src(d);
                if op.name == "trim_in" {
                    c.clip.src_in = c.clip.src_in.saturating_add(ds);
                    c.clip.keys = Box::new(c.clip.keys.shifted(d));
                } else {
                    c.clip.src_out = c.clip.src_out.saturating_add(ds);
                }
                if c.clip.frames(self.fps()) < 1 {
                    return Err(LangError::new(
                        sp,
                        format!("{}({d}) leaves less than a frame of the clip", op.name),
                    ));
                }
                Ok(Val::Clip(c))
            }
            "speed" => {
                rest.check(1, &["factor"])?;
                let (v, sp) = rest.req(0, "factor")?;
                let speed = match &v {
                    // An exact decimal literal (1.25 -> 5/4); other numbers to 1/1000.
                    Val::Num(n, exact) if *n > 0.0 => exact
                        .and_then(Speed::from_decimal)
                        .or_else(|| Speed::new((n * 1000.0).round() as u64, 1000)),
                    Val::Num(..) => None,
                    other => {
                        return Err(LangError::new(
                            sp,
                            format!(
                                "speed takes a factor (2 = twice as fast, 0.5 = half speed), got a {}",
                                other.kind()
                            ),
                        ));
                    }
                }
                .ok_or_else(|| LangError::new(sp, "speed must be a positive factor"))?;
                let mut c = cv.ok_or_else(|| LangError::new(span, "speed needs a clip"))?;
                c.clip.speed = speed;
                c.id = None;
                Ok(Val::Clip(c))
            }
            "grade" | "lut" => {
                let mut c = cv.ok_or_else(|| LangError::new(span, "grade/lut need a clip"))?;
                let look = c.clip.look.take().map(|b| *b);
                c.clip.look = self.look(look, &op.name, &rest, span)?.map(Box::new);
                c.id = None;
                Ok(Val::Clip(c))
            }
            "transform" => {
                rest.check(0, &["scale", "pos", "opacity", "crop", "ease"])?;
                let ease = self.ease_arg(&rest)?;
                let mut c = cv.ok_or_else(|| LangError::new(span, "transform needs a clip"))?;
                c.id = None;
                if rest.kw.is_empty() {
                    // transform() with no arguments removes it and its keyframes.
                    c.clip.transform = None;
                    c.clip.keys.scale.clear();
                    c.clip.keys.pos.clear();
                    c.clip.keys.opacity.clear();
                    return Ok(Val::Clip(c));
                }
                let mut t = c.clip.transform.unwrap_or_default();
                // A value sets the property (and drops its keys); a list of (time, value)
                // pairs keyframes it.
                for (name, what) in [
                    ("scale", "scale (e.g. 0.4 or 40%)"),
                    ("opacity", "opacity (0..1 or 0%..100%)"),
                ] {
                    let Some((v, sp)) = rest.kw(name) else {
                        continue;
                    };
                    let keys = if is_key_list(&v) {
                        let mut keys = Vec::new();
                        for (at, val, vsp, curve) in self.key_list(&v, sp, name, ease)? {
                            keys.push(Key {
                                at,
                                v: self.to_num(&val, vsp, what)?,
                                curve,
                            });
                        }
                        keys
                    } else {
                        let n = self.to_num(&v, sp, what)?;
                        if name == "scale" {
                            t.scale = n;
                        } else {
                            t.opacity = n;
                        }
                        Vec::new()
                    };
                    if name == "scale" {
                        c.clip.keys.scale = keys;
                    } else {
                        c.clip.keys.opacity = keys;
                    }
                }
                if let Some((v, sp)) = rest.kw("pos") {
                    if is_key_list(&v) {
                        let mut keys = Vec::new();
                        for (at, val, vsp, curve) in self.key_list(&v, sp, "pos", ease)? {
                            let (x, y) = self.pos_pair(&val, vsp)?;
                            keys.push(PosKey { at, x, y, curve });
                        }
                        c.clip.keys.pos = keys;
                    } else {
                        (t.x, t.y) = self.pos_pair(&v, sp)?;
                        c.clip.keys.pos.clear();
                    }
                }
                if let Some((v, sp)) = rest.kw("crop") {
                    let Val::List(l) = &v else {
                        return Err(LangError::new(
                            sp,
                            "crop must be (left, top, right, bottom) fractions of the source",
                        ));
                    };
                    if l.len() != 4 {
                        return Err(LangError::new(
                            sp,
                            "crop must be (left, top, right, bottom)",
                        ));
                    }
                    for (k, it) in l.iter().enumerate() {
                        t.crop[k] = self.to_num(it, sp, "crop")?;
                    }
                }
                c.clip.transform = Some(t);
                Ok(Val::Clip(c))
            }
            "fade_in" | "fade_out" | "fade" => {
                rest.check(1, &["dur"])?;
                let (v, sp) = rest.req(0, "dur")?;
                let d = self.to_time(&v, sp, "fade duration")?;
                if d.is_negative() {
                    return Err(LangError::new(sp, "fade duration must not be negative"));
                }
                let mut c = cv.ok_or_else(|| LangError::new(span, "fade needs a clip"))?;
                if op.name != "fade_out" {
                    c.clip.fade_in = d;
                }
                if op.name != "fade_in" {
                    c.clip.fade_out = d;
                }
                c.id = None;
                Ok(Val::Clip(c))
            }
            "remove_effects" => self.remove_effects(op, cv, &rest),
            other if self.is_effect(other) => self.use_effect(op, cv, &rest),
            other => {
                let hint = if FUNCTIONS.contains(&other) {
                    format!(" ('{other}' is a function: call it as {other}(...))")
                } else {
                    suggest(other, PIPE_OPS.iter().copied())
                };
                Err(LangError::new(
                    span,
                    format!(
                        "unknown operation '| {other}'{hint}; operations: {}",
                        PIPE_OPS.join(", ")
                    ),
                ))
            }
        }
    }

    /// `x | phrase("text", n=, pad=)`: a clip covering the spoken words that match `text` in
    /// the asset's transcript (on a clip: within its source range, keeping its settings).
    fn phrase(&mut self, base: &Val, bsp: Span, a: &Args) -> Result<Val, LangError> {
        a.check(1, &["text", "n", "pad"])?;
        let (tv, tsp) = a.req(0, "text")?;
        let text = self.to_str(&tv, tsp, "phrase text")?.to_string();
        let (asset_id, origin, limit, template) = match base {
            Val::Asset(id) => (
                id.clone(),
                Time::ZERO,
                self.asset(id).video_duration(),
                None,
            ),
            Val::Clip(c) => (
                c.clip.asset.clone(),
                c.clip.src_in,
                c.clip.src_out,
                Some(c.clip.clone()),
            ),
            other => {
                return Err(LangError::new(
                    bsp,
                    format!("phrase() needs an asset or clip, got a {}", other.kind()),
                ));
            }
        };
        let asset = self.asset(&asset_id).clone();
        let transcript = self.host.transcript(&asset).ok_or_else(|| {
            LangError::new(
                bsp,
                format!(
                    "'{asset_id}' has no transcript yet; run inspect(q=\"transcript\", id=\"{asset_id}\") first (needs a transcription backend, see doctor)"
                ),
            )
        })?;
        let words: Vec<_> = transcript
            .words
            .iter()
            .filter(|w| w.start >= origin && w.end <= limit)
            .cloned()
            .collect();
        let hits = find_phrase(&words, &text);
        let span_of = |&(i, j): &(usize, usize)| (words[i].start, words[j].end);
        let where_ = if template.is_some() {
            "the clip"
        } else {
            "the transcript"
        };
        let (start, end) = match (hits.len(), a.kw("n")) {
            (0, _) => {
                return Err(LangError::new(
                    tsp,
                    format!(
                        "\"{text}\" is not in {where_} of '{asset_id}' (by {})",
                        transcript.model
                    ),
                ));
            }
            (_, Some((nv, nsp))) => {
                let n = self.to_num(&nv, nsp, "n")?;
                if n.fract() != 0.0 || n < 1.0 || n > hits.len() as f64 {
                    return Err(LangError::new(
                        nsp,
                        format!(
                            "\"{text}\" occurs {} time(s); n must be 1..{}",
                            hits.len(),
                            hits.len()
                        ),
                    ));
                }
                span_of(&hits[n as usize - 1])
            }
            (1, None) => span_of(&hits[0]),
            (k, None) => {
                let at: Vec<String> = hits
                    .iter()
                    .take(10)
                    .map(|h| span_of(h).0.clock_short())
                    .collect();
                return Err(LangError::new(
                    tsp,
                    format!(
                        "\"{text}\" occurs {k} times in {where_} of '{asset_id}' (at {}); pick one with n=",
                        at.join(", ")
                    ),
                ));
            }
        };
        let pad = match a.kw("pad") {
            Some((v, sp)) => {
                let p = self.to_time(&v, sp, "pad")?;
                if p.is_negative() {
                    return Err(LangError::new(sp, "pad must not be negative"));
                }
                p
            }
            None => Time::ZERO,
        };
        let mut clip =
            template.unwrap_or_else(|| Clip::new("", asset_id.clone(), Time::ZERO, Time::ZERO));
        clip.src_in = start.saturating_sub(pad).max(origin);
        clip.src_out = end.saturating_add(pad).min(limit);
        Ok(Val::Clip(ClipVal { id: None, clip }))
    }

    fn shot(&mut self, v: Val, sp: Span, n: Val, nsp: Span) -> Result<Val, LangError> {
        let Val::Asset(id) = v else {
            return Err(LangError::new(
                sp,
                format!("shot() needs an asset, got a {}", v.kind()),
            ));
        };
        let k = self.to_num(&n, nsp, "shot number")?;
        let asset = self.asset(&id).clone();
        let shots = self
            .host
            .shots(&asset)
            .ok_or_else(|| LangError::new(sp, not_analyzed(&id)))?;
        if k.fract() != 0.0 || k < 1.0 || k > shots.len() as f64 {
            return Err(LangError::new(
                nsp,
                format!(
                    "'{id}' has {} shots; shot number must be 1..{}",
                    shots.len(),
                    shots.len()
                ),
            ));
        }
        let (s, e) = shots[k as usize - 1];
        Ok(Val::Clip(ClipVal {
            id: None,
            clip: Clip::new("", id, s, e),
        }))
    }

    fn load(&mut self, path: &str, bind: Option<&str>, sp: Span) -> Result<Val, LangError> {
        let mut asset = self.host.import(path).map_err(|e| LangError::new(sp, e))?;
        if let Some(existing) = self
            .p
            .assets
            .values()
            .find(|a| a.path == asset.path)
            .map(|a| a.id.clone())
        {
            let cur = &self.p.assets[&existing];
            if cur.fingerprint != asset.fingerprint {
                asset.id = existing.clone();
                self.notes.push(format!(
                    "source of '{existing}' changed on disk; metadata refreshed"
                ));
                self.p.assets.insert(existing.clone(), asset);
            }
            return Ok(Val::Asset(existing));
        }
        let id = match bind {
            Some(name) if !self.taken(name) => name.to_string(),
            Some(name) if self.p.values.contains_key(name) => {
                self.p.values.remove(name);
                name.to_string()
            }
            Some(name) => {
                return Err(LangError::new(
                    sp,
                    format!("'{name}' is already used; choose another name"),
                ));
            }
            None => self.fresh("asset"),
        };
        asset.id = id.clone();
        self.p.assets.insert(id.clone(), asset);
        Ok(Val::Asset(id))
    }

    fn collect_items(&mut self, v: Val, sp: Span, out: &mut Vec<Item>) -> Result<(), LangError> {
        match v {
            Val::List(items) => {
                for it in items {
                    self.collect_items(it, sp, out)?;
                }
            }
            Val::Gap(t) => out.push(Item::Gap { duration: t }),
            Val::Transition(kind, t) => out.push(Item::Transition { kind, duration: t }),
            Val::Seq(id) => out.push(Item::Sequence { sequence: id }),
            Val::Clip(cv) => {
                let id = match cv.id {
                    Some(id) if self.p.clips.get(&id) == Some(&cv.clip) => id,
                    _ => {
                        let id = self.fresh("clip");
                        let mut clip = cv.clip;
                        clip.id = id.clone();
                        self.p.clips.insert(id.clone(), clip);
                        id
                    }
                };
                out.push(Item::Clip { clip: id });
            }
            Val::Asset(aid) => {
                let len = self.asset(&aid).video_duration();
                let id = self.fresh("clip");
                self.p
                    .clips
                    .insert(id.clone(), Clip::new(id.clone(), aid, Time::ZERO, len));
                out.push(Item::Clip { clip: id });
            }
            other => {
                return Err(LangError::new(
                    sp,
                    format!(
                        "timeline items must be clips, assets, sequences, gap(...) or dissolve(...), got a {}",
                        other.kind()
                    ),
                ));
            }
        }
        if out.len() > MAX_LIST {
            return Err(LangError::new(
                sp,
                format!("more than {MAX_LIST} timeline items"),
            ));
        }
        Ok(())
    }

    fn position_of(&self, v: &Val, sp: Span) -> Result<usize, LangError> {
        let Val::Clip(ClipVal { id: Some(id), .. }) = v else {
            return Err(LangError::new(
                sp,
                "before=/after= take a named clip on the timeline",
            ));
        };
        self.p
            .main_track()
            .items
            .iter()
            .position(|i| matches!(i, Item::Clip { clip } if clip == id))
            .ok_or_else(|| LangError::new(sp, format!("clip '{id}' is not on the timeline")))
    }

    fn delete(&mut self, name: &str, sp: Span) -> Result<(), LangError> {
        if self.p.clips.remove(name).is_some() {
            self.p.remove_clip_uses(name);
            return Ok(());
        }
        if self.p.titles.remove(name).is_some() {
            for track in &mut self.p.timeline.tracks {
                track
                    .items
                    .retain(|i| !matches!(i, Item::Title { title, .. } if title == name));
            }
            self.p.prune_empty_tracks();
            return Ok(());
        }
        if self.p.sequences.remove(name).is_some() {
            self.p.remove_sequence_uses(name);
            return Ok(());
        }
        if self.p.values.remove(name).is_some() || self.p.annotations.remove(name).is_some() {
            return Ok(());
        }
        if self.p.assets.contains_key(name) {
            let users: Vec<&str> = self
                .p
                .clips
                .values()
                .filter(|c| c.asset == name)
                .map(|c| c.id.as_str())
                .collect();
            if !users.is_empty() {
                return Err(LangError::new(
                    sp,
                    format!(
                        "asset '{name}' is used by clips {}; delete them first",
                        users.join(", ")
                    ),
                ));
            }
            self.p.annotations.retain(|_, n| n.asset != name);
            self.p.assets.remove(name);
            return Ok(());
        }
        Err(LangError::new(sp, format!("nothing named '{name}'")))
    }

    /// Cues from the transcripts of `assets` (all V1 assets when empty) at their V1 times.
    /// Assets without a transcript contribute nothing.
    fn transcript_cues(&mut self, assets: &[String]) -> Vec<subtitle::Cue> {
        let mut ids: Vec<String> = if assets.is_empty() {
            self.p
                .layout()
                .iter()
                .filter_map(|x| match &x.kind {
                    cinecut_model::project::PlacedKind::Clip { asset, .. } => Some(asset.clone()),
                    _ => None,
                })
                .collect()
        } else {
            assets.to_vec()
        };
        ids.sort();
        ids.dedup();
        let mut transcripts = Vec::new();
        for id in ids {
            if let Some(a) = self.p.assets.get(&id).cloned()
                && let Some(t) = self.host.transcript(&a)
            {
                transcripts.push((id, t.words));
            }
        }
        subtitle::cues_from_words(&subtitle::timeline_words(&self.p, &transcripts))
    }

    /// `subtitles("file.srt", offset=, burn=true, size=0.055, pos="bottom", color=, bg=)` or
    /// `subtitles(from=asset | "timeline", ...)`: cues in timeline time.
    fn subtitles(&mut self, a: Args) -> Result<Val, LangError> {
        a.check(
            1,
            &[&["file", "from", "offset", "burn", "pos"], TEXT_PARAMS].concat(),
        )?;
        let source = match (a.get(0, "file"), a.kw("from")) {
            (Some(_), Some((_, sp))) => {
                return Err(LangError::new(
                    sp,
                    "subtitles() takes a file or from=, not both",
                ));
            }
            (None, None) => {
                return Err(LangError::new(
                    a.span,
                    "subtitles() needs a file (\"subs.srt\") or from=asset / from=\"timeline\"",
                ));
            }
            (Some((v, sp)), None) => {
                let path = self.to_str(&v, sp, "subtitle file")?.to_string();
                let offset = match a.kw("offset") {
                    Some((v, sp)) => self.to_time(&v, sp, "offset")?,
                    None => Time::ZERO,
                };
                let (abs, text) = self
                    .host
                    .read_subtitles(&path)
                    .map_err(|e| LangError::new(sp, e))?;
                let cues = subtitle::parse(&text)
                    .map_err(|e| LangError::new(sp, format!("{path}: {e}")))?
                    .into_iter()
                    .filter_map(|c| {
                        let (s, e) = (c.start.saturating_add(offset), c.end.saturating_add(offset));
                        (e > Time::ZERO).then(|| subtitle::Cue {
                            start: s.max(Time::ZERO),
                            end: e,
                            text: c.text,
                        })
                    })
                    .collect();
                (SubtitleSource::File { path: abs, offset }, Some(cues))
            }
            (None, Some((v, sp))) => {
                let assets = match &v {
                    Val::Str(s) if s == "timeline" => Vec::new(),
                    Val::Asset(id) => {
                        let asset = self.asset(id).clone();
                        if self.host.transcript(&asset).is_none() {
                            return Err(LangError::new(
                                sp,
                                format!(
                                    "'{id}' has no transcript yet; run inspect(q=\"transcript\", id=\"{id}\") first, then check each line you caption with from=, to=, verify=true"
                                ),
                            ));
                        }
                        vec![id.clone()]
                    }
                    other => {
                        return Err(LangError::new(
                            sp,
                            format!(
                                "from= takes an asset or \"timeline\", got a {}",
                                other.kind()
                            ),
                        ));
                    }
                };
                (SubtitleSource::Transcripts { assets }, None)
            }
        };
        let (source, cues) = source;
        let burn = match a.kw("burn") {
            Some((v, sp)) => self.to_bool(&v, sp, "burn")?,
            None => true,
        };
        let pos = match a.kw("pos") {
            None => TitlePos::Bottom,
            Some((Val::Str(s), sp)) => match s.as_str() {
                "bottom" => TitlePos::Bottom,
                "top" => TitlePos::Top,
                "center" | "centre" | "middle" => TitlePos::Center,
                other => {
                    return Err(LangError::new(
                        sp,
                        format!("pos must be \"bottom\", \"top\" or \"center\", got \"{other}\""),
                    ));
                }
            },
            Some((other, sp)) => {
                return Err(LangError::new(
                    sp,
                    format!(
                        "pos must be \"bottom\", \"top\" or \"center\", got a {}",
                        other.kind()
                    ),
                ));
            }
        };
        let style = self.text_style(&a, pos, Preset::subtitle_size)?;
        let mut st = Subtitles {
            source,
            cues: cues.unwrap_or_default(),
            burn,
            pos,
            style,
        };
        if let SubtitleSource::Transcripts { assets } = &st.source {
            let assets = assets.clone();
            st.cues = self.transcript_cues(&assets);
        }
        self.p.subtitles = Some(st);
        Ok(Val::Unit)
    }

    /// The parameters of `TEXT_PARAMS`: how a title or the subtitles look.
    fn text_style(
        &mut self,
        a: &Args,
        pos: TitlePos,
        size: fn(Preset) -> f64,
    ) -> Result<TextStyle, LangError> {
        let preset = match a.kw("style") {
            Some((v, sp)) => {
                let name = self.to_str(&v, sp, "style")?;
                Preset::parse(name).ok_or_else(|| {
                    LangError::new(
                        sp,
                        format!("style must be {}, got \"{name}\"", Preset::NAMES),
                    )
                })?
            }
            None => Preset::default(),
        };
        let color_kw = |ev: &Self, key: &str| -> Result<Option<[u8; 4]>, LangError> {
            a.kw(key)
                .map(|(v, sp)| {
                    parse_color(ev.to_str(&v, sp, key)?).map_err(|m| LangError::new(sp, m))
                })
                .transpose()
        };
        let bg = match a.kw("bg") {
            Some((Val::Bool(false), _)) => None,
            Some(_) => color_kw(self, "bg")?,
            None => preset.bg(),
        };
        let size = match a.kw("size") {
            Some((v, sp)) => {
                self.to_num(&v, sp, "size (fraction of the frame height, e.g. 0.07)")?
            }
            None => size(preset),
        };
        let color = color_kw(self, "color")?.unwrap_or([255; 4]);
        let weight = match a.kw("weight") {
            Some((v, sp)) => {
                let name = self.to_str(&v, sp, "weight")?;
                Some(Weight::parse(name).ok_or_else(|| {
                    LangError::new(
                        sp,
                        format!("weight must be {}, got \"{name}\"", Weight::NAMES),
                    )
                })?)
            }
            None => None,
        };
        let num = |ev: &Self, key: &str| -> Result<Option<f64>, LangError> {
            a.kw(key).map(|(v, sp)| ev.to_num(&v, sp, key)).transpose()
        };
        let outline = match a.kw("outline") {
            Some((Val::Bool(false), _)) => Some(0.0),
            Some((Val::Bool(true), sp)) => {
                return Err(LangError::new(
                    sp,
                    "outline must be false or a width as a fraction of the font height, e.g. 0.03",
                ));
            }
            _ => num(self, "outline")?,
        };
        let style = TextStyle {
            size,
            color,
            bg,
            look: TextLook {
                preset,
                weight,
                font: self.font_file(a)?,
                outline,
                outline_color: color_kw(self, "outline_color")?,
                shadow: self.shadow(a)?,
                radius: num(self, "radius")?,
                padding: num(self, "padding")?,
                line_height: num(self, "line_height")?,
                margin: num(self, "margin")?,
            },
        };
        // A parameter that would change nothing is a mistake worth saying.
        for (key, useless, why) in [
            (
                "outline_color",
                style.outline().is_none(),
                "there is no outline here; add outline=0.03",
            ),
            ("radius", bg.is_none(), "it shapes the box; add bg="),
            ("padding", bg.is_none(), "it shapes the box; add bg="),
            (
                "margin",
                !matches!(pos, TitlePos::Top | TitlePos::Bottom),
                "it is the distance from the edge for pos=\"top\" or pos=\"bottom\"",
            ),
        ] {
            if let (true, Some((_, sp))) = (useless, a.kw(key)) {
                return Err(LangError::new(sp, format!("{key}= has no effect: {why}")));
            }
        }
        Ok(style)
    }

    /// `shadow=true | false | (blur, dy, opacity)`.
    fn shadow(&self, a: &Args) -> Result<Option<Shadow>, LangError> {
        Ok(match a.kw("shadow") {
            None => None,
            Some((Val::Bool(on), _)) => Some(if on { Shadow::SOFT } else { Shadow::NONE }),
            Some((Val::List(l), sp)) if l.len() == 3 => Some(Shadow {
                blur: self.to_num(&l[0], sp, "shadow blur (fraction of the font height)")?,
                dy: self.to_num(&l[1], sp, "shadow dy (fraction of the font height)")?,
                opacity: self.to_num(&l[2], sp, "shadow opacity (0..1)")?,
            }),
            Some((_, sp)) => {
                return Err(LangError::new(
                    sp,
                    "shadow must be true, false or (blur, dy, opacity), e.g. (0.12, 0.04, 0.6)",
                ));
            }
        })
    }

    /// `font="file.ttf"`, with `face=` for one of the faces of a collection.
    fn font_file(&mut self, a: &Args) -> Result<Option<FontFile>, LangError> {
        let Some((v, sp)) = a.kw("font") else {
            return match a.kw("face") {
                Some((_, sp)) => Err(LangError::new(
                    sp,
                    "face= chooses a face of a font file; give the file too: font=\"fonts/My.ttc\"",
                )),
                None => Ok(None),
            };
        };
        if let Some((_, sp)) = a.kw("weight") {
            return Err(LangError::new(
                sp,
                "weight= chooses a weight of the bundled Inter and cannot be combined with font=; use the font file of that weight, or face= for a collection",
            ));
        }
        let path = self.to_str(&v, sp, "font file")?.to_string();
        let face = match a.kw("face") {
            None => None,
            Some((Val::Str(s), _)) => Some(FaceChoice::Name(s)),
            Some((Val::Num(n, _), _)) if n >= 0.0 && n.fract() == 0.0 && n < 65536.0 => {
                Some(FaceChoice::Index(n as u32))
            }
            Some((_, sp)) => {
                return Err(LangError::new(
                    sp,
                    "face must be a name (\"Medium\") or the number of the face, from 0",
                ));
            }
        };
        self.host
            .read_font(&path, face.as_ref())
            .map(Some)
            .map_err(|e| LangError::new(sp, e))
    }

    /// `title("text", at=0s, dur=3s, pos="center", size=0.07, color="white", bg=, fade=)`: a
    /// text title on the T1 track. Bound to a name, re-running it updates the title in place.
    fn title(&mut self, a: Args, bind: Option<&str>) -> Result<Val, LangError> {
        a.check(
            1,
            &[
                &["text", "at", "dur", "pos", "fade", "fade_in", "fade_out"],
                TEXT_PARAMS,
            ]
            .concat(),
        )?;
        let (tv, tsp) = a.req(0, "text")?;
        let text = self.to_str(&tv, tsp, "title text")?.to_string();
        let time_kw = |ev: &Self, key: &str, default: Time| -> Result<Time, LangError> {
            match a.kw(key) {
                Some((v, sp)) => {
                    let t = ev.to_time(&v, sp, key)?;
                    if t.is_negative() {
                        return Err(LangError::new(sp, format!("{key} must not be negative")));
                    }
                    Ok(t)
                }
                None => Ok(default),
            }
        };
        let (at, anchor) = match a.kw("at") {
            Some((v, sp)) => self.at_arg(&v, sp)?,
            None => (Time::ZERO, None),
        };
        let dur = time_kw(self, "dur", Time::from_secs(3))?;
        let fade = time_kw(self, "fade", Time::ZERO)?;
        let fade_in = time_kw(self, "fade_in", fade)?;
        let fade_out = time_kw(self, "fade_out", fade)?;
        let pos = match a.kw("pos") {
            None => TitlePos::Center,
            Some((Val::Str(s), sp)) => match s.as_str() {
                "center" | "centre" | "middle" => TitlePos::Center,
                "top" => TitlePos::Top,
                "bottom" => TitlePos::Bottom,
                other => {
                    return Err(LangError::new(
                        sp,
                        format!(
                            "pos must be \"center\", \"top\", \"bottom\" or (x, y), got \"{other}\""
                        ),
                    ));
                }
            },
            Some((Val::List(l), sp)) if l.len() == 2 => TitlePos::At {
                x: self.to_num(&l[0], sp, "pos x (0..1)")?,
                y: self.to_num(&l[1], sp, "pos y (0..1)")?,
            },
            Some((other, sp)) => {
                return Err(LangError::new(
                    sp,
                    format!(
                        "pos must be \"center\", \"top\", \"bottom\" or (x, y) fractions of the frame, got a {}",
                        other.kind()
                    ),
                ));
            }
        };
        let style = self.text_style(&a, pos, Preset::title_size)?;
        let id = match bind {
            Some(name) => {
                if self.p.clips.contains_key(name)
                    || self.p.assets.contains_key(name)
                    || self.p.annotations.contains_key(name)
                {
                    return Err(LangError::new(
                        a.span,
                        format!("'{name}' is already used; choose another name"),
                    ));
                }
                self.p.values.remove(name);
                name.to_string()
            }
            None => loop {
                self.p.counters.title += 1;
                let id = format!("title_{}", self.p.counters.title);
                if !self.taken(&id) {
                    break id;
                }
            },
        };
        self.p.titles.insert(
            id.clone(),
            Title {
                id: id.clone(),
                text,
                dur,
                pos,
                style,
                fade_in,
                fade_out,
            },
        );
        self.anchor(&id, anchor);
        let track = &mut self.p.text_track_mut().items;
        match track
            .iter_mut()
            .find(|i| matches!(i, Item::Title { title, .. } if *title == id))
        {
            Some(Item::Title { at: pos, .. }) => *pos = at,
            _ => track.push(Item::Title {
                title: id.clone(),
                at,
            }),
        }
        track.sort_by(|x, y| match (x, y) {
            (Item::Title { title: t1, at: a1 }, Item::Title { title: t2, at: a2 }) => {
                a1.cmp(a2).then_with(|| t1.cmp(t2))
            }
            _ => std::cmp::Ordering::Equal,
        });
        Ok(Val::Title(id))
    }

    /// `[(time, value), ...]`: keyframes in increasing time order (validation checks the order).
    /// `[(time, value), (time, value, "ease"), ...]`: each key with its curve to the next
    /// (`ease` when the key names none).
    fn key_list(
        &self,
        v: &Val,
        sp: Span,
        what: &str,
        ease: Ease,
    ) -> Result<Vec<(Time, Val, Span, Curve)>, LangError> {
        let shape = || {
            LangError::new(
                sp,
                format!(
                    "{what} must be a list of (time, value) pairs, e.g. [(0s, 0.3), (2s, 1, \"ease\")]"
                ),
            )
        };
        let Val::List(items) = v else {
            return Err(shape());
        };
        if items.is_empty() {
            return Err(shape());
        }
        let mut out = Vec::new();
        for it in items {
            let Val::List(pair) = it else {
                return Err(shape());
            };
            let (at, val, e) = match pair.as_slice() {
                [at, val] => (at, val, ease),
                [at, val, name @ Val::Str(_)] => (at, val, self.ease(name, sp)?),
                _ => return Err(shape()),
            };
            out.push((
                self.to_time(at, sp, "key time")?,
                val.clone(),
                sp,
                Curve::of(e),
            ));
        }
        Ok(out)
    }

    /// An ease name: linear, ease, ease_in, ease_out or hold.
    fn ease(&self, v: &Val, sp: Span) -> Result<Ease, LangError> {
        let name = self.to_str(v, sp, "ease")?;
        Ease::parse(name).ok_or_else(|| {
            LangError::new(
                sp,
                format!("unknown ease '{name}': linear, ease, ease_in, ease_out or hold"),
            )
        })
    }

    /// The `ease=` argument of a call (linear without one).
    fn ease_arg(&self, a: &Args) -> Result<Ease, LangError> {
        match a.kw("ease") {
            Some((v, sp)) => self.ease(&v, sp),
            None => Ok(Ease::Linear),
        }
    }

    fn pos_pair(&self, v: &Val, sp: Span) -> Result<(f64, f64), LangError> {
        match v {
            Val::List(l) if l.len() == 2 => Ok((
                self.to_num(&l[0], sp, "pos x")?,
                self.to_num(&l[1], sp, "pos y")?,
            )),
            Val::List(_) => Err(LangError::new(sp, "pos must be (x, y)")),
            _ => Err(LangError::new(
                sp,
                "pos must be (x, y): the picture's centre as fractions of the frame",
            )),
        }
    }

    /// `marker(12s, "drop")` adds a marker and returns its time; `marker("drop", n=)` returns
    /// the time of the marker with that label (the nth by time when there are several).
    fn marker(&mut self, a: Args) -> Result<Val, LangError> {
        a.check(2, &["at", "label", "n"])?;
        let (first, fsp) = a.req(0, "at")?;
        if let Val::Str(label) = &first {
            if a.pos.len() > 1 {
                return Err(LangError::new(
                    a.span,
                    "marker() takes a time and a label: marker(12s, \"drop\")",
                ));
            }
            let hits: Vec<Time> = self
                .p
                .markers
                .iter()
                .filter(|m| m.label == *label)
                .map(|m| m.at)
                .collect();
            let n = match a.kw("n") {
                Some((v, sp)) => {
                    let n = self.to_num(&v, sp, "n")?;
                    if n.fract() != 0.0 || n < 1.0 || n > hits.len() as f64 {
                        return Err(LangError::new(
                            sp,
                            format!(
                                "\"{label}\" marks {} time(s); n must be 1..{}",
                                hits.len(),
                                hits.len()
                            ),
                        ));
                    }
                    n as usize
                }
                None if hits.len() == 1 => 1,
                None if hits.is_empty() => {
                    let known: Vec<&str> =
                        self.p.markers.iter().map(|m| m.label.as_str()).collect();
                    return Err(LangError::new(
                        fsp,
                        format!(
                            "no marker \"{label}\"{}",
                            if known.is_empty() {
                                String::new()
                            } else {
                                format!(" (markers: {})", known.join(", "))
                            }
                        ),
                    ));
                }
                None => {
                    return Err(LangError::new(
                        fsp,
                        format!("\"{label}\" marks {} times; pick one with n=", hits.len()),
                    ));
                }
            };
            return Ok(Val::Time(hits[n - 1]));
        }
        if a.kw("n").is_some() {
            return Err(LangError::new(
                a.span,
                "n= picks among markers: marker(\"label\", n=2)",
            ));
        }
        let at = self.to_time(&first, fsp, "marker time")?;
        let (lv, lsp) = a.req(1, "label")?;
        let label = self.to_str(&lv, lsp, "marker label")?.to_string();
        let m = cinecut_model::project::Marker { at, label };
        if !self.p.markers.contains(&m) {
            self.p.markers.push(m);
            self.p
                .markers
                .sort_by(|x, y| x.at.cmp(&y.at).then_with(|| x.label.cmp(&y.label)));
        }
        Ok(Val::Time(at))
    }

    /// `roll(a, b, d)`: move the cut between adjacent V1 clips `a` and `b` by `d` of timeline
    /// time (`a` ends later, `b` starts later; the timeline length stays). `slip(c, d)`: play
    /// `c`'s source `d` later (in and out move together; length and position stay).
    fn roll_slip(&mut self, name: &str, a: Args) -> Result<Val, LangError> {
        let roll = name == "roll";
        if roll {
            a.check(3, &["a", "b", "by"])?;
        } else {
            a.check(2, &["clip", "by"])?;
        }
        let named = |ev: &Self, (v, sp): (Val, Span)| -> Result<String, LangError> {
            match &v {
                Val::Clip(ClipVal { id: Some(id), clip }) if ev.p.clips.get(id) == Some(clip) => {
                    Ok(id.clone())
                }
                other => Err(LangError::new(
                    sp,
                    format!("{name}() takes named clips, got a {}", other.kind()),
                )),
            }
        };
        let first = named(self, a.req(0, if roll { "a" } else { "clip" })?)?;
        let second = if roll {
            Some(named(self, a.req(1, "b")?)?)
        } else {
            None
        };
        let (dv, dsp) = a.req(if roll { 2 } else { 1 }, "by")?;
        let d = self.to_time(&dv, dsp, "amount (timeline time, e.g. +5f or -0.2s)")?;
        let fps = self.fps();
        let too_short = |id: &str| {
            LangError::new(
                dsp,
                format!("{name}({d}) leaves less than a frame of '{id}'"),
            )
        };
        match second {
            Some(b) => {
                let items = &self.p.main_track().items;
                let adjacent = items.iter().enumerate().any(|(i, it)| {
                    matches!(it, Item::Clip { clip } if *clip == first)
                        && match items.get(i + 1) {
                            Some(Item::Clip { clip }) => *clip == b,
                            Some(Item::Transition { .. }) => {
                                matches!(items.get(i + 2), Some(Item::Clip { clip }) if *clip == b)
                            }
                            _ => false,
                        }
                });
                if !adjacent {
                    return Err(LangError::new(
                        a.span,
                        format!("roll() needs '{first}' directly followed by '{b}' on V1"),
                    ));
                }
                let mut ca = self.p.clips[&first].clone();
                let mut cb = self.p.clips[&b].clone();
                ca.src_out = ca.src_out.saturating_add(ca.speed.src(d));
                cb.src_in = cb.src_in.saturating_add(cb.speed.src(d));
                cb.keys = Box::new(cb.keys.shifted(d));
                if ca.frames(fps) < 1 {
                    return Err(too_short(&first));
                }
                if cb.frames(fps) < 1 {
                    return Err(too_short(&b));
                }
                ca.restart_effects();
                cb.restart_effects();
                self.p.clips.insert(first, ca);
                self.p.clips.insert(b, cb);
            }
            None => {
                let mut c = self.p.clips[&first].clone();
                let ds = c.speed.src(d);
                c.src_in = c.src_in.saturating_add(ds);
                c.src_out = c.src_out.saturating_add(ds);
                c.restart_effects();
                self.p.clips.insert(first, c);
            }
        }
        Ok(Val::Unit)
    }

    /// `split(c, at=1.5s)`: cut a named clip `at` (clip-local timeline time, rounded to a frame)
    /// into `c_a` and `c_b`, which replace every use of `c` (V1, overlay tracks, A2) and `c`.
    fn split(&mut self, a: Args) -> Result<Val, LangError> {
        a.check(2, &["clip", "at"])?;
        let (v, sp) = a.req(0, "clip")?;
        let (id, clip) = match &v {
            Val::Clip(ClipVal { id: Some(id), clip }) if self.p.clips.get(id) == Some(clip) => {
                (id.clone(), clip.clone())
            }
            other => {
                return Err(LangError::new(
                    sp,
                    format!("split() takes a named clip, got a {}", other.kind()),
                ));
            }
        };
        let (tv, tsp) = a.req(1, "at")?;
        let at = self.to_time(&tv, tsp, "split point (time from the clip's start)")?;
        let fps = self.fps();
        let n = fps.time_to_frames_round(at);
        let ids = (format!("{id}_a"), format!("{id}_b"));
        for name in [&ids.0, &ids.1] {
            if self.taken(name) {
                return Err(LangError::new(
                    a.span,
                    format!("'{name}' already exists; rename or del(\"{name}\") it first"),
                ));
            }
        }
        let total = clip.frames(fps);
        let Some((ca, cb)) = clip.split(n, fps, (&ids.0, &ids.1)) else {
            return Err(LangError::new(
                tsp,
                format!(
                    "at must lie inside '{id}': 1f..{}f from its start (it is {} long)",
                    total - 1,
                    fps.frames_to_time(total)
                ),
            ));
        };
        let a_len = ca.timeline_len();
        for items in self.p.sequences.values_mut() {
            if items
                .iter()
                .any(|i| matches!(i, Item::Clip { clip } if *clip == id))
            {
                *items = items
                    .drain(..)
                    .flat_map(|i| match i {
                        Item::Clip { clip } if clip == id => vec![
                            Item::Clip {
                                clip: ids.0.clone(),
                            },
                            Item::Clip {
                                clip: ids.1.clone(),
                            },
                        ],
                        other => vec![other],
                    })
                    .collect();
            }
        }
        for track in &mut self.p.timeline.tracks {
            let video = track.kind == TrackKind::Video;
            let mut items = Vec::with_capacity(track.items.len() + 1);
            for item in track.items.drain(..) {
                match item {
                    Item::Clip { clip } if clip == id => {
                        items.push(Item::Clip {
                            clip: ids.0.clone(),
                        });
                        items.push(Item::Clip {
                            clip: ids.1.clone(),
                        });
                    }
                    Item::Placed { clip, at } if clip == id => {
                        // Overlays are frame-quantized; A2 items play exact times.
                        let b_at = if video {
                            fps.frames_to_time(fps.time_to_frames_round(at) + n)
                        } else {
                            at.saturating_add(a_len)
                        };
                        items.push(Item::Placed {
                            clip: ids.0.clone(),
                            at,
                        });
                        items.push(Item::Placed {
                            clip: ids.1.clone(),
                            at: b_at,
                        });
                    }
                    other => items.push(other),
                }
            }
            track.items = items;
        }
        self.p.clips.remove(&id);
        self.p.clips.insert(ids.0.clone(), ca);
        self.p.clips.insert(ids.1.clone(), cb);
        Ok(Val::Unit)
    }

    /// Take clip `id` off every overlay video track; returns the number of items removed.
    fn unplace(&mut self, id: &str) -> usize {
        let mut n = 0;
        for track in self.p.timeline.tracks.iter_mut().skip(1) {
            if track.kind == TrackKind::Video {
                let before = track.items.len();
                track
                    .items
                    .retain(|i| !matches!(i, Item::Placed { clip, .. } if clip == id));
                n += before - track.items.len();
            }
        }
        self.p.prune_empty_tracks();
        n
    }

    /// `place(source, at=0s, track="V2")`: put a clip (an asset means the whole file) on an
    /// overlay video track at timeline time `at`. A clip is placed once: placing it again
    /// (or re-running a bound `pip = place(...)`) moves it.
    fn place(&mut self, a: Args, bind: Option<&str>) -> Result<Val, LangError> {
        a.check(2, &["source", "at", "track"])?;
        let (src, ssp) = a.req(0, "source")?;
        let (clip, named) = match &src {
            Val::Asset(id) => (
                Clip::new("", id.clone(), Time::ZERO, self.asset(id).video_duration()),
                None,
            ),
            Val::Clip(cv) => (
                cv.clip.clone(),
                cv.id
                    .clone()
                    .filter(|id| self.p.clips.get(id) == Some(&cv.clip)),
            ),
            other => {
                return Err(LangError::new(
                    ssp,
                    format!("place() takes an asset or clip, got a {}", other.kind()),
                ));
            }
        };
        let (at, anchor) = match a.get(1, "at") {
            Some((v, sp)) => self.at_arg(&v, sp)?,
            None => (Time::ZERO, None),
        };
        let track = match a.kw("track") {
            Some((v, sp)) => {
                let t = self.to_str(&v, sp, "track")?.to_ascii_uppercase();
                if overlay_track_number(&t).is_none() {
                    return Err(LangError::new(
                        sp,
                        format!(
                            "track must be \"V2\"..\"V{MAX_VIDEO_TRACK}\" (V1 is magnetic: use timeline()/insert())"
                        ),
                    ));
                }
                t
            }
            None => "V2".to_string(),
        };
        let id = match (bind, named) {
            (Some(name), _) => {
                if self.p.assets.contains_key(name)
                    || self.p.annotations.contains_key(name)
                    || self.p.titles.contains_key(name)
                {
                    return Err(LangError::new(
                        a.span,
                        format!("'{name}' is already used; choose another name"),
                    ));
                }
                self.p.values.remove(name);
                name.to_string()
            }
            (None, Some(id)) => id,
            (None, None) => self.fresh("clip"),
        };
        let mut clip = clip;
        clip.id = id.clone();
        self.p.clips.insert(id.clone(), clip.clone());
        self.unplace(&id);
        self.anchor(&id, anchor);
        let items = &mut self.p.overlay_track_mut(&track).items;
        items.push(Item::Placed {
            clip: id.clone(),
            at,
        });
        items.sort_by(|x, y| match (x, y) {
            (Item::Placed { clip: c1, at: a1 }, Item::Placed { clip: c2, at: a2 }) => {
                a1.cmp(a2).then_with(|| c1.cmp(c2))
            }
            _ => std::cmp::Ordering::Equal,
        });
        Ok(Val::Clip(ClipVal { id: Some(id), clip }))
    }

    /// `music(source, at=0s, volume=-18db, fade_in=, fade_out=)`: place a clip (an asset means
    /// its whole audio) on the A2 track at timeline time `at`. Bound to a name, re-running it
    /// updates that clip and its position in place.
    fn music(&mut self, a: Args, bind: Option<&str>) -> Result<Val, LangError> {
        a.check(
            2,
            &[
                "source",
                "at",
                "volume",
                "fade_in",
                "fade_out",
                "track",
                "duck",
                "duck_fade",
            ],
        )?;
        let (src, ssp) = a.req(0, "source")?;
        let track_id = match a.kw("track") {
            Some((v, sp)) => {
                let t = self.to_str(&v, sp, "track")?.to_string();
                if audio_track_number(&t).is_none() {
                    return Err(LangError::new(
                        sp,
                        format!("music goes on audio tracks A2..A{MAX_AUDIO_TRACK}, not '{t}'"),
                    ));
                }
                t
            }
            None => AUDIO_TRACK.to_string(),
        };
        let mut clip = match &src {
            Val::Asset(id) => {
                Clip::new("", id.clone(), Time::ZERO, self.asset(id).audio_duration())
            }
            Val::Clip(cv) => cv.clip.clone(),
            other => {
                return Err(LangError::new(
                    ssp,
                    format!("music() takes an asset or clip, got a {}", other.kind()),
                ));
            }
        };
        let (at, anchor) = match a.get(1, "at") {
            Some((v, sp)) => self.at_arg(&v, sp)?,
            None => (Time::ZERO, None),
        };
        clip.gain_db = match a.kw("volume") {
            Some((v, sp)) => self.to_num(&v, sp, "volume (dB, e.g. -18db)")?,
            // A clip keeps its own volume(); otherwise the bed sits at the default level.
            None if clip.gain_db != 0.0 => clip.gain_db,
            None => DEFAULT_MUSIC_DB,
        };
        for (key, is_in) in [("fade_in", true), ("fade_out", false)] {
            if let Some((v, sp)) = a.kw(key) {
                let d = self.to_time(&v, sp, key)?;
                if d.is_negative() {
                    return Err(LangError::new(sp, format!("{key} must not be negative")));
                }
                if is_in {
                    clip.fade_in = d;
                } else {
                    clip.fade_out = d;
                }
            }
        }
        // Ducking under V1: duck=-12db (false or 0db turns it off), duck_fade= the ramps.
        if let Some((v, sp)) = a.kw("duck") {
            clip.duck = match &v {
                Val::Bool(false) => None,
                _ => {
                    let db = self.to_num(&v, sp, "duck (dB, e.g. -12db, or false)")?;
                    (db != 0.0).then(|| {
                        Box::new(Duck {
                            db,
                            fade: clip.duck.as_ref().map(|d| d.fade).unwrap_or(DUCK_FADE),
                        })
                    })
                }
            };
        }
        if let Some((v, sp)) = a.kw("duck_fade") {
            let fade = self.to_time(&v, sp, "duck_fade")?;
            match clip.duck.as_mut() {
                Some(d) => d.fade = fade,
                None => {
                    return Err(LangError::new(
                        sp,
                        "duck_fade= needs duck= (e.g. duck=-12db, duck_fade=0.3s)",
                    ));
                }
            }
        }
        let id = match bind {
            Some(name) => name.to_string(),
            None => self.fresh("clip"),
        };
        clip.id = id.clone();
        self.p.clips.insert(id.clone(), clip.clone());
        self.anchor(&id, anchor);
        // A bed moved to another track leaves its old one.
        for t in self
            .p
            .timeline
            .tracks
            .iter_mut()
            .filter(|t| t.kind == TrackKind::Audio && t.id != track_id)
        {
            t.items
                .retain(|i| !matches!(i, Item::Placed { clip, .. } if *clip == id));
        }
        self.p.prune_empty_tracks();
        let track = &mut self.p.audio_track_id_mut(&track_id).items;
        match track
            .iter_mut()
            .find(|i| matches!(i, Item::Placed { clip, .. } if *clip == id))
        {
            Some(Item::Placed { at: pos, .. }) => *pos = at,
            _ => track.push(Item::Placed {
                clip: id.clone(),
                at,
            }),
        }
        track.sort_by(|x, y| match (x, y) {
            (Item::Placed { clip: c1, at: a1 }, Item::Placed { clip: c2, at: a2 }) => {
                a1.cmp(a2).then_with(|| c1.cmp(c2))
            }
            _ => std::cmp::Ordering::Equal,
        });
        Ok(Val::Clip(ClipVal { id: Some(id), clip }))
    }

    fn annotate(&mut self, a: Args, bind: Option<&str>) -> Result<Val, LangError> {
        a.check(
            4,
            &[
                "target",
                "from",
                "to",
                "text",
                "tags",
                "confidence",
                "method",
                "model",
                "evidence",
            ],
        )?;
        let (target, tsp) = a.req(0, "target")?;
        let (asset, mut start, mut end) = match &target {
            Val::Asset(id) => (id.clone(), None, None),
            Val::Clip(c) => (
                c.clip.asset.clone(),
                Some(c.clip.src_in),
                Some(c.clip.src_out),
            ),
            other => {
                return Err(LangError::new(
                    tsp,
                    format!(
                        "annotate() target must be an asset or clip, got a {}",
                        other.kind()
                    ),
                ));
            }
        };
        // annotate(clip, "text") or annotate(asset, from, to, "text")
        let text_idx = if matches!(a.pos.get(1), Some((Val::Str(_), _))) {
            1
        } else {
            3
        };
        if text_idx == 3 {
            let (fv, fsp) = a.req(1, "from")?;
            let (tv, tosp) = a.req(2, "to")?;
            start = Some(self.to_time(&fv, fsp, "from")?);
            end = Some(self.to_time(&tv, tosp, "to")?);
        }
        let (Some(start), Some(end)) = (start, end) else {
            return Err(LangError::new(
                a.span,
                "annotate() on an asset needs from and to",
            ));
        };
        let (txt, xsp) = a.req(text_idx, "text")?;
        let text = self.to_str(&txt, xsp, "text")?.to_string();
        let len = self.asset(&asset).media.duration;
        if start.is_negative() || end <= start || end > len {
            return Err(LangError::new(
                a.span,
                format!("annotation range {start}..{end} must lie within 0..{len} of '{asset}'"),
            ));
        }
        let mut tags = Vec::new();
        if let Some((v, sp)) = a.kw("tags") {
            let Val::List(items) = v else {
                return Err(LangError::new(
                    sp,
                    "tags must be a list of strings, e.g. tags=[\"b-roll\"]",
                ));
            };
            for it in &items {
                tags.push(self.to_str(it, sp, "tag")?.to_lowercase());
            }
        }
        let confidence = match a.kw("confidence") {
            Some((v, sp)) => {
                let c = self.to_num(&v, sp, "confidence")?;
                if !(0.0..=1.0).contains(&c) {
                    return Err(LangError::new(sp, "confidence must be within 0..1"));
                }
                Some(c)
            }
            None => None,
        };
        let method = match a.kw("method") {
            Some((v, sp)) => self.to_str(&v, sp, "method")?.to_string(),
            None => "agent".to_string(),
        };
        let model = match a.kw("model") {
            Some((v, sp)) => Some(self.to_str(&v, sp, "model")?.to_string()),
            None => None,
        };
        let mut evidence = Vec::new();
        if let Some((v, sp)) = a.kw("evidence") {
            let items = match v {
                Val::List(items) => items,
                single => vec![single],
            };
            for it in &items {
                evidence.push(self.to_time(it, sp, "evidence time")?);
            }
        }
        let id = match bind {
            Some(name) if !self.taken(name) => name.to_string(),
            Some(name) if self.p.annotations.contains_key(name) => name.to_string(),
            Some(name) => {
                return Err(LangError::new(
                    a.span,
                    format!("'{name}' is already used; choose another name"),
                ));
            }
            None => self.fresh("annotation"),
        };
        self.p.annotations.insert(
            id.clone(),
            Annotation {
                id: id.clone(),
                asset,
                start,
                end,
                text,
                tags,
                confidence,
                method,
                model,
                evidence,
            },
        );
        Ok(Val::Ann(id))
    }
}

/// A keyframe list is a list whose items are lists (a constant `pos` is a list of numbers).
fn is_key_list(v: &Val) -> bool {
    matches!(v, Val::List(items) if matches!(items.first(), Some(Val::List(_))))
}

/// `#rrggbb`, `#rrggbbaa`, or a few names (white, black, yellow, red, green, blue, gray).
pub fn parse_color(s: &str) -> Result<[u8; 4], String> {
    let named = match s.trim().to_ascii_lowercase().as_str() {
        "white" => Some([255, 255, 255, 255]),
        "black" => Some([0, 0, 0, 255]),
        "yellow" => Some([255, 214, 10, 255]),
        "red" => Some([230, 40, 40, 255]),
        "green" => Some([40, 200, 80, 255]),
        "blue" => Some([40, 110, 230, 255]),
        "gray" | "grey" => Some([128, 128, 128, 255]),
        _ => None,
    };
    if let Some(c) = named {
        return Ok(c);
    }
    let hex = s.trim().strip_prefix('#').unwrap_or("");
    let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("x"), 16);
    match hex.len() {
        6 | 8 if hex.is_ascii() => {
            let mut c = [0, 0, 0, 255];
            for (k, slot) in c.iter_mut().enumerate().take(hex.len() / 2) {
                *slot = byte(k * 2).map_err(|_| format!("invalid color '{s}'"))?;
            }
            Ok(c)
        }
        _ => Err(format!(
            "invalid color '{s}' (use \"#rrggbb\", \"#rrggbbaa\" or white/black/yellow/red/green/blue/gray)"
        )),
    }
}

/// The parser keeps comparisons and conditions out of scripts; this is the second net.
fn only_in_effects(span: Span) -> LangError {
    LangError::new(
        span,
        "comparisons, and/or/not work only inside effect definitions and drawings",
    )
}

fn not_analyzed(id: &str) -> String {
    format!(
        "'{id}' has no shot index yet; run watch(target=\"{id}\", mode=\"shots\") or `cinecut-core scan` first"
    )
}

fn unreachable_kind(sp: Span) -> Result<(String, Time, Time, Option<Clip>), LangError> {
    Err(LangError::new(sp, "internal: unexpected value kind"))
}

fn arith(op: BinOp, a: Val, b: Val) -> Result<Val, String> {
    let overflow = || "time arithmetic overflow".to_string();
    let as_time = |v: &Val| match v {
        Val::Time(t) => Some(*t),
        Val::Num(_, Some(t)) => Some(*t),
        _ => None,
    };
    let scaled = |x: Time, f: f64| -> Result<Val, String> {
        let v = (x.0 as f64 * f).round();
        if !v.is_finite() || v.abs() > 9.0e18 {
            return Err(overflow());
        }
        Ok(Val::Time(Time(v as i64)))
    };
    match (op, &a, &b) {
        // An anchor moved by a time stays an anchor.
        (BinOp::Add | BinOp::Sub, Val::At(an), _) => {
            let Some(d) = as_time(&b) else {
                return Err(format!("cannot combine an anchor and a {}", b.kind()));
            };
            let offset = if op == BinOp::Add {
                an.offset.checked_add(d)
            } else {
                an.offset.checked_sub(d)
            }
            .ok_or_else(overflow)?;
            Ok(Val::At(Anchor {
                offset,
                ..an.clone()
            }))
        }
        (BinOp::Add, _, Val::At(_)) => arith(op, b, a),
        (BinOp::Add | BinOp::Sub, Val::Time(_), _) | (BinOp::Add | BinOp::Sub, _, Val::Time(_)) => {
            let (Some(x), Some(y)) = (as_time(&a), as_time(&b)) else {
                return Err(format!("cannot combine a {} and a {}", a.kind(), b.kind()));
            };
            let r = if op == BinOp::Add {
                x.checked_add(y)
            } else {
                x.checked_sub(y)
            };
            r.map(Val::Time).ok_or_else(overflow)
        }
        (BinOp::Mul, Val::Time(x), Val::Num(n, _)) | (BinOp::Mul, Val::Num(n, _), Val::Time(x)) => {
            scaled(*x, *n)
        }
        (BinOp::Div, Val::Time(x), Val::Num(n, _)) => {
            if *n == 0.0 {
                return Err("division by zero".into());
            }
            scaled(*x, 1.0 / n)
        }
        (BinOp::Div, Val::Time(x), Val::Time(y)) => {
            if y.0 == 0 {
                return Err("division by zero".into());
            }
            Ok(Val::Num(x.0 as f64 / y.0 as f64, None))
        }
        (_, Val::Num(x, ex), Val::Num(y, ey)) => {
            let r = match op {
                BinOp::Add => x + y,
                BinOp::Sub => x - y,
                BinOp::Mul => x * y,
                BinOp::Div => {
                    if *y == 0.0 {
                        return Err("division by zero".into());
                    }
                    x / y
                }
                _ => return Err(format!("'{}' works only inside effects", op.symbol())),
            };
            if !r.is_finite() {
                return Err("non-finite result".into());
            }
            // Keep exactness for sums of exact unitless seconds.
            let exact = match (op, ex, ey) {
                (BinOp::Add, Some(p), Some(q)) => p.checked_add(*q),
                (BinOp::Sub, Some(p), Some(q)) => p.checked_sub(*q),
                _ => None,
            };
            Ok(Val::Num(r, exact))
        }
        _ => Err(format!(
            "cannot apply {op:?} to a {} and a {}",
            a.kind(),
            b.kind()
        )),
    }
}

/// `MM:SS(.fff)` or `HH:MM:SS(.fff)`.
pub fn parse_clock(text: &str) -> Result<Time, String> {
    let parts: Vec<&str> = text.split(':').collect();
    let bad = || format!("invalid clock '{text}' (use MM:SS.mmm or HH:MM:SS.mmm)");
    let (h, m, s) = match parts.as_slice() {
        [m, s] => ("0", *m, *s),
        [h, m, s] => (*h, *m, *s),
        _ => return Err(bad()),
    };
    let h: i64 = h.parse().map_err(|_| bad())?;
    let m: i64 = m.parse().map_err(|_| bad())?;
    let secs = Time::parse_secs(s).map_err(|_| bad())?;
    if (parts.len() == 3 && m >= 60) || secs >= Time::from_secs(60) || s.starts_with('.') {
        return Err(bad());
    }
    Ok(Time::from_secs(h * 3600 + m * 60).saturating_add(secs))
}

/// A transition as the call that makes it: `dissolve(0.5s)`, `dip(0.5s, color="white")`.
pub(crate) fn transition_call(kind: TransitionKind, t: Time) -> String {
    match kind.name().split_once('_') {
        None => format!("{}({t})", kind.name()),
        Some(("dip", c)) => format!("dip({t}, color=\"{c}\")"),
        Some((f, d)) => format!("{f}({t}, dir=\"{d}\")"),
    }
}
