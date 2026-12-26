//! Effects and drawings: expressions over time, SVG templates, definitions. Text in, values out;
//! nothing here draws, reads a file or keeps state between frames.
//!
//! A definition is compiled once ([`Effect::compile`]): names, functions, arguments, layers and
//! files are checked then, with places in the definition or in its drawing files. Bound to its
//! arguments ([`Effect::bind`]) it computes the layers of any frame ([`Bound::frame`]) on any
//! thread; a frame depends only on the effect, the arguments and the time.

mod compile;
mod error;
mod funcs;
mod ir;
mod run;
mod template;
#[cfg(test)]
mod tests;
mod text;
mod value;

pub use error::{FxError, Place};

use crate::ast::{EffectDecl, Expr, ExprKind, Span, StmtKind};
use crate::parser::parse_effect;
use cinecut_model::fx::{FxValue, ImageFile, LutFile};
use cinecut_model::look::{Grade, Lut};
use cinecut_model::text::{FaceChoice, FontFile};
use cinecut_model::time::{Rate, Time};
pub(crate) use compile::is_reserved;
use compile::{Compiler, Fail, collect};
use ir::Inner;
use run::Cx;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
pub(crate) use text::{TextMap, literal_map};
use value::V;

/// The files a definition names, by the paths it gives. The caller has read them; see
/// [`files_of`].
#[derive(Debug, Clone, Copy)]
pub struct Files<'a> {
    /// The texts of drawing files.
    pub drawings: &'a BTreeMap<String, String>,
    pub images: &'a BTreeMap<String, ImageFile>,
    /// By [`FontRef::key`].
    pub fonts: &'a BTreeMap<String, FontFile>,
    pub luts: &'a BTreeMap<String, LutFile>,
}

impl Default for Files<'_> {
    /// No files.
    fn default() -> Self {
        static TEXTS: BTreeMap<String, String> = BTreeMap::new();
        static IMAGES: BTreeMap<String, ImageFile> = BTreeMap::new();
        static FONTS: BTreeMap<String, FontFile> = BTreeMap::new();
        static LUTS: BTreeMap<String, LutFile> = BTreeMap::new();
        Files {
            drawings: &TEXTS,
            images: &IMAGES,
            fonts: &FONTS,
            luts: &LUTS,
        }
    }
}

/// The files that a definition or a drawing names, as written there.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileRefs {
    /// Drawing files: their texts may name images and fonts too, see [`files_of_drawing`].
    pub drawings: BTreeSet<String>,
    pub images: BTreeSet<String>,
    /// By [`FontRef::key`].
    pub fonts: BTreeMap<String, FontRef>,
    pub luts: BTreeSet<String>,
}

/// `font("file.ttc", face="Medium")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontRef {
    pub path: String,
    pub face: Option<FaceChoice>,
}

impl FontRef {
    /// The name of this face in [`Files::fonts`]: the path as written, plus the face when one is
    /// named.
    pub fn key(&self) -> String {
        match &self.face {
            None => self.path.clone(),
            Some(FaceChoice::Index(n)) => format!("{} face={n}", self.path),
            Some(FaceChoice::Name(n)) => format!("{} face=\"{n}\"", self.path),
        }
    }
}

/// The longest definition, with its drawings.
pub const MAX_SOURCE: usize = crate::lexer::MAX_SOURCE_BYTES;

