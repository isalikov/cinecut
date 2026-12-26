//! Drawings and effects in scripts: `draw()`, `effect` definitions, `clip | name(…)`,
//! `name(…, dur=)`, `import()`, `image()` and `font()`, and the checks at the end of a run.
//!
//! Every path a definition, a pack or a `draw()` names is relative to the file it is written
//! in: a pack's folder, or the project folder for a script. Drawing files named inside a
//! definition count as written in the definition.

use super::{Args, ClipVal, Ev, FUNCTIONS, PIPE_OPS, TextFile, Val};
use crate::ast::{Call, EffectDecl, ExprKind, Span, StmtKind};
use crate::error::LangError;
use crate::fx::{self, Bound, Effect, Files, FxError, Stage};
use cinecut_model::effect::{self, Drawing, DrawingSource, EffectDef, EffectUse, MAX_CLIP_EFFECTS};
use cinecut_model::fx::{FxValue, LutFile};
use cinecut_model::project::{Asset, Clip, Project};
use cinecut_model::text::FaceChoice;
use cinecut_model::time::Time;
use std::collections::BTreeMap;

/// What the evaluator keeps about drawings and effects during a run.
#[derive(Default)]
pub(super) struct State {
    /// Compiled definitions by name.
    compiled: BTreeMap<String, Effect>,
    /// Where the definitions of this run were written.
    origins: BTreeMap<String, Origin>,
    /// The call that made each drawn asset of this run, and the drawing compiled with places in
    /// the script.
    drawn_at: BTreeMap<String, (Span, Option<Effect>)>,
    /// The calls that put effects on clips in this run.
    used_at: Vec<(EffectUse, Span)>,
}

/// Where a definition of this run was written.
#[derive(Debug, Clone)]
struct Origin {
    /// Where errors about it point in the script: its `effect` statement or the `import()`.
    report: Span,
    /// The pack it came from, as `import()` names it; `None`: the script.
    pack: Option<String>,
    /// Where its text starts in the script or the pack.
    start: Span,
}

/// A place in a definition's own text as a place in the text it was written in.
fn shift(start: Span, at: Span) -> Span {
    if at.line <= 1 {
        Span::new(start.line, start.col + at.col.saturating_sub(1))
    } else {
        Span::new(start.line + at.line - 1, at.col)
    }
}

/// `path` relative to the folder `dir` (`None`: the project folder, which the host resolves).
fn join(dir: Option<&str>, path: &str) -> String {
    match dir {
        Some(d) if !std::path::Path::new(path).is_absolute() => std::path::Path::new(d)
            .join(path)
            .to_string_lossy()
            .into_owned(),
        _ => path.to_string(),
    }
}

/// The folder of `path`, if it has one.
fn folder(path: &str) -> Option<String> {
    std::path::Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.is_empty())
}

/// A stored definition, compiled.
fn compile_def(def: &EffectDef) -> Result<Effect, FxError> {
    let files = Files {
        drawings: &def.drawings,
        images: &def.images,
        fonts: &def.fonts,
        luts: &def.luts,
    };
    Effect::compile(&def.source, &files)
}

/// Frames `0`, the middle one and the last one of `frames`.
fn sample(frames: i64) -> Vec<i64> {
    let mut ks = vec![0, frames / 2, frames - 1];
    ks.dedup();
    ks
}