/// The files that the definition `source` names: drawing files, and the images, fonts and LUTs
/// of the definition and of its inline drawings. Images and fonts inside drawing files come from
/// [`files_of_drawing`] once their texts are read.
pub fn files_of(source: &str) -> Result<FileRefs, FxError> {
    let def = parse_effect(source).map_err(|e| FxError::of(None, e))?;
    let mut refs = FileRefs::default();
    let lang = |e| FxError::of(None, e);
    for p in &def.params {
        if let Some((e, _)) = &p.default {
            collect(e, &mut refs).map_err(lang)?;
        }
    }
    for s in &def.body {
        let (StmtKind::Assign { expr, .. } | StmtKind::Expr(expr)) = &s.kind else {
            continue;
        };
        let mut base = expr;
        while let ExprKind::Pipe { base: b, op } = &base.kind {
            if op.name == "lut"
                && let Some(path) = compile::lut_of(op).map_err(lang)?
            {
                refs.luts.insert(path);
            }
            for a in &op.args {
                collect(&a.value, &mut refs).map_err(lang)?;
            }
            base = b;
        }
        match &base.kind {
            ExprKind::Call(c) if c.name == "draw" => {
                for (k, a) in c.args.iter().enumerate() {
                    match &a.value.kind {
                        ExprKind::Str(text) if k == 0 && a.name.is_none() => {
                            if text.trim_start().starts_with('<') {
                                let map = literal_map(source, a.value.span, text);
                                drawing_refs(text, &map, &mut refs).map_err(lang)?;
                            } else {
                                refs.drawings.insert(text.clone());
                            }
                        }
                        _ => collect(&a.value, &mut refs).map_err(lang)?,
                    }
                }
            }
            _ => collect(base, &mut refs).map_err(lang)?,
        }
    }
    Ok(refs)
}

/// The names a definition uses as layers, operations or functions, with their places in its
/// text (for the error about effects used inside a definition).
pub(crate) fn calls_in(def: &EffectDecl) -> Vec<(String, Span)> {
    fn walk(e: &Expr, out: &mut Vec<(String, Span)>) {
        match &e.kind {
            ExprKind::Call(c) => {
                out.push((c.name.clone(), c.span));
                for a in &c.args {
                    walk(&a.value, out);
                }
            }
            ExprKind::Pipe { base, op } => {
                match &base.kind {
                    // A layer written as a bare name.
                    ExprKind::Ident(name) => out.push((name.clone(), base.span)),
                    _ => walk(base, out),
                }
                out.push((op.name.clone(), op.span));
                for a in &op.args {
                    walk(&a.value, out);
                }
            }
            ExprKind::List(items) => {
                for x in items {
                    walk(x, out);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                walk(lhs, out);
                walk(rhs, out);
            }
            ExprKind::Neg(x) | ExprKind::Not(x) => walk(x, out),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for p in &def.params {
        if let Some((e, _)) = &p.default {
            walk(e, &mut out);
        }
    }
    for s in &def.body {
        match &s.kind {
            StmtKind::Assign { expr, .. } => walk(expr, &mut out),
            StmtKind::Expr(e) => match &e.kind {
                ExprKind::Ident(name) => out.push((name.clone(), e.span)),
                _ => walk(e, &mut out),
            },
            StmtKind::Effect(_) => {}
        }
    }
    out
}

/// [`files_of_drawing`] for a drawing written inline in a script: places by `map`.
pub(crate) fn files_of_inline(
    svg: &str,
    map: &TextMap,
) -> Result<FileRefs, crate::error::LangError> {
    let mut refs = FileRefs::default();
    drawing_refs(svg, map, &mut refs)?;
    Ok(refs)
}

/// The images and fonts that the text of a drawing names. `file`: where the text comes from, for
/// errors.
pub fn files_of_drawing(svg: &str, file: Option<&str>) -> Result<FileRefs, FxError> {
    let mut refs = FileRefs::default();
    let map = TextMap::plain(svg, Span::new(1, 1));
    drawing_refs(svg, &map, &mut refs).map_err(|e| FxError::of(file, e))?;
    Ok(refs)
}

fn drawing_refs(
    text: &str,
    map: &TextMap,
    refs: &mut FileRefs,
) -> Result<(), crate::error::LangError> {
    fn walk(
        pieces: &[template::Piece],
        refs: &mut FileRefs,
    ) -> Result<(), crate::error::LangError> {
        for p in pieces {
            match p {
                template::Piece::Put { expr, .. } => collect(expr, refs)?,
                template::Piece::For { list, body, .. } => {
                    collect(list, refs)?;
                    walk(body, refs)?;
                }
                template::Piece::If {
                    cond, then, other, ..
                } => {
                    collect(cond, refs)?;
                    walk(then, refs)?;
                    walk(other, refs)?;
                }
                template::Piece::Text { .. } | template::Piece::Brace { .. } => {}
            }
        }
        Ok(())
    }
    walk(&template::parse(text, map)?, refs)
}

/// The kinds of values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Number,
    Text,
    Bool,
    List,
    Image,
    Font,
}

/// A parameter of an effect.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    /// The default as written; `None`: the argument is required.
    pub default: Option<String>,
    /// The kind of the default, when it is known without computing it. An argument must be of the
    /// same kind.
    pub kind: Option<Kind>,
}

/// The project's frame and the length of what the effect is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stage {
    pub width: u32,
    pub height: u32,
    pub fps: Rate,
    pub frames: i64,
}

/// Measures text the way the renderer draws it.
pub trait TextMeasure {
    /// The width of one line of text at the font size `size`, in the units of `size`. `weight` is
    /// that of the bundled font (400 regular .. 700 bold); a font file has its own.
    fn width(
        &self,
        text: &str,
        size: f64,
        weight: u16,
        font: Option<&FontFile>,
    ) -> Result<f64, String>;
}

/// A compiled, checked definition. Cheap to clone and shared by threads.
#[derive(Debug, Clone)]
pub struct Effect(Arc<Inner>);

impl Effect {
    /// Compiles `effect name(params) { … }`. The texts of its drawing files and its images, fonts
    /// and LUTs come from `files`, by the paths the definition gives (see [`files_of`]).
    pub fn compile(source: &str, files: &Files) -> Result<Effect, FxError> {
        if source.len() > MAX_SOURCE {
            return Err(FxError::new(
                Place::default(),
                format!(
                    "the definition is {} bytes; the limit is {MAX_SOURCE}",
                    source.len()
                ),
            ));
        }
        let def = parse_effect(source).map_err(|e| FxError::of(None, e))?;
        let mut c = Compiler::new(source, files, None);
        match c.effect(&def) {
            Ok(inner) => Ok(Effect(Arc::new(inner))),
            Err(f) => Err(error(c.file_names(), f)),
        }
    }

    /// The effect of one layer behind `draw(…)` in a script. `svg` is the text of the drawing,
    /// `file` the path it was read from, `names` the names of the arguments given. Places in
    /// errors are places in `svg` (in `file` when given).
    pub fn drawing(
        svg: &str,
        file: Option<&str>,
        names: &[&str],
        files: &Files,
    ) -> Result<Effect, FxError> {
        Effect::drawing_mapped(svg, None, file, names, files)
    }