impl Ev<'_> {
    pub(super) fn is_effect(&self, name: &str) -> bool {
        self.p.effects.contains_key(name)
    }

    /// The definition `name`, compiled (once per run).
    fn effect(&mut self, name: &str, span: Span) -> Result<Effect, LangError> {
        if let Some(e) = self.fx.compiled.get(name) {
            return Ok(e.clone());
        }
        let def = self
            .p
            .effects
            .get(name)
            .ok_or_else(|| LangError::new(span, format!("there is no effect '{name}'")))?;
        let e = compile_def(def).map_err(|e| {
            LangError::new(
                span,
                format!("the stored effect {name} does not compile: {e}"),
            )
        })?;
        self.fx.compiled.insert(name.to_string(), e.clone());
        Ok(e)
    }

    fn stage(&self, frames: i64) -> Stage {
        Stage {
            width: self.p.settings.width,
            height: self.p.settings.height,
            fps: self.p.settings.fps,
            frames,
        }
    }

    // ---- definitions ----

    /// An `effect` statement of the script.
    pub(super) fn define(&mut self, d: &EffectDecl, span: Span) -> Result<(), LangError> {
        let origin = Origin {
            report: span,
            pack: None,
            start: span,
        };
        self.define_from(d, origin, None)
    }

    /// A definition of the script or of a pack; paths in it are relative to `dir`.
    fn define_from(
        &mut self,
        d: &EffectDecl,
        o: Origin,
        dir: Option<&str>,
    ) -> Result<(), LangError> {
        let name = &d.name;
        if FUNCTIONS.contains(&name.as_str()) || PIPE_OPS.contains(&name.as_str()) {
            return Err(self.file_place(
                &o,
                d.name_span,
                format!("'{name}' is a function or an operation of Cine-Pipe; give the effect another name"),
            ));
        }
        if fx::is_reserved(name) {
            return Err(self.file_place(
                &o,
                d.name_span,
                format!("'{name}' is a word, a name or a function of the language of effects; give the effect another name"),
            ));
        }
        for (n, sp) in fx::calls_in(d) {
            if n == *name || self.is_effect(&n) {
                return Err(self.file_place(
                    &o,
                    sp,
                    format!(
                        "'{n}' is an effect: a definition cannot use effects, also not itself; combine them on the clip: clip | {name}() | {n}()"
                    ),
                ));
            }
        }
        let mut refs = fx::files_of(&d.source).map_err(|e| self.def_error(&o, &e))?;
        let mut def = EffectDef::new(d.source.clone());
        let report = o.report;
        let file_error = |m: String| LangError::new(report, format!("effect {name}: {m}"));
        for path in std::mem::take(&mut refs.drawings) {
            let text =
                (self.host.read_text(&join(dir, &path), TextFile::Drawing)).map_err(file_error)?;
            let inner =
                fx::files_of_drawing(&text, Some(&path)).map_err(|e| self.def_error(&o, &e))?;
            refs.images.extend(inner.images);
            refs.fonts.extend(inner.fonts);
            def.drawings.insert(path, text);
        }
        for path in &refs.images {
            let f = (self.host.read_image(&join(dir, path))).map_err(file_error)?;
            def.images.insert(path.clone(), f);
        }
        for (key, r) in &refs.fonts {
            let f =
                (self.host.read_font(&join(dir, &r.path), r.face.as_ref())).map_err(file_error)?;
            def.fonts.insert(key.clone(), f);
        }
        for path in &refs.luts {
            let (p, fingerprint) = (self.host.read_lut(&join(dir, path))).map_err(file_error)?;
            def.luts.insert(
                path.clone(),
                LutFile {
                    path: p,
                    fingerprint,
                },
            );
        }
        let compiled = compile_def(&def).map_err(|e| self.def_error(&o, &e))?;
        self.p.effects.insert(name.clone(), def);
        self.fx.compiled.insert(name.clone(), compiled);
        self.fx.origins.insert(name.clone(), o);
        Ok(())
    }

    /// An error at `at` in a definition's own text.
    fn def_place(&self, o: &Origin, at: Span, msg: String) -> LangError {
        self.file_place(o, shift(o.start, at), msg)
    }

    /// An error at `at` in the text the definition was written in (the script or the pack).
    fn file_place(&self, o: &Origin, at: Span, msg: String) -> LangError {
        match &o.pack {
            None => LangError::new(at, msg),
            Some(pack) => LangError::new(o.report, format!("{pack} line {at}: {msg}")),
        }
    }

    /// An error of compiling a definition.
    fn def_error(&self, o: &Origin, e: &FxError) -> LangError {
        if e.place.file.is_some() {
            return LangError::new(o.report, e.to_string());
        }
        if e.place.span.line == 0 {
            return LangError::new(o.report, e.message.clone());
        }
        self.def_place(o, e.place.span, e.message.clone())
    }

    /// The place and reason of an error inside the effect `name` (or a drawing), as text.
    fn inner(&self, name: Option<&str>, e: &FxError) -> String {
        if e.place.span.line == 0 || e.place.file.is_some() {
            return if e.place.span.line == 0 {
                e.message.clone()
            } else {
                e.to_string()
            };
        }
        match name.map(|n| (n, self.fx.origins.get(n))) {
            Some((_, Some(o))) => match &o.pack {
                None => format!("line {}: {}", shift(o.start, e.place.span), e.message),
                Some(pack) => format!(
                    "{pack} line {}: {}",
                    shift(o.start, e.place.span),
                    e.message
                ),
            },
            Some((n, None)) => format!("effect {n} line {}: {}", e.place.span, e.message),
            None => e.to_string(),
        }
    }

    /// `import("packs/news.cine")`: the effect definitions of a pack.
    pub(super) fn import(&mut self, a: Args) -> Result<Val, LangError> {
        a.check(1, &["file"])?;
        let (v, sp) = a.req(0, "file")?;
        let path = self.to_str(&v, sp, "pack file")?.to_string();
        let text =
            (self.host.read_text(&path, TextFile::Pack)).map_err(|m| LangError::new(sp, m))?;
        let program = crate::parser::parse(&text).map_err(|e| {
            LangError::new(a.span, format!("{path} line {}: {}", e.span, e.message))
        })?;
        let dir = folder(&path);
        for stmt in &program.stmts {
            match &stmt.kind {
                StmtKind::Effect(d) => {
                    let o = Origin {
                        report: a.span,
                        pack: Some(path.clone()),
                        start: stmt.span,
                    };
                    self.define_from(d, o, dir.as_deref())?;
                }
                StmtKind::Expr(e) if matches!(&e.kind, ExprKind::Call(c) if c.name == "import") => {
                    return Err(LangError::new(
                        a.span,
                        format!(
                            "{path} line {}: imports do not nest: import the other pack from the script",
                            stmt.span
                        ),
                    ));
                }
                _ => {
                    return Err(LangError::new(
                        a.span,
                        format!(
                            "{path} line {}: a pack holds effect definitions and comments, nothing else",
                            stmt.span
                        ),
                    ));
                }
            }
        }
        Ok(Val::Unit)
    }

    // ---- values ----

    /// A script value given to a drawing or an effect.
    fn fx_value(&self, v: &Val, sp: Span, what: &str) -> Result<FxValue, LangError> {
        let out = match v {
            Val::Time(t) => FxValue::Time(*t),
            Val::Num(n, _) => FxValue::Number(*n),
            Val::Str(s) => FxValue::Text(s.clone()),
            Val::Bool(b) => FxValue::Bool(*b),
            Val::List(items) => FxValue::List(
                (items.iter())
                    .map(|x| self.fx_value(x, sp, what))
                    .collect::<Result<_, _>>()?,
            ),
            Val::Image(f) => FxValue::Image((**f).clone()),
            Val::Font(f) => FxValue::Font((**f).clone()),
            other => {
                return Err(LangError::new(
                    sp,
                    format!(
                        "{what} takes numbers, times, texts, booleans, lists, image(\"…\") and font(\"…\"), got a {}",
                        other.kind()
                    ),
                ));
            }
        };
        match effect::bad_value(&out) {
            Some(m) => Err(LangError::new(sp, format!("{what}: {m}"))),
            None => Ok(out),
        }
    }

    /// `image("logo.png")`: a picture file as a value for a drawing or an effect.
    pub(super) fn image(&mut self, a: Args) -> Result<Val, LangError> {
        a.check(1, &["file"])?;
        let (v, sp) = a.req(0, "file")?;
        let path = self.to_str(&v, sp, "image file")?.to_string();
        let f = (self.host.read_image(&path)).map_err(|m| LangError::new(sp, m))?;
        Ok(Val::Image(Box::new(f)))
    }

    /// `font("fonts/My.ttc", face="Medium")`: a face of a font file as a value.
    pub(super) fn font(&mut self, a: Args) -> Result<Val, LangError> {
        a.check(1, &["file", "face"])?;
        let (v, sp) = a.req(0, "file")?;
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
        let f = (self.host.read_font(&path, face.as_ref())).map_err(|m| LangError::new(sp, m))?;
        Ok(Val::Font(Box::new(f)))
    }

    /// The values given to the effect `e`: by position in the order of its parameters, or by
    /// name; `skip` are names that are not values (`dur`). With the place of each.
    #[allow(clippy::type_complexity)]
    fn effect_args(
        &self,
        e: &Effect,
        a: &Args,
        skip: &[&str],
    ) -> Result<(BTreeMap<String, FxValue>, BTreeMap<String, Span>), LangError> {
        let params = e.params();
        let mut args = BTreeMap::new();
        let mut spans = BTreeMap::new();
        if let Some((_, sp)) = a.pos.get(params.len()) {
            let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
            return Err(LangError::new(
                *sp,
                format!(
                    "{}() takes at most {} positional argument(s): {}",
                    e.name(),
                    params.len(),
                    names.join(", ")
                ),
            ));
        }
        for ((v, sp), p) in a.pos.iter().zip(params) {
            args.insert(p.name.clone(), self.fx_value(v, *sp, &p.name)?);
            spans.insert(p.name.clone(), *sp);
        }
        for (k, v, sp) in &a.kw {
            if skip.contains(&k.as_str()) {
                continue;
            }
            if args.contains_key(k) {
                return Err(LangError::new(
                    *sp,
                    format!("{}(): '{k}' is given twice", e.name()),
                ));
            }
            args.insert(k.clone(), self.fx_value(v, *sp, k)?);
            spans.insert(k.clone(), *sp);
        }
        Ok((args, spans))
    }

    /// An error of binding values: at the value it is about, else at the call.
    fn bind_error(
        &self,
        who: &str,
        name: Option<&str>,
        e: &FxError,
        spans: &BTreeMap<String, Span>,
        call: Span,
    ) -> LangError {
        // An error about a value is told at the value, without a place inside the definition.
        match e
            .arg
            .as_ref()
            .map(|a| spans.get(a).copied().unwrap_or(call))
        {
            Some(at) => LangError::new(at, format!("{who}: {}", e.message)),
            None => LangError::new(call, format!("{who}: {}", self.inner(name, e))),
        }
    }

    /// `dur=` of a drawn clip: required, at least one frame.
    fn length(&self, a: &Args, call: Span, who: &str) -> Result<Time, LangError> {
        let Some((v, sp)) = a.kw("dur") else {
            return Err(LangError::new(
                call,
                format!("{who}() needs dur=, the length of the clip, e.g. dur=3s"),
            ));
        };
        let dur = self.to_time(&v, sp, "dur (e.g. 3s)")?;
        if dur <= Time::ZERO || self.fps().time_to_frames_round(dur) < 1 {
            return Err(LangError::new(sp, "dur= must be at least one frame"));
        }
        Ok(dur)
    }

    /// A clip over a drawn asset; an existing asset with the same drawing and length is used
    /// again, so evaluating a script twice changes nothing.
    fn drawn_clip(
        &mut self,
        drawing: Drawing,
        dur: Time,
        span: Span,
        compiled: Option<Effect>,
    ) -> Val {
        let made = Asset::drawn("", drawing, dur, &self.p.settings);
        let same = (self.p.assets.iter()).find(|(_, a)| {
            a.is_drawn()
                && a.fingerprint == made.fingerprint
                && a.drawing == made.drawing
                && a.media.duration == dur
        });
        let id = match same {
            Some((id, _)) => id.clone(),
            None => {
                let id = loop {
                    let id = self.p.next_drawing_id();
                    if !self.taken(&id) {
                        break id;
                    }
                };
                let mut a = made;
                a.id = id.clone();
                self.p.assets.insert(id.clone(), a);
                id
            }
        };
        self.fx.drawn_at.insert(id.clone(), (span, compiled));
        Val::Clip(ClipVal {
            id: None,
            clip: Clip::new("", id, Time::ZERO, dur),
        })
    }

    // ---- drawings ----

    /// `draw(svg or "file.svg", dur=, name=value…)`: a clip without sound over a new drawing.
    pub(super) fn draw(&mut self, call: &Call, a: Args) -> Result<Val, LangError> {
        const FORM: &str = "draw(\"card.svg\", dur=3s, title=\"Day two\")";
        if let Some((_, sp)) = a.pos.get(1) {
            return Err(LangError::new(
                *sp,
                format!("draw() takes the drawing first and then named values: {FORM}"),
            ));
        }
        let Some((v, sp)) = a.pos.first().cloned() else {
            return Err(LangError::new(
                call.span,
                format!(
                    "draw() needs the drawing: inline SVG that starts with '<', or the path of an SVG file: {FORM}"
                ),
            ));
        };
        let given = self.to_str(&v, sp, "the drawing")?.to_string();
        let dur = self.length(&a, call.span, "draw")?;
        let (text, file, map) = if given.trim_start().starts_with('<') {
            // Written in the script: places in errors are places in the script.
            let map = match call.args.first().map(|x| &x.value) {
                Some(e) if matches!(e.kind, ExprKind::Str(_)) && !self.src.is_empty() => {
                    Some(fx::literal_map(self.src, e.span, &given))
                }
                _ => None,
            };
            (given, None, map)
        } else {
            let text = (self.host.read_text(&given, TextFile::Drawing))
                .map_err(|m| LangError::new(sp, m))?;
            (text, Some(given), None)
        };
        let refs = match (&map, &file) {
            (Some(m), _) => fx::files_of_inline(&text, m)?,
            _ => fx::files_of_drawing(&text, file.as_deref())
                .map_err(|e| LangError::new(sp, e.to_string()))?,
        };
        // A file named in a drawing written in the script: the place of its name there.
        let at = |path: &str| match &map {
            Some(m) => (text.find(&format!("\"{path}\""))).map_or(sp, |i| m.span(&text, i + 1)),
            None => sp,
        };
        let mut images = BTreeMap::new();
        for path in &refs.images {
            let f = (self.host.read_image(path)).map_err(|m| LangError::new(at(path), m))?;
            images.insert(path.clone(), f);
        }
        let mut fonts = BTreeMap::new();
        for (key, r) in &refs.fonts {
            let f = (self.host.read_font(&r.path, r.face.as_ref()))
                .map_err(|m| LangError::new(at(&r.path), m))?;
            fonts.insert(key.clone(), f);
        }
        let mut args = BTreeMap::new();
        let mut spans = BTreeMap::new();
        for (k, v, ksp) in a.kw.iter().filter(|(k, _, _)| k != "dur") {
            args.insert(k.clone(), self.fx_value(v, *ksp, k)?);
            spans.insert(k.clone(), *ksp);
        }
        let names: Vec<&str> = args.keys().map(String::as_str).collect();
        let none = BTreeMap::new();
        let luts = BTreeMap::new();
        let files = Files {
            drawings: &none,
            images: &images,
            fonts: &fonts,
            luts: &luts,
        };
        let inline = map.is_some();
        let compiled = Effect::drawing_mapped(&text, map, file.as_deref(), &names, &files)
            .map_err(|e| match &e.arg {
                Some(_) => self.bind_error("draw()", None, &e, &spans, call.span),
                None if inline && e.place.span.line > 0 => {
                    LangError::new(e.place.span, e.message.clone())
                }
                None => LangError::new(sp, e.to_string()),
            })?;
        let frames = self.fps().time_to_frames_round(dur);
        compiled
            .bind(&args, self.stage(frames))
            .map_err(|e| self.bind_error("draw()", None, &e, &spans, call.span))?;
        let drawing = Drawing {
            source: DrawingSource::Svg {
                text,
                file,
                images,
                fonts,
            },
            args,
        };
        Ok(self.drawn_clip(drawing, dur, call.span, Some(compiled)))
    }

    /// `name(args, dur=)`: a drawn clip from an effect that shows no picture.
    pub(super) fn effect_clip(&mut self, call: &Call, a: Args) -> Result<Val, LangError> {
        let name = &call.name;
        let e = self.effect(name, call.span)?;
        if e.uses_picture() {
            return Err(LangError::new(
                call.span,
                format!("effect {name} treats a picture: put it on a clip, clip | {name}(…)"),
            ));
        }
        let dur = self.length(&a, call.span, name)?;
        let (args, spans) = self.effect_args(&e, &a, &["dur"])?;
        let frames = self.fps().time_to_frames_round(dur);
        e.bind(&args, self.stage(frames)).map_err(|err| {
            self.bind_error(&format!("{name}()"), Some(name), &err, &spans, call.span)
        })?;
        let drawing = Drawing {
            source: DrawingSource::Effect { name: name.clone() },
            args,
        };
        Ok(self.drawn_clip(drawing, dur, call.span, None))
    }

    // ---- effects on clips ----

    /// `clip | name(args)`: an effect on the clip.
    pub(super) fn use_effect(
        &mut self,
        op: &Call,
        cv: Option<ClipVal>,
        rest: &Args,
    ) -> Result<Val, LangError> {
        let name = &op.name;
        let e = self.effect(name, op.span)?;
        if !e.uses_picture() {
            return Err(LangError::new(
                op.span,
                format!(
                    "effect {name} draws without a picture: use it as a clip of its own, {name}(…, dur=3s)"
                ),
            ));
        }
        let mut c = cv.ok_or_else(|| LangError::new(op.span, format!("{name} needs a clip")))?;
        if let Some(a) = self.p.assets.get(&c.clip.asset)
            && a.media.video.is_none()
        {
            return Err(LangError::new(
                op.span,
                format!(
                    "effect {name} treats a picture, and '{}' is sound only: put it on a clip with a picture",
                    c.clip.asset
                ),
            ));
        }
        if c.clip.fx.len() >= MAX_CLIP_EFFECTS {
            return Err(LangError::new(
                op.span,
                format!("a clip takes at most {MAX_CLIP_EFFECTS} effects"),
            ));
        }
        let (args, spans) = self.effect_args(&e, rest, &[])?;
        let frames = c.clip.frames(self.fps()).max(1);
        e.bind(&args, self.stage(frames)).map_err(|err| {
            self.bind_error(&format!("{name}()"), Some(name), &err, &spans, op.span)
        })?;
        let u = EffectUse::new(name.clone(), args);
        self.fx.used_at.push((u.clone(), op.span));
        c.clip.fx.push(u);
        c.id = None;
        Ok(Val::Clip(c))
    }

    /// `clip | remove_effects()` takes every effect off, `remove_effects("name")` one of them.
    pub(super) fn remove_effects(
        &mut self,
        op: &Call,
        cv: Option<ClipVal>,
        rest: &Args,
    ) -> Result<Val, LangError> {
        rest.check(1, &["name"])?;
        let mut c = cv.ok_or_else(|| LangError::new(op.span, "remove_effects needs a clip"))?;
        match rest.get(0, "name") {
            None => c.clip.fx.clear(),
            Some((v, sp)) => {
                let n = self.to_str(&v, sp, "effect name")?.to_string();
                if !c.clip.fx.iter().any(|u| u.effect == n) {
                    let on: Vec<&str> = c.clip.fx.iter().map(|u| u.effect.as_str()).collect();
                    return Err(LangError::new(
                        sp,
                        if on.is_empty() {
                            format!("the clip has no effects, so none named '{n}'")
                        } else {
                            format!("the clip has no effect '{n}'; it has {}", on.join(", "))
                        },
                    ));
                }
                c.clip.fx.retain(|u| u.effect != n);
            }
        }
        c.id = None;
        Ok(Val::Clip(c))
    }

    // ---- checks at the end of a run ----

    /// Binds and checks (first, middle and last frame) every drawing and every effect on a clip
    /// that is new, or whose definition, values, length or frame changed since `base`. Nothing
    /// to do (and no cost) for a project without drawings and effects.
    pub(super) fn check_effects(&mut self, base: &Project) -> Result<(), LangError> {
        let p = &self.p;
        if p.effects.is_empty()
            && !p.assets.values().any(Asset::is_drawn)
            && !p.clips.values().any(|c| !c.fx.is_empty())
        {
            return Ok(());
        }
        let fps = self.fps();
        let (s, b) = (&p.settings, &base.settings);
        let same_frame = (s.width, s.height, s.fps) == (b.width, b.height, b.fps);
        let same_def = |name: &str| p.effects.get(name) == base.effects.get(name);
        let first = Span::new(1, 1);
        let drawn: Vec<(String, Asset)> = (p.assets.iter())
            .filter(|(id, a)| {
                a.drawing.as_deref().is_some_and(|d| {
                    !(same_frame
                        && base.assets.get(*id) == Some(*a)
                        && d.effect().is_none_or(same_def))
                })
            })
            .map(|(id, a)| (id.clone(), a.clone()))
            .collect();
        let mut uses: Vec<(String, Clip, usize)> = Vec::new();
        for (id, c) in &p.clips {
            for (i, u) in c.fx.iter().enumerate() {
                let same = same_frame
                    && same_def(&u.effect)
                    && base.clips.get(id).is_some_and(|old| {
                        old.fx.get(i) == Some(u) && old.frames(fps) == c.frames(fps)
                    });
                if !same && p.effects.contains_key(&u.effect) {
                    uses.push((id.clone(), c.clone(), i));
                }
            }
        }
        for (id, a) in drawn {
            let Some(d) = a.drawing.as_deref() else {
                continue;
            };
            let made = self.fx.drawn_at.get(&id).cloned();
            let span = (made.as_ref().map(|m| m.0))
                .or_else(|| (d.effect()).and_then(|n| self.fx.origins.get(n).map(|o| o.report)))
                .unwrap_or(first);
            let who = format!("the drawing {id} ({})", d.label());
            // As the drawing is painted: over the whole length of the drawn source.
            let frames = fps.time_to_frames_round(a.media.duration).max(1);
            let stage = self.stage(frames);
            let (bound, name) = match &d.source {
                DrawingSource::Svg {
                    text,
                    file,
                    images,
                    fonts,
                } => {
                    let names: Vec<&str> = d.args.keys().map(String::as_str).collect();
                    let (none, luts) = (BTreeMap::new(), BTreeMap::new());
                    let files = Files {
                        drawings: &none,
                        images,
                        fonts,
                        luts: &luts,
                    };
                    let e = match made.and_then(|m| m.1) {
                        Some(e) => e,
                        None => Effect::drawing(text, file.as_deref(), &names, &files)
                            .map_err(|e| LangError::new(span, format!("{who}: {e}")))?,
                    };
                    let b = (e.bind(&d.args, stage))
                        .map_err(|e| LangError::new(span, format!("{who}: {e}")))?;
                    (b, None)
                }
                DrawingSource::Effect { name } => {
                    let e = self.effect(name, span)?;
                    let b = e.bind(&d.args, stage).map_err(|e| {
                        LangError::new(span, format!("{who}: {}", self.inner(Some(name), &e)))
                    })?;
                    (b, Some(name.clone()))
                }
            };
            self.check_frames(&bound, Time::ZERO, frames, span, &who, name.as_deref())?;
        }
        for (id, c, i) in uses {
            let u = &c.fx[i];
            let span = (self.fx.used_at.iter().rev())
                .find(|(x, _)| x.effect == u.effect && x.args == u.args)
                .map(|(_, s)| *s)
                .or_else(|| self.fx.origins.get(&u.effect).map(|o| o.report))
                .unwrap_or(first);
            let who = format!("{} on clip '{id}'", u.effect);
            let frames = c.frames(fps).max(1);
            let (offset, total) = match u.part {
                Some(part) => (part.offset, fps.time_to_frames_round(part.total).max(1)),
                None => (Time::ZERO, frames),
            };
            let e = self.effect(&u.effect, span)?;
            let bound = e.bind(&u.args, self.stage(total)).map_err(|e| {
                LangError::new(span, format!("{who}: {}", self.inner(Some(&u.effect), &e)))
            })?;
            self.check_frames(&bound, offset, frames, span, &who, Some(&u.effect))?;
        }
        Ok(())
    }

    /// `check_frame` at the first, middle and last of `frames` frames from `offset`.
    fn check_frames(
        &mut self,
        b: &Bound,
        offset: Time,
        frames: i64,
        span: Span,
        who: &str,
        name: Option<&str>,
    ) -> Result<(), LangError> {
        let fps = self.fps();
        for k in sample(frames) {
            let at = offset.saturating_add(fps.frames_to_time(k));
            if let Err(e) = self.host.check_frame(b, at) {
                return Err(LangError::new(
                    span,
                    format!("{who}, frame {k}: {}", self.inner(name, &e)),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_and_paths() {
        assert_eq!(shift(Span::new(5, 3), Span::new(1, 8)), Span::new(5, 10));
        assert_eq!(shift(Span::new(5, 3), Span::new(3, 2)), Span::new(7, 2));
        assert_eq!(join(Some("packs"), "cards/a.svg"), "packs/cards/a.svg");
        assert_eq!(join(None, "cards/a.svg"), "cards/a.svg");
        assert_eq!(join(Some("packs"), "/abs/a.svg"), "/abs/a.svg");
        assert_eq!(folder("packs/news.cine").as_deref(), Some("packs"));
        assert_eq!(folder("news.cine"), None);
        assert_eq!(sample(1), vec![0]);
        assert_eq!(sample(2), vec![0, 1]);
        assert_eq!(sample(75), vec![0, 37, 74]);
    }
}