    /// [`Effect::drawing`] with places given by `map` (an inline drawing: places in the script).
    pub(crate) fn drawing_mapped(
        svg: &str,
        map: Option<TextMap>,
        file: Option<&str>,
        names: &[&str],
        files: &Files,
    ) -> Result<Effect, FxError> {
        if svg.len() > MAX_SOURCE {
            return Err(FxError::new(
                Place {
                    file: file.map(String::from),
                    span: Span::new(1, 1),
                },
                format!(
                    "the drawing is {} bytes; the limit is {MAX_SOURCE}",
                    svg.len()
                ),
            ));
        }
        let mut c = Compiler::new(svg, files, file);
        match c.drawing(svg, map, file, names) {
            Ok(inner) => Ok(Effect(Arc::new(inner))),
            Err(f) => Err(error(c.file_names(), f)),
        }
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    pub fn params(&self) -> &[Param] {
        &self.0.params
    }

    /// Whether a layer shows the clip's picture.
    pub fn uses_picture(&self) -> bool {
        self.0.uses_picture
    }

    /// Checks the arguments (missing, unknown, of another kind) and computes the defaults of the
    /// others.
    pub fn bind(&self, args: &BTreeMap<String, FxValue>, stage: Stage) -> Result<Bound, FxError> {
        let fx = &self.0;
        let call = |arg: Option<&str>, msg: String| FxError {
            place: Place::default(),
            message: msg,
            arg: arg.map(String::from),
        };
        for name in args.keys() {
            if !fx.params.iter().any(|p| &p.name == name) {
                let names: Vec<&str> = fx.params.iter().map(|p| p.name.as_str()).collect();
                return Err(call(
                    Some(name),
                    format!(
                        "{} has no parameter '{name}'{}{}",
                        fx.name,
                        compile::hint(name, names.iter().copied()),
                        if names.is_empty() {
                            String::new()
                        } else {
                            format!("; it takes {}", names.join(", "))
                        }
                    ),
                ));
            }
        }
        let missing: Vec<&str> = fx
            .params
            .iter()
            .zip(&fx.defaults)
            .filter(|(p, d)| d.is_none() && !args.contains_key(&p.name))
            .map(|(p, _)| p.name.as_str())
            .collect();
        if !missing.is_empty() {
            return Err(call(
                None,
                format!(
                    "{} needs {} {}",
                    fx.name,
                    if missing.len() == 1 {
                        "the argument"
                    } else {
                        "the arguments"
                    },
                    missing.join(", ")
                ),
            ));
        }
        let mut cx = context(fx, stage, Time::ZERO, None);
        for (i, p) in fx.params.iter().enumerate() {
            let v = match (args.get(&p.name), &fx.defaults[i]) {
                (Some(given), _) => {
                    let v = V::from_fx(given)
                        .map_err(|m| call(Some(&p.name), format!("{}: {m}", p.name)))?;
                    if let Some(kind) = fx.kinds[i]
                        && v.kind() != kind
                    {
                        return Err(call(
                            Some(&p.name),
                            format!(
                                "{} takes {}, got {}",
                                p.name,
                                value::a(kind),
                                value::a(v.kind())
                            ),
                        ));
                    }
                    v
                }
                (None, Some(default)) => cx.eval(default).map_err(|f| error(&fx.files, f))?,
                (None, None) => {
                    return Err(call(
                        None,
                        format!("{} needs the argument {}", fx.name, p.name),
                    ));
                }
            };
            cx.slots[i] = v;
        }
        let values: Arc<[V]> = cx.slots[..fx.params.len()].to_vec().into();
        Ok(Bound {
            effect: self.clone(),
            stage,
            values,
        })
    }
}

/// What a frame at `at` is computed with.
fn context<'a>(fx: &Inner, stage: Stage, at: Time, text: Option<&'a dyn TextMeasure>) -> Cx<'a> {
    let fps = stage.fps;
    let frames = stage.frames.max(0);
    let last = fps.frames_to_time((frames - 1).max(0));
    // One flick of slack: frame times are rounded to the nearest flick.
    let frame = fps
        .time_to_frames_floor(Time(at.0.saturating_add(1)))
        .max(0);
    Cx {
        fps,
        t: at.as_secs_f64(),
        frame: frame as f64,
        p: if last.0 > 0 {
            at.0 as f64 / last.0 as f64
        } else {
            0.0
        },
        dur: fps.frames_to_time(frames).as_secs_f64(),
        w: f64::from(stage.width),
        h: f64::from(stage.height),
        slots: vec![V::Bool(false); fx.slots],
        steps: 0,
        text,
        svg: 0,
    }
}

/// A failure as the public error.
#[allow(clippy::boxed_local)] // failures travel boxed (`R<T>`); this is where they end
fn error(names: &[Option<String>], f: Box<Fail>) -> FxError {
    FxError {
        place: Place {
            file: names.get(f.pos.file as usize).cloned().flatten(),
            span: f.pos.span,
        },
        message: f.msg,
        arg: f.arg,
    }
}

/// An effect with its arguments, ready to compute frames, on several threads if you like.
#[derive(Debug, Clone)]
pub struct Bound {
    effect: Effect,
    stage: Stage,
    values: Arc<[V]>,
}

impl Bound {
    pub fn effect(&self) -> &Effect {
        &self.effect
    }

    /// The picture and font files its frames may use: those its definition and drawing files
    /// were compiled with, and those among its values (defaults and lists included). Each once,
    /// in a fixed order: the definition's first, then the values' in parameter order.
    pub fn files(&self) -> (Vec<ImageFile>, Vec<FontFile>) {
        fn walk(v: &V, images: &mut Vec<ImageFile>, fonts: &mut Vec<FontFile>) {
            match v {
                V::Image(f) if !images.contains(f) => images.push((**f).clone()),
                V::Font(f) if !fonts.contains(f) => fonts.push((**f).clone()),
                V::List(items) => {
                    for x in items.iter() {
                        walk(x, images, fonts);
                    }
                }
                _ => {}
            }
        }
        let (mut images, mut fonts) = (self.effect.0.images.clone(), self.effect.0.fonts.clone());
        for v in self.values.iter() {
            walk(v, &mut images, &mut fonts);
        }
        (images, fonts)
    }

    /// The LUT files its frames may use: those of its definition's `lut()` operations, each once,
    /// in order of first use. Values cannot name LUTs, so they are the same for every binding.
    pub fn luts(&self) -> &[LutFile] {
        &self.effect.0.luts
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// The layers at `at`, bottom first. `at` is the time since the effect's start, on the clock of
    /// the stage. A layer whose opacity is 0 is still there.
    pub fn frame(&self, at: Time, text: &dyn TextMeasure) -> Result<Vec<Layer>, FxError> {
        let fx = &self.effect.0;
        let mut cx = context(fx, self.stage, at, Some(text));
        cx.slots[..self.values.len()].clone_from_slice(&self.values);
        cx.frame(fx).map_err(|f| error(&fx.files, f))
    }
}

/// One layer of a frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub kind: LayerKind,
    /// In the order they apply.
    pub ops: Vec<LayerOp>,
    /// The line of the definition that makes it.
    pub place: Place,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LayerKind {
    /// An input: 0 is the clip's own picture.
    Picture(usize),
    Drawing(Drawn),
    /// The whole frame in one colour (RGBA).
    Fill([u8; 4]),
}

/// An operation on a layer, with its values at this frame.
#[derive(Debug, Clone, PartialEq)]
pub enum LayerOp {
    /// 0 (invisible) .. 1.
    Opacity(f64),
    Grade(Grade),
    Lut(Lut),
}

/// The SVG of a frame, and the files its references stand for.
#[derive(Debug, Clone)]
pub struct Drawn {
    pub svg: String,
    /// Referred to as `image:<fingerprint>` (see [`image_ref`]).
    pub images: Vec<ImageFile>,
    /// Referred to as `font-<fingerprint>-<face>` (see [`font_ref`]).
    pub fonts: Vec<FontFile>,
    map: SourceMap,
}

impl PartialEq for Drawn {
    fn eq(&self, other: &Drawn) -> bool {
        self.svg == other.svg && self.images == other.images && self.fonts == other.fonts
    }
}

/// Where the bytes of a drawn SVG come from.
#[derive(Debug, Clone, Default)]
pub(crate) struct SourceMap {
    /// The template; `None`: the SVG is its own source.
    source: Option<Arc<ir::Source>>,
    /// From which byte of the SVG on, what wrote it.
    segs: Vec<(usize, Seg)>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Seg {
    /// Text of the template, from this byte of it.
    Text(usize),
    /// A `{…}` at this place.
    Put(Span),
}

impl Drawn {
    /// An SVG that is not the result of a template: [`Drawn::locate`] gives places in `svg`.
    pub fn new(svg: String) -> Drawn {
        Drawn {
            svg,
            images: Vec::new(),
            fonts: Vec::new(),
            map: SourceMap::default(),
        }
    }

    /// Where the byte `byte` of `svg` comes from: the text of the template, or the `{…}` that
    /// inserted it.
    pub fn locate(&self, byte: usize) -> Place {
        let Some(source) = &self.map.source else {
            return Place {
                file: None,
                span: TextMap::plain(&self.svg, Span::new(1, 1)).span(&self.svg, byte),
            };
        };
        let i = self.map.segs.partition_point(|s| s.0 <= byte);
        let span = match i.checked_sub(1).map(|i| self.map.segs[i]) {
            Some((start, Seg::Text(from))) => source.map.span(&source.text, from + (byte - start)),
            Some((_, Seg::Put(span))) => span,
            None => source.map.span(&source.text, 0),
        };
        Place {
            file: source.file.clone(),
            span,
        }
    }
}

/// How a drawing refers to a picture file.
pub fn image_ref(file: &ImageFile) -> String {
    format!("image:{}", file.fingerprint)
}

/// How a drawing refers to a face of a font file: `font-<fingerprint>-<face>`, a CSS identifier,
/// so that it works in `font-family` without quotes.
pub fn font_ref(file: &FontFile) -> String {
    format!("font-{}-{}", file.fingerprint, file.face)
}
