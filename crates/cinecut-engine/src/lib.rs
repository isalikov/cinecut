//! cinecut-engine: the single engine API shared by the CLI and the MCP server.
//!
//! An `Engine` owns one project session (transactional history), the filesystem policy, the
//! media backend and the analysis cache. Its operations — `eval`, `inspect`, `watch`, `tx`,
//! `export` — return a `Reply`: compact text for the agent, optional images (actual pixels),
//! and structured JSON. Interfaces only translate arguments and replies.

pub mod cache;
mod duck;
pub mod fs;
pub mod fx;
pub mod fx_lint;
pub mod hearing;
pub mod history;
pub mod host;
mod level;
pub mod lint;
pub mod proxy;
pub mod speech;
pub mod watch;

use cache::Cache;
use cinecut_media::render::{self, Profile, RenderReport};
use cinecut_media::{Backend, CancelToken, Transcriber, VersionCheck, WhisperCpp};
use cinecut_model::project::{Item, PlacedKind, Project};
use cinecut_model::time::Time;
use cinecut_model::validate::{self, Diagnostic, Severity};
use cinecut_model::{Session, plan};
use fs::FsPolicy;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use watch::WatchReq;

/// An image produced for the agent (already encoded).
#[derive(Debug, Clone)]
pub struct ImageOut {
    pub mime: &'static str,
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub ok: bool,
    pub text: String,
    pub images: Vec<ImageOut>,
    pub data: Value,
}

impl Reply {
    pub fn ok(text: impl Into<String>) -> Reply {
        Reply {
            ok: true,
            text: text.into(),
            images: Vec::new(),
            data: Value::Null,
        }
    }

    pub fn err(text: impl Into<String>) -> Reply {
        Reply {
            ok: false,
            text: text.into(),
            images: Vec::new(),
            data: Value::Null,
        }
    }

    pub fn with_data(mut self, data: Value) -> Reply {
        self.data = data;
        self
    }
}

pub struct Config {
    pub fs: FsPolicy,
    pub cache_dir: PathBuf,
    /// Project file to open/create and autosave to after every change.
    pub project: Option<PathBuf>,
    /// Directory relative paths resolve against when no project file is bound.
    pub base_dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EvalOpts {
    #[serde(default = "yes")]
    pub strict: bool,
    /// Render a preview of the new state and attach a contact sheet of it.
    #[serde(default)]
    pub preview: bool,
    /// The script builds the whole edit: it runs on the project with its edit cleared
    /// (`Project::without_edit`), so nothing from earlier runs survives.
    #[serde(default)]
    pub replace: bool,
}

fn yes() -> bool {
    true
}

impl Default for EvalOpts {
    fn default() -> Self {
        EvalOpts {
            strict: true,
            preview: false,
            replace: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InspectReq {
    /// status | assets | asset | timeline | clips | annotations | effects | lint | spec | doctor
    pub q: Option<String>,
    pub id: Option<String>,
    pub tag: Option<String>,
    pub text: Option<String>,
    pub topic: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    /// Source range for `transcript` queries.
    pub from: Option<Value>,
    pub to: Option<Value>,
    /// `transcript` with `from` and `to`: recognise the range several times and say which words
    /// hold up.
    #[serde(default)]
    pub verify: bool,
    /// Run structural/audio analysis for `asset` queries when it is missing.
    #[serde(default)]
    pub analyze: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExportReq {
    /// final | preview | project
    pub kind: Option<String>,
    pub out: Option<String>,
    pub from: Option<Value>,
    pub to: Option<Value>,
}

#[derive(Debug, Clone)]
struct Artifact {
    path: PathBuf,
    content_id: String,
    rev: u64,
    report: Option<RenderReport>,
}

pub struct Engine {
    fs: FsPolicy,
    cache: Cache,
    backend: Option<Backend>,
    backend_err: String,
    session: Session,
    project_path: Option<PathBuf>,
    base_dir: PathBuf,
    preview: Option<Artifact>,
    export: Option<Artifact>,
    transcriber: Option<Arc<dyn Transcriber>>,
    transcriber_err: String,
    /// Size cap of the history kept next to the project file.
    history_cap: u64,
    /// FFmpeg inputs per render run; longer timelines render in parts.
    render_inputs: usize,
    /// Size cap of the preview part cache (`PART_CACHE_BYTES` unless a test lowers it).
    part_cache_bytes: u64,
    /// Room the painted pictures of one part may take at once (`MAX_PAINTED_BYTES` unless a
    /// test lowers it); longer parts are split.
    painted_part_bytes: u64,
    /// Fonts and pictures of drawings and effects, kept between calls.
    shelf: fx::Shelf,
    /// Effect definitions compiled once.
    compiled: fx::Compiled,
    /// Answers of the lint of drawings and effects, kept between calls.
    fx_lint: fx_lint::Answers,
}

const PROJECT_EXTS: &[&str] = &["cinecut", "json"];
/// Sample-peak ceiling of loudness-normalized renders.
pub const PEAK_LIMIT_DB: f64 = -1.0;
/// Inputs per FFmpeg run by default. Every input's video decoder runs about one thread per
/// core (FFmpeg caps automatic decoder threads at 16) plus a few for demuxing and filters, and
/// a macOS process gets at most 4096 threads: measured 15.3 threads per 4K HEVC input on 12
/// cores (3051 threads at 200 inputs), and 4K sources failed with `pthread_create()` at about
/// 170 inputs when sound was decoded in the same run. Half that budget leaves room for the
/// encoder, the filter graph and overlays.
fn default_render_inputs() -> usize {
    let cores = std::thread::available_parallelism()
        .map_or(8, |n| n.get())
        .min(16);
    (2048 / (cores + 4)).clamp(24, plan::MAX_RENDER_INPUTS)
}

/// FFmpeg failures that mean the run was too big for the machine, not that the edit is wrong.
fn out_of_resources(err: &str) -> bool {
    [
        "pthread_create",
        "Resource temporarily unavailable",
        "Cannot allocate memory",
        "Out of memory",
    ]
    .iter()
    .any(|m| err.contains(m))
}

/// Size of the preview part cache (`<cache>/parts`) above which the least recently used parts
/// are removed.
pub const PART_CACHE_BYTES: u64 = 2 << 30;

impl Engine {
    pub fn new(cfg: Config) -> Result<Engine, String> {
        let (backend, backend_err) = match Backend::detect() {
            Ok(b) => (Some(b), String::new()),
            Err(e) => (None, e.to_string()),
        };
        let version = backend
            .as_ref()
            .map(|b| b.caps.version.clone())
            .unwrap_or_default();
        let cache = Cache::new(cfg.cache_dir.clone(), &version);
        let (transcriber, transcriber_err): (Option<Arc<dyn Transcriber>>, String) = match &backend
        {
            Some(b) => match WhisperCpp::from_env(&b.ffmpeg) {
                Ok(w) => (Some(Arc::new(w)), String::new()),
                Err(e) => (None, e),
            },
            None => (None, "needs FFmpeg".into()),
        };
        let mut base_dir = cfg.base_dir.canonicalize().unwrap_or(cfg.base_dir.clone());
        let mut project = Project::new("Untitled");
        let mut project_path = None;
        let mut opened = false;
        if let Some(p) = &cfg.project {
            let path = cfg
                .fs
                .output(&base_dir, &p.to_string_lossy(), PROJECT_EXTS, &[])?;
            if path.is_file() {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read project '{}': {e}", path.display()))?;
                project = Project::from_json(&text)?;
                opened = true;
            } else {
                project.name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or(project.name);
            }
            if let Some(dir) = path.parent() {
                base_dir = dir.to_path_buf();
            }
            project_path = Some(path);
        }
        let mut engine = Engine {
            fs: cfg.fs,
            cache,
            backend,
            backend_err,
            session: {
                let rev = project.saved_rev;
                Session::with_rev(project, rev)
            },
            project_path,
            base_dir,
            preview: None,
            export: None,
            transcriber,
            transcriber_err,
            history_cap: history::HISTORY_MAX_BYTES,
            render_inputs: default_render_inputs(),
            part_cache_bytes: PART_CACHE_BYTES,
            painted_part_bytes: cinecut_media::painted::MAX_PAINTED_BYTES,
            shelf: fx::Shelf::new(),
            compiled: fx::Compiled::default(),
            fx_lint: fx_lint::Answers::default(),
        };
        if opened {
            // `tx status` shows what came back (undo/redo depth, checkpoints).
            let _ = engine.load_history();
        }
        Ok(engine)
    }

    pub fn project(&self) -> &Project {
        self.session.project()
    }

    pub fn rev(&self) -> u64 {
        self.session.rev()
    }

    pub fn backend(&self) -> Option<&Backend> {
        self.backend.as_ref()
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    pub fn fs(&self) -> &FsPolicy {
        &self.fs
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    fn need_backend(&self) -> Result<&Backend, String> {
        self.backend
            .as_ref()
            .ok_or_else(|| format!("media backend unavailable: {}", self.backend_err))
    }

    /// A copy for read-only work on another thread while this engine runs a request. `inspect`
    /// and `watch` of anything but the timeline (`effect:NAME` too) on the copy answer exactly as
    /// this engine would, as long as its project does not change meanwhile — `export`,
    /// `inspect` and `watch` never change it; `eval` and `tx` do. Both may write the shared
    /// cache (atomically). Whatever the copy itself changes is discarded with it. Cheap: the
    /// project and its history are shared snapshots.
    pub fn snapshot(&self) -> Engine {
        Engine {
            fs: self.fs.clone(),
            cache: self.cache.clone(),
            backend: self.backend.clone(),
            backend_err: self.backend_err.clone(),
            session: self.session.clone(),
            project_path: self.project_path.clone(),
            base_dir: self.base_dir.clone(),
            preview: self.preview.clone(),
            export: self.export.clone(),
            transcriber: self.transcriber.clone(),
            transcriber_err: self.transcriber_err.clone(),
            history_cap: self.history_cap,
            render_inputs: self.render_inputs,
            part_cache_bytes: self.part_cache_bytes,
            painted_part_bytes: self.painted_part_bytes,
            shelf: self.shelf.clone(),
            compiled: self.compiled.clone(),
            fx_lint: self.fx_lint.clone(),
        }
    }

    /// Inputs per FFmpeg run before a render is split into parts (tests lower it).
    pub fn set_render_input_limit(&mut self, inputs: usize) {
        self.render_inputs = inputs.max(1);
    }

    /// Size cap of the preview part cache, above which the least recently used parts are
    /// removed (tests lower it).
    pub fn set_part_cache_limit(&mut self, bytes: u64) {
        self.part_cache_bytes = bytes;
    }

    /// Room the painted pictures of one render part may take at once, above which a render is
    /// split into more parts (tests lower it).
    pub fn set_painted_part_limit(&mut self, bytes: u64) {
        self.painted_part_bytes = bytes;
    }

    /// The plans of a render: the whole range and its parts (one part when it fits one run,
    /// and, for the pictures of `painted`, when its painted pictures fit the room for them),
    /// with ducking beds given their volume keys.
    fn plans(
        &self,
        p: &Project,
        range: Option<(i64, i64)>,
        cached: bool,
        limit: usize,
        painted: Option<Profile>,
        cancel: &CancelToken,
    ) -> Result<(plan::RenderPlan, Vec<plan::RenderPlan>), String> {
        let joined = |d: Vec<Diagnostic>| {
            d.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let whole = plan::plan(p, range).map_err(joined)?;
        // Cached renders (previews) are cut into content-defined parts so that unchanged
        // parts keep their plans across edits.
        let room = |pl: &plan::RenderPlan| match painted {
            Some(profile) => {
                cinecut_media::painted::painted_bytes(pl, profile) <= self.painted_part_bytes
            }
            None => true,
        };
        let ranges = if cached {
            plan::cache_parts_within(p, range, limit, &room)
        } else {
            plan::parts_within(p, range, limit, &room)
        }
        .map_err(joined)?;
        let parts = if ranges.len() == 1 {
            vec![whole.clone()]
        } else {
            ranges
                .iter()
                .map(|&r| plan::plan(p, Some(r)))
                .collect::<Result<Vec<_>, _>>()
                .map_err(joined)?
        };
        let (mut whole, mut parts) = (whole, parts);
        let mut all: Vec<&mut plan::RenderPlan> = vec![&mut whole];
        all.extend(parts.iter_mut());
        // Levels first: ducking works on the bed's level.
        self.apply_levels(p, &mut all, cancel)?;
        self.apply_ducking(p, &mut all, cancel)?;
        Ok((whole, parts))
    }

    /// Lint as eval shows it: flashes are judged only by `inspect q=lint` and exports.
    fn lint_now(&mut self, p: &Project) -> Vec<Diagnostic> {
        self.lint_full(p)
    }

    fn saved_json(&self) -> String {
        let mut p = (**self.session.project()).clone();
        p.saved_rev = self.rev();
        p.to_json()
    }

    fn autosave(&self) -> Option<String> {
        let path = self.project_path.as_ref()?;
        match fs::write_atomic(path, self.saved_json().as_bytes()) {
            Ok(()) => None,
            Err(e) => Some(format!("WARN autosave failed: {e}")),
        }
    }

    // ---------------------------------------------------------------- eval

    /// `eval` of a script file (inside the allowed roots), so a long script is not sent
    /// through every call.
    pub fn eval_file(&mut self, path: &str, opts: &EvalOpts, cancel: &CancelToken) -> Reply {
        let file = match self.fs.input(&self.base_dir, path) {
            Ok(f) => f,
            Err(e) => return Reply::err(format!("ERR {e}")),
        };
        match std::fs::metadata(&file) {
            Ok(m) if m.len() > 4 << 20 => {
                return Reply::err(format!("ERR '{path}' is larger than 4 MB"));
            }
            Err(e) => return Reply::err(format!("ERR cannot read '{path}': {e}")),
            _ => {}
        }
        match std::fs::read_to_string(&file) {
            Ok(code) => self.eval(&code, opts, cancel),
            Err(e) => Reply::err(format!("ERR cannot read '{path}': {e}")),
        }
    }

    pub fn eval(&mut self, code: &str, opts: &EvalOpts, cancel: &CancelToken) -> Reply {
        let before = std::sync::Arc::clone(self.session.project());
        let base = if opts.replace {
            self.session.working_copy().without_edit()
        } else {
            self.session.working_copy()
        };
        let outcome = {
            let mut host = host::EngineHost {
                backend: self.backend.as_ref(),
                backend_err: &self.backend_err,
                fs: &self.fs,
                base: &self.base_dir,
                cache: &self.cache,
                cancel,
                transcript_key: self.transcriber.as_ref().map(|t| t.key()),
                shelf: &mut self.shelf,
            };
            cinecut_lang::eval_source(&base, code, &mut host)
        };
        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                return Reply::err(format!(
                    "ERR {e}\nrolled back: rev={} unchanged",
                    self.rev()
                ));
            }
        };
        let diags = self.lint_now(&outcome.project);
        if opts.strict && validate::has_errors(&diags) {
            let mut t = format!(
                "ERR invalid result; rolled back: rev={} unchanged",
                self.rev()
            );
            for d in diags
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .take(8)
            {
                t.push_str(&format!("\n{d}"));
            }
            return Reply::err(t);
        }
        let rev = self.rev();
        self.session.commit(outcome.project);
        self.sync_library(&before);
        let mut text = self.observe(&before, &outcome.notes, &diags);
        if let Some(w) = self.autosave() {
            text.push('\n');
            text.push_str(&w);
        }
        if self.rev() != rev
            && let Some(w) = self.persist_history()
        {
            text.push('\n');
            text.push_str(&w);
        }
        let mut reply = Reply::ok(text);
        if opts.preview && !self.project().main_track().items.is_empty() {
            let w = WatchReq {
                target: "timeline".into(),
                mode: Some("sheet".into()),
                n: Some(8),
                ..Default::default()
            };
            let r = self.watch(&w, cancel);
            reply.text.push_str("\n--- preview\n");
            reply.text.push_str(&r.text);
            reply.images.extend(r.images);
            if r.ok {
                reply.text.push_str(&format!("\n{}", self.sync_line()));
            } else {
                reply.ok = false;
            }
        }
        reply.data = json!({ "rev": self.rev(), "content_id": self.project().content_id() });
        reply
    }

    /// Delta-first observation of the current state relative to `before`.
    fn observe(&self, before: &Project, notes: &[String], diags: &[Diagnostic]) -> String {
        let p = self.project();
        let fps = p.settings.fps;
        let layout = p.layout();
        let count = |f: fn(&PlacedKind) -> bool| layout.iter().filter(|x| f(&x.kind)).count();
        let clips = count(|k| matches!(k, PlacedKind::Clip { .. }));
        let gaps = count(|k| matches!(k, PlacedKind::Gap));
        let dissolves = count(|k| matches!(k, PlacedKind::Transition { .. }));
        let only_dissolves = layout.iter().all(|x| {
            !matches!(x.kind, PlacedKind::Transition { kind, .. } if kind != cinecut_model::project::TransitionKind::Dissolve)
        });
        let total = layout.last().map(|x| x.end()).unwrap_or(0);
        let music = p.audio_layout().len();
        let titles = p.title_layout().len();
        let overlays: String = overlay_counts(p)
            .iter()
            .map(|(track, n)| format!("; {track}: {n} clip{}", if *n == 1 { "" } else { "s" }))
            .collect();
        let mut t = format!(
            "OK rev={} dur={} ({total}f @{fps}fps {}x{}) V1: {clips} clip{}{}{}{overlays}{}{}{}",
            self.rev(),
            fps.frames_to_time(total).clock_short(),
            p.settings.width,
            p.settings.height,
            if clips == 1 { "" } else { "s" },
            if gaps > 0 {
                format!(", {gaps} gap{}", if gaps == 1 { "" } else { "s" })
            } else {
                String::new()
            },
            if dissolves > 0 {
                format!(
                    ", {dissolves} {}{}",
                    if only_dissolves {
                        "dissolve"
                    } else {
                        "transition"
                    },
                    if dissolves == 1 { "" } else { "s" }
                )
            } else {
                String::new()
            },
            if music > 0 {
                format!("; A2: {music} item{}", if music == 1 { "" } else { "s" })
            } else {
                String::new()
            },
            if titles > 0 {
                format!("; T1: {titles} title{}", if titles == 1 { "" } else { "s" })
            } else {
                String::new()
            },
            match &p.subtitles {
                Some(st) => format!("; subtitles: {} cues", st.cues.len()),
                None => String::new(),
            } + &if p.markers.is_empty() {
                String::new()
            } else {
                format!(
                    "; {} marker{}",
                    p.markers.len(),
                    if p.markers.len() == 1 { "" } else { "s" }
                )
            }
        );
        let d = cinecut_model::diff::diff(before, p);
        if d.is_empty() {
            t.push_str("\ndiff: none");
        } else {
            t.push_str(&format!("\ndiff: {}", d.join(" ")));
        }
        if (d.iter().any(|x| x.ends_with("subtitles"))
            || (p.subtitles.is_some() && d.iter().any(|x| x == "~timeline")))
            && let Some(line) = subtitles_line(p)
        {
            t.push_str(&format!("\n{line}"));
        }
        if d.iter().any(|x| x == "~markers")
            && let Some(line) = markers_line(p)
        {
            t.push_str(&format!("\n{line}"));
        }
        for id in d.iter().filter_map(|x| x.strip_prefix('+')) {
            if let Some(a) = p.assets.get(id) {
                t.push_str(&format!("\n  {}", asset_line(a)));
            }
        }
        if d.iter().any(|x| {
            let id = x.trim_start_matches(['+', '~']);
            x == "~timeline"
                || p.clips.contains_key(id)
                || p.titles.contains_key(id)
                || p.sequences.contains_key(id)
        }) {
            let line: Vec<String> = layout
                .iter()
                .take(12)
                .map(|x| match &x.kind {
                    PlacedKind::Clip { clip, speed, .. } => format!(
                        "{}{clip}[{}+{}f{}]",
                        seq_prefix(p, x.index),
                        fps.frames_to_time(x.start).clock_short(),
                        x.frames,
                        if speed.is_one() {
                            String::new()
                        } else {
                            format!(" {speed}")
                        }
                    ),
                    PlacedKind::Gap => format!("gap[{}f]", x.frames),
                    PlacedKind::Transition { kind, .. } => {
                        format!("{}[{}f]", kind.name(), x.frames)
                    }
                })
                .collect();
            if !line.is_empty() {
                t.push_str(&format!(
                    "\nV1: {}{}",
                    line.join(" "),
                    if layout.len() > 12 {
                        format!(" …(+{})", layout.len() - 12)
                    } else {
                        String::new()
                    }
                ));
            }
            for line in overlay_lines(p) {
                t.push_str(&format!("\n{line}"));
            }
            if let Some(a2) = audio_line(p) {
                t.push_str(&format!("\n{a2}"));
            }
            if let Some(t1) = title_line(p) {
                t.push_str(&format!("\n{t1}"));
            }
        }
        for n in notes {
            t.push_str(&format!("\n{n}"));
        }
        t.push_str(&format!("\nlint: {}", validate::summary(diags)));
        for d in diags
            .iter()
            .filter(|d| d.severity != Severity::Info)
            .take(4)
        {
            t.push_str(&format!("\n  {d}"));
        }
        let warn_more = diags
            .iter()
            .filter(|d| d.severity != Severity::Info)
            .count()
            .saturating_sub(4);
        if warn_more > 0 {
            t.push_str(&format!("\n  …{warn_more} more (inspect q=lint)"));
        }
        t.push_str(&format!("\n{}", self.sync_line()));
        t
    }

    fn sync_line(&self) -> String {
        let cid = self.project().content_id();
        let state = |a: &Option<Artifact>| match a {
            None => "none".to_string(),
            Some(a) if a.content_id == cid => format!(
                "fresh ({})",
                a.path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
            Some(a) => format!("stale (rev {})", a.rev),
        };
        format!(
            "preview: {} | export: {}",
            state(&self.preview),
            state(&self.export)
        )
    }

    // ---------------------------------------------------------------- tx

    pub fn tx(&mut self, action: &str, name: Option<&str>, path: Option<&str>) -> Reply {
        let before = std::sync::Arc::clone(self.session.project());
        let res: Result<String, String> = match action {
            "checkpoint" => {
                let n = name.unwrap_or("");
                self.session
                    .checkpoint(n)
                    .map(|_| format!("OK checkpoint '{n}' at rev={}", self.rev()))
            }
            "rollback" => self
                .session
                .rollback(name.unwrap_or(""))
                .map(|r| format!("OK rolled back to '{}' rev={r}", name.unwrap_or(""))),
            "undo" => self.session.undo().map(|r| format!("OK undo rev={r}")),
            "redo" => self.session.redo().map(|r| format!("OK redo rev={r}")),
            "save" => self.save(path),
            "open" => self.open(path),
            "new" => {
                let mut p = Project::new(name.unwrap_or("Untitled"));
                p.settings = self.project().settings.clone();
                self.session.commit(p);
                Ok(format!("OK new project rev={}", self.rev()))
            }
            "status" | "history" => {
                let (u, r) = self.session.depth();
                let cps: Vec<String> = self
                    .session
                    .checkpoints()
                    .into_iter()
                    .map(|(n, r)| format!("{n}@{r}"))
                    .collect();
                let mut t = format!(
                    "rev={} undo={u} redo={r} checkpoints: {}\nproject: {}\n{}\n{}",
                    self.rev(),
                    if cps.is_empty() {
                        "none".into()
                    } else {
                        cps.join(" ")
                    },
                    self.project_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "(unsaved, in memory)".into()),
                    self.history_line(),
                    self.sync_line()
                );
                if let Some(r) = self.export.as_ref().and_then(|a| a.report.as_ref()) {
                    t.push_str(&format!("\nlast export: {}", report_line(r)));
                }
                Ok(t)
            }
            other => Err(format!(
                "unknown tx action '{other}' (checkpoint, rollback, undo, redo, save, open, new, status)"
            )),
        };
        match res {
            Ok(mut t) => {
                let changed = !std::sync::Arc::ptr_eq(&before, self.session.project());
                if changed {
                    self.sync_library(&before);
                }
                if changed && !matches!(action, "save" | "open") {
                    let d = cinecut_model::diff::diff(&before, self.project());
                    if !d.is_empty() {
                        t.push_str(&format!("\ndiff: {}", d.join(" ")));
                    }
                    t.push_str(&format!("\n{}", self.sync_line()));
                    if let Some(w) = self.autosave() {
                        t.push_str(&format!("\n{w}"));
                    }
                }
                // The history changes with every action but status and open (which loads it).
                if !matches!(action, "status" | "history" | "open")
                    && let Some(w) = self.persist_history()
                {
                    t.push_str(&format!("\n{w}"));
                }
                Reply::ok(t).with_data(json!({ "rev": self.rev() }))
            }
            Err(e) => Reply::err(format!("ERR {e}")),
        }
    }

    /// The name this project's annotations carry in the library.
    fn library_key(&self) -> String {
        self.project_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("(unsaved) {}", self.project().name))
    }

    /// Mirror this project's annotations of every asset whose annotations changed since
    /// `before` into the library of that asset's fingerprint (deleted ones are removed).
    fn sync_library(&self, before: &Project) {
        let p = self.project();
        if before.annotations == p.annotations && before.assets == p.assets {
            return;
        }
        let key = self.library_key();
        fn notes_of<'p>(proj: &'p Project, asset: &str) -> Vec<&'p cinecut_model::Annotation> {
            proj.annotations
                .values()
                .filter(|n| n.asset == asset)
                .collect()
        }
        // Drawings are not files: other projects cannot share notes about them.
        for (id, a) in p.assets.iter().filter(|(_, a)| !a.is_drawn()) {
            if notes_of(before, id) == notes_of(p, id) && before.assets.get(id) == Some(a) {
                continue;
            }
            let mut lib = self.cache.notes(&a.fingerprint);
            let old = lib.clone();
            lib.retain(|n| n.project != key);
            lib.extend(notes_of(p, id).into_iter().map(|n| cache::LibraryNote {
                project: key.clone(),
                id: n.id.clone(),
                start: n.start,
                end: n.end,
                text: n.text.clone(),
                tags: n.tags.clone(),
                confidence: n.confidence,
                method: n.method.clone(),
                model: n.model.clone(),
                evidence: n.evidence.clone(),
            }));
            if lib != old {
                // The library is a convenience; a failed write never fails the edit.
                let _ = self.cache.put_notes(&a.fingerprint, &lib);
            }
        }
    }

    fn save(&mut self, path: Option<&str>) -> Result<String, String> {
        let target = match path {
            Some(p) => self.fs.output(&self.base_dir, p, PROJECT_EXTS, &[])?,
            None => self
                .project_path
                .clone()
                .ok_or("no project file bound; pass path=\"name.cinecut\"")?,
        };
        fs::write_atomic(&target, self.saved_json().as_bytes())?;
        if self.project_path.is_none() || path.is_some() {
            self.project_path = Some(target.clone());
        }
        Ok(format!(
            "OK saved {} (rev={}); later changes autosave there",
            target.display(),
            self.rev()
        ))
    }

    fn open(&mut self, path: Option<&str>) -> Result<String, String> {
        let p = path.ok_or("open needs path=\"name.cinecut\"")?;
        let target = self.fs.input(&self.base_dir, p)?;
        let text = std::fs::read_to_string(&target).map_err(|e| e.to_string())?;
        let project = Project::from_json(&text)?;
        let rev = project.saved_rev.max(self.rev() + 1);
        self.session = Session::with_rev(project, rev);
        self.project_path = Some(target.clone());
        if let Some(dir) = target.parent() {
            self.base_dir = dir.to_path_buf();
        }
        self.preview = None;
        self.export = None;
        let restored = self.load_history();
        let opened = Arc::clone(self.session.project());
        let diags = self.lint_now(&opened);
        let mut t = format!(
            "OK opened {} rev={}\n{}\nlint: {}",
            target.display(),
            self.rev(),
            self.summary_line(),
            validate::summary(&diags)
        );
        if let Some(r) = restored {
            t.push_str(&format!("\n{r}"));
        }
        Ok(t)
    }

    fn summary_line(&self) -> String {
        let p = self.project();
        let music = p.audio_layout().len();
        let overlays = p.overlay_layout().len();
        let mut tracks = String::new();
        if overlays > 0 {
            tracks.push_str(&format!(", {overlays} on V2+"));
        }
        if music > 0 {
            tracks.push_str(&format!(", {music} on A2"));
        }
        let loud = p
            .settings
            .loudness
            .map(|l| format!(", loudness target {l} LUFS"))
            .unwrap_or_default();
        let drawn = p.assets.values().filter(|a| a.is_drawn()).count();
        let drawings = match drawn {
            0 => String::new(),
            1 => ", 1 drawing".into(),
            n => format!(", {n} drawings"),
        };
        format!(
            "'{}' {}x{} @{}fps{loud}: {} assets{drawings}, {} clips, {} timeline items ({}){}, {} annotations",
            p.name,
            p.settings.width,
            p.settings.height,
            p.settings.fps,
            p.assets.len() - drawn,
            p.clips.len(),
            p.main_track().items.len(),
            p.duration().clock_short(),
            tracks,
            p.annotations.len()
        )
    }

    // ---------------------------------------------------------------- export

    fn frame_range(
        &self,
        from: &Option<Value>,
        to: &Option<Value>,
    ) -> Result<Option<(i64, i64)>, String> {
        let fps = self.project().settings.fps;
        let total = self.project().total_frames();
        let f = from.as_ref().map(|v| watch::time_arg(v, fps)).transpose()?;
        let t = to.as_ref().map(|v| watch::time_arg(v, fps)).transpose()?;
        Ok(match (f, t) {
            (None, None) => None,
            (a, b) => Some((
                a.map(|x| fps.time_to_frames_floor(x)).unwrap_or(0),
                b.map(|x| fps.time_to_frames_round(x)).unwrap_or(total),
            )),
        })
    }

    pub fn export(&mut self, req: &ExportReq, cancel: &CancelToken) -> Reply {
        let kind = req.kind.as_deref().unwrap_or("final");
        if kind == "project" {
            return match self.save(req.out.as_deref()) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        if kind == "subtitles" {
            return match self.export_subtitles(req) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        if kind == "edl" {
            return match self.export_text(req, "edl", cinecut_model::edl::to_edl(self.project())) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        if kind == "fcpxml" {
            return match self.export_text(
                req,
                "fcpxml",
                cinecut_model::fcpxml::to_fcpxml(self.project()),
            ) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        if kind == "otio" {
            return match self.export_otio(req) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        let profile = match kind {
            "final" => Profile::Final,
            "preview" => Profile::Preview,
            other => {
                return Reply::err(format!(
                    "ERR unknown export kind '{other}' (final, preview, project, subtitles, otio, edl, fcpxml)"
                ));
            }
        };
        let range = match self.frame_range(&req.from, &req.to) {
            Ok(r) => r,
            Err(e) => return Reply::err(format!("ERR {e}")),
        };
        let out = match req.out.as_deref() {
            Some(o) => {
                let protected: Vec<PathBuf> = self
                    .project()
                    .assets
                    .values()
                    .filter(|a| !a.is_drawn())
                    .map(|a| PathBuf::from(&a.path))
                    .collect();
                match self.fs.output(&self.base_dir, o, &["mp4"], &protected) {
                    Ok(p) => p,
                    Err(e) => return Reply::err(format!("ERR {e}")),
                }
            }
            None if profile == Profile::Preview => {
                match self.cache.preview_path(&self.preview_key(range)) {
                    Ok(p) => p,
                    Err(e) => return Reply::err(format!("ERR {e}")),
                }
            }
            None => return Reply::err("ERR export kind=final needs out=\"name.mp4\""),
        };
        // Flashes are judged before an export: a warning does not stop it, a frame that cannot
        // be drawn does, before anything is written.
        let snapshot = Arc::clone(self.session.project());
        let flashing = match self.lint_flashing(&snapshot, range, cancel) {
            Ok(d) => d,
            Err(_) => {
                return Reply::err(format!(
                    "ERR cancelled\n(no file was written to {})",
                    out.display()
                ));
            }
        };
        if validate::has_errors(&flashing) {
            let lines: Vec<String> = (flashing.iter())
                .filter(|d| d.severity == Severity::Error)
                .take(6)
                .map(|d| d.to_string())
                .collect();
            return Reply::err(format!(
                "ERR timeline has errors:\n{}\n(no file was written to {})",
                lines.join("\n"),
                out.display()
            ));
        }
        match self.render_to(profile, range, &out, cancel) {
            Ok(report) => {
                let mut text = format!("OK {}\n{}", report_line(&report), self.sync_line());
                for d in flashing {
                    text.push_str(&format!("\n{d}"));
                }
                let data = serde_json::to_value(&report).unwrap_or(Value::Null);
                Reply::ok(text).with_data(data)
            }
            Err(e) => Reply::err(format!(
                "ERR {e}\n(no file was written to {})",
                out.display()
            )),
        }
    }

    /// Write the subtitle cues as SubRip or WebVTT (by the extension of `out`), shifted to the
    /// range start when `from`/`to` are given.
    /// Write an interchange text (`ext` is the only extension accepted for `out`).
    fn export_text(&self, req: &ExportReq, ext: &str, text: String) -> Result<String, String> {
        let out = req
            .out
            .as_deref()
            .ok_or_else(|| format!("export kind={ext} needs out=\"name.{ext}\""))?;
        let path = self.fs.output(&self.base_dir, out, &[ext], &[])?;
        fs::write_atomic(&path, text.as_bytes())?;
        Ok(if ext == "edl" {
            let events = text
                .lines()
                .filter(|l| l.starts_with(|c: char| c.is_ascii_digit()))
                .count();
            format!(
                "OK wrote {} ({events} event lines; overlay tracks, titles, fades, gain and keyframes are not in EDLs)",
                path.display()
            )
        } else {
            format!(
                "OK wrote {} (FCPXML 1.10; fades, gain, transforms, keyframes and titles are not exported)",
                path.display()
            )
        })
    }

    /// Write the timeline as OpenTimelineIO (`.otio` JSON).
    fn export_otio(&self, req: &ExportReq) -> Result<String, String> {
        let out = req
            .out
            .as_deref()
            .ok_or("export kind=otio needs out=\"name.otio\"")?;
        let path = self.fs.output(&self.base_dir, out, &["otio"], &[])?;
        let doc = cinecut_model::otio::to_otio(self.project());
        let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
        fs::write_atomic(&path, text.as_bytes())?;
        let tracks = doc["tracks"]["children"].as_array().map_or(0, |t| t.len());
        Ok(format!(
            "OK wrote OpenTimelineIO to {} ({tracks} tracks, {} markers; fades, gain, transforms and keyframes in metadata.cinecut, titles in the timeline metadata)",
            path.display(),
            self.project().markers.len()
        ))
    }

    fn export_subtitles(&self, req: &ExportReq) -> Result<String, String> {
        let st = self.project().subtitles.as_ref().ok_or(
            "the project has no subtitles; add them with subtitles(\"file.srt\") or subtitles(from=asset)",
        )?;
        let out = req
            .out
            .as_deref()
            .ok_or("export kind=subtitles needs out=\"name.srt\" or \"name.vtt\"")?;
        let path = self.fs.output(&self.base_dir, out, &["srt", "vtt"], &[])?;
        let fps = self.project().settings.fps;
        let (origin, end) = match self.frame_range(&req.from, &req.to)? {
            Some((a, b)) => (fps.frames_to_time(a), fps.frames_to_time(b)),
            None => (Time::ZERO, self.project().duration()),
        };
        let vtt = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("vtt"));
        let text = if vtt {
            cinecut_model::subtitle::to_vtt(&st.cues, origin, end)
        } else {
            cinecut_model::subtitle::to_srt(&st.cues, origin, end)
        };
        let n = st
            .cues
            .iter()
            .filter(|c| c.end > origin && c.start < end)
            .count();
        fs::write_atomic(&path, text.as_bytes())?;
        Ok(format!(
            "OK wrote {n} cues to {} ({})",
            path.display(),
            if vtt { "WebVTT" } else { "SubRip" }
        ))
    }

    /// The project state, the range, and any font or image file whose content is no longer the
    /// one the project recorded (`FONT_CHANGED` and `IMAGE_CHANGED` are warnings, so such a
    /// preview is rendered).
    fn preview_key(&self, range: Option<(i64, i64)>) -> String {
        let p = self.project();
        let mut key = p.content_id();
        if let Some((a, b)) = range {
            key.push_str(&format!("r{a}x{b}"));
        }
        let fonts: std::collections::BTreeSet<(&str, &str)> = p
            .titles
            .values()
            .map(|t| &t.style)
            .chain(p.subtitles.as_ref().map(|s| &s.style))
            .filter_map(|s| s.look.font.as_ref())
            .map(|f| (f.path.as_str(), f.fingerprint.as_str()))
            .collect();
        let drawn = cinecut_model::effect::named_files(p);
        let drawn = drawn
            .iter()
            .filter(|f| f.kind != cinecut_model::effect::FileKind::Lut)
            .map(|f| (f.path.as_str(), f.fingerprint.as_str()));
        let files: std::collections::BTreeSet<(&str, &str)> =
            fonts.into_iter().chain(drawn).collect();
        // Pictures drawn by Cinecut are drawn by its renderer: a new one draws them anew.
        if p.clips.values().any(|c| p.is_painted(c)) {
            key.push_str(&format!("d{}", cinecut_effects::RENDERER_VERSION));
        }
        for (path, chosen) in files {
            match cinecut_media::probe::fingerprint(Path::new(path)) {
                Ok(now) if now != chosen => key.push_str(&format!("f{now}")),
                _ => {}
            }
        }
        key
    }

    /// Plan and render the current revision. The plan is built from an immutable snapshot,
    /// so later edits never affect a render in progress.
    fn render_to(
        &mut self,
        profile: Profile,
        range: Option<(i64, i64)>,
        out: &Path,
        cancel: &CancelToken,
    ) -> Result<RenderReport, String> {
        let snapshot = std::sync::Arc::clone(self.session.project());
        let rev = self.rev();
        let diags = self.lint_now(&snapshot);
        if validate::has_errors(&diags) {
            let lines: Vec<String> = diags
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .take(6)
                .map(|d| d.to_string())
                .collect();
            return Err(format!("timeline has errors:\n{}", lines.join("\n")));
        }
        let cache = (profile == Profile::Preview).then(|| {
            render::PartCache::new(self.cache.root().join("parts"), self.part_cache_bytes)
        });
        let backend = self.need_backend()?.clone();
        let backend = &backend;
        let target = snapshot.settings.loudness;
        // A run that runs out of threads or memory (many heavy inputs) is planned again with
        // half as many inputs per run.
        let mut limit = self.render_inputs;
        let (mut plan, mut parts, painters, mut report) = loop {
            let (mut plan, mut parts) = self.plans(
                &snapshot,
                range,
                cache.is_some(),
                limit,
                Some(profile),
                cancel,
            )?;
            // Loudness target: one gain from the measured mix of the whole timeline (so range
            // renders get the same gain), then a -1 dBFS sample-peak limiter.
            if let Some(t) = target
                && let Some(l) = self.mix_loudness(&snapshot, cancel)?.lufs
            {
                let master = Some(plan::Master {
                    gain_db: t - l as f64,
                    limit_db: PEAK_LIMIT_DB,
                });
                plan.master = master;
                for p in &mut parts {
                    p.master = master;
                }
            }
            // Previews read proxies where they exist; exports never do.
            let mut proxies = 0;
            if profile == Profile::Preview {
                proxies = self.use_proxies(&snapshot, &mut plan);
                for p in &mut parts {
                    self.use_proxies(&snapshot, p);
                }
            }
            // Drawings and effects: their files loaded as they are now, before any FFmpeg run.
            let painters = self.painters(&parts)?;
            match render::render_parts_painted(
                backend,
                &plan,
                &parts,
                profile,
                out,
                cache.as_ref(),
                &painters,
                cancel,
            ) {
                Ok(mut r) => {
                    r.proxies = proxies;
                    break (plan, parts, painters, r);
                }
                Err(e) if out_of_resources(&e.to_string()) && limit > 8 => limit /= 2,
                Err(e) => return Err(e.to_string()),
            }
        };
        if let Some(t) = target {
            let measure = |plan: &plan::RenderPlan| {
                cinecut_media::decode::analyze_audio(
                    backend,
                    out,
                    plan.sample_rate,
                    2,
                    plan.duration(),
                    cancel,
                )
                .map_err(|e| format!("rendered, but measuring its loudness failed: {e}"))
            };
            let mut measured = measure(&plan)?;
            // The mix is measured before encoding; a codec that drops energy (AAC cuts the
            // highest frequencies, which K-weighting favours) can leave the export short.
            // One corrective pass for a full final render, unless the limiter is the cause.
            if let (Profile::Final, None, Some(l), Some(m)) =
                (profile, range, measured.lufs, plan.master)
            {
                let off = t - l as f64;
                if off.abs() > 0.5 && (measured.peak_db as f64) < PEAK_LIMIT_DB - 0.5 {
                    plan.master = Some(plan::Master {
                        gain_db: m.gain_db + off,
                        ..m
                    });
                    for p in &mut parts {
                        p.master = plan.master;
                    }
                    report = render::render_parts_painted(
                        backend,
                        &plan,
                        &parts,
                        profile,
                        out,
                        cache.as_ref(),
                        &painters,
                        cancel,
                    )
                    .map_err(|e| e.to_string())?;
                    measured = measure(&plan)?;
                }
            }
            report.loudness = measured.lufs;
            report.peak_db = Some(measured.peak_db);
            report.gain_db = plan.master.map(|m| m.gain_db);
            if range.is_none() {
                self.cache.put_loudness(
                    "render",
                    &snapshot.content_id(),
                    &cache::Loudness {
                        lufs: measured.lufs,
                        peak_db: measured.peak_db,
                    },
                )?;
            }
        }
        let art = Artifact {
            path: out.to_path_buf(),
            content_id: snapshot.content_id(),
            rev,
            report: Some(report.clone()),
        };
        if range.is_none() {
            match profile {
                Profile::Preview => self.preview = Some(art),
                Profile::Final => self.export = Some(art),
            }
        }
        Ok(report)
    }

    /// The painters of a render's parts: the files of their paints loaded into the shelf's
    /// library as they are now, and the pictures keyed by them.
    fn painters(&mut self, parts: &[plan::RenderPlan]) -> Result<fx::FxPainters, String> {
        let paints = parts.iter().flat_map(|p| p.paints());
        let prepared = self.shelf.prepare(&self.fs, &self.base_dir, paints)?;
        Ok(fx::FxPainters::new(prepared))
    }

    /// Loudness of the whole timeline's sound mix before the master stage, measured once per
    /// mix (the cache key ignores the loudness target, so changing it re-uses the measure).
    fn mix_loudness(&self, p: &Project, cancel: &CancelToken) -> Result<cache::Loudness, String> {
        let mut keyed = p.clone();
        keyed.settings.loudness = None;
        let key = keyed.content_id();
        if let Some(l) = self.cache.loudness("mix", &key) {
            return Ok(l);
        }
        let (_, parts) = self.plans(p, None, false, self.render_inputs, None, cancel)?;
        let a = render::measure_mix(self.need_backend()?, &parts, cancel)
            .map_err(|e| format!("measuring the mix failed: {e}"))?;
        let l = cache::Loudness {
            lufs: a.lufs,
            peak_db: a.peak_db,
        };
        self.cache.put_loudness("mix", &key, &l)?;
        Ok(l)
    }

    /// Ensure a preview of the current state (or of a frame range) exists; returns its path.
    pub(crate) fn ensure_preview(
        &mut self,
        range: Option<(i64, i64)>,
        cancel: &CancelToken,
    ) -> Result<(PathBuf, bool), String> {
        let key = self.preview_key(range);
        let path = self.cache.preview_path(&key)?;
        if path.is_file() {
            if range.is_none()
                && self
                    .preview
                    .as_ref()
                    .map(|a| a.content_id != self.project().content_id())
                    .unwrap_or(true)
            {
                self.preview = Some(Artifact {
                    path: path.clone(),
                    content_id: self.project().content_id(),
                    rev: self.rev(),
                    report: None,
                });
            }
            return Ok((path, false));
        }
        self.render_to(Profile::Preview, range, &path, cancel)?;
        Ok((path, true))
    }

    // ---------------------------------------------------------------- inspect

    pub fn inspect(&mut self, req: &InspectReq, cancel: &CancelToken) -> Reply {
        let q = req.q.as_deref().unwrap_or("status");
        if req.verify && q != "transcript" {
            return Reply::err(format!(
                "ERR verify=true checks speech and goes with q=transcript, not q={q}: {}",
                hearing::EXAMPLE
            ));
        }
        let limit = req.limit.unwrap_or(50).clamp(1, 500);
        let offset = req.offset.unwrap_or(0);
        let p = std::sync::Arc::clone(self.session.project());
        match q {
            "status" => {
                let diags = self.lint_now(&p);
                let mut t = format!(
                    "rev={} {}\nlint: {}",
                    self.rev(),
                    self.summary_line(),
                    validate::summary(&diags)
                );
                t.push_str(&format!("\n{}", self.sync_line()));
                t.push_str(&format!(
                    "\nroots: {} | cache: {}",
                    self.fs.describe(),
                    self.cache.root().display()
                ));
                Reply::ok(t)
            }
            "assets" => {
                let mut lines = Vec::new();
                for a in p.assets.values().skip(offset).take(limit) {
                    if a.is_drawn() {
                        lines.push(asset_line(a));
                        continue;
                    }
                    let analyzed = match (
                        self.cache.video(&a.fingerprint),
                        self.cache.audio(&a.fingerprint),
                    ) {
                        (Some(v), _) => format!(" shots={}", v.shots.len()),
                        (None, Some(_)) => " audio-analyzed".into(),
                        _ => " (not analyzed)".into(),
                    };
                    lines.push(format!("{}{analyzed}", asset_line(a)));
                }
                Reply::ok(page("assets", p.assets.len(), offset, lines))
            }
            "asset" => self.inspect_asset(req, cancel),
            "timeline" | "clips" => {
                let fps = p.settings.fps;
                let layout = p.layout();
                let mut lines = Vec::new();
                for x in layout.iter().skip(offset).take(limit) {
                    let start = fps.frames_to_time(x.start);
                    let end = fps.frames_to_time(x.end());
                    match &x.kind {
                        PlacedKind::Clip {
                            clip,
                            asset,
                            src_in,
                            src_out,
                            speed,
                        } => {
                            let c = &p.clips[clip];
                            let mut extra = Vec::new();
                            if !speed.is_one() {
                                extra.push(speed.to_string());
                            }
                            extra.extend(key_flags(c));
                            if c.mute {
                                extra.push("mute".to_string());
                            }
                            if c.gain_db != 0.0 {
                                extra.push(format!("{:+.1}dB", c.gain_db));
                            }
                            if let Some(l) = c.level {
                                extra.push(format!("loudness {l} LUFS"));
                            }
                            if c.fade_in.0 > 0 {
                                extra.push(format!("fade_in {}", c.fade_in));
                            }
                            if c.fade_out.0 > 0 {
                                extra.push(format!("fade_out {}", c.fade_out));
                            }
                            lines.push(format!(
                                "{}. {}{clip} T {}-{} ({}f) <- {asset} {}-{}{}",
                                x.index + 1,
                                seq_prefix(&p, x.index),
                                start.clock_short(),
                                end.clock_short(),
                                x.frames,
                                src_in.clock_short(),
                                src_out.clock_short(),
                                if extra.is_empty() {
                                    String::new()
                                } else {
                                    format!(" [{}]", extra.join(", "))
                                }
                            ));
                        }
                        PlacedKind::Gap => lines.push(format!(
                            "{}. gap T {}-{} ({}f)",
                            x.index + 1,
                            start.clock_short(),
                            end.clock_short(),
                            x.frames
                        )),
                        PlacedKind::Transition { kind, from, to } => lines.push(format!(
                            "{}. {} T {}-{} ({}f) {from} -> {to}",
                            x.index + 1,
                            kind.name(),
                            start.clock_short(),
                            end.clock_short(),
                            x.frames
                        )),
                    }
                }
                let audio = p.audio_layout();
                let overlays = p.overlay_layout();
                let v1_clips: std::collections::BTreeSet<String> = p
                    .v1_flat()
                    .into_iter()
                    .filter_map(|(_, i)| match i {
                        Item::Clip { clip } => Some(clip),
                        _ => None,
                    })
                    .collect();
                let unused: Vec<&str> = p
                    .clips
                    .keys()
                    .filter(|k| {
                        !v1_clips.contains(k.as_str())
                            && !audio.iter().any(|x| x.clip == **k)
                            && !overlays.iter().any(|x| x.clip == **k)
                    })
                    .map(|s| s.as_str())
                    .collect();
                let mut t = page("V1", layout.len(), offset, lines);
                for (track, n) in overlay_counts(&p) {
                    t.push_str(&format!("\n{track}: {n}"));
                    for (i, x) in overlays.iter().filter(|x| x.track == track).enumerate() {
                        let c = &p.clips[&x.clip];
                        t.push_str(&format!(
                            "\n{}. {} T {}-{} ({}f) <- {} {}-{} [{}]",
                            i + 1,
                            x.clip,
                            fps.frames_to_time(x.start).clock_short(),
                            fps.frames_to_time(x.end()).clock_short(),
                            x.frames,
                            x.asset,
                            x.src_in.clock_short(),
                            x.src_in
                                .saturating_add(x.speed.src(fps.frames_to_time(x.frames)))
                                .clock_short(),
                            overlay_flags(c).join(", ")
                        ));
                        t.push_str(&anchor_note(&p, &x.clip));
                    }
                }
                if !audio.is_empty() {
                    t.push_str(&format!("\n{}: {}", audio[0].track, audio.len()));
                    for (i, x) in audio.iter().enumerate() {
                        let c = &p.clips[&x.clip];
                        t.push_str(&format!(
                            "\n{}. {} T {}-{} <- {} {}-{} [{}]",
                            i + 1,
                            x.clip,
                            x.start.clock_short(),
                            x.end.clock_short(),
                            x.asset,
                            x.src_in.clock_short(),
                            x.src_out.clock_short(),
                            audio_flags(c).join(", ")
                        ));
                        t.push_str(&anchor_note(&p, &x.clip));
                    }
                }
                let titles = p.title_layout();
                if !titles.is_empty() {
                    t.push_str(&format!("\nT1: {}", titles.len()));
                    for (i, x) in titles.iter().enumerate() {
                        let tt = &p.titles[&x.title];
                        t.push_str(&format!(
                            "\n{}. {} T {}-{} \"{}\" [{}]",
                            i + 1,
                            x.title,
                            fps.frames_to_time(x.start).clock_short(),
                            fps.frames_to_time(x.start + x.frames).clock_short(),
                            tt.text.replace('\n', " / "),
                            title_flags(tt).join(", ")
                        ));
                        t.push_str(&anchor_note(&p, &x.title));
                    }
                }
                if !p.markers.is_empty() {
                    t.push_str(&format!("\nmarkers: {}", p.markers.len()));
                    for (i, m) in p.markers.iter().enumerate() {
                        t.push_str(&format!("\n{}. {} {}", i + 1, m.at.clock_short(), m.label));
                    }
                }
                if let (Some(line), Some(st)) = (subtitles_line(&p), &p.subtitles) {
                    t.push_str(&format!("\n{line}"));
                    for (i, c) in st.cues.iter().enumerate().take(10) {
                        t.push_str(&format!(
                            "\n{}. {}-{} {}",
                            i + 1,
                            c.start.clock_short(),
                            c.end.clock_short(),
                            c.text.replace('\n', " / ")
                        ));
                    }
                    if st.cues.len() > 10 {
                        t.push_str(&format!(
                            "\n…(+{} cues; export kind=subtitles to read them all)",
                            st.cues.len() - 10
                        ));
                    }
                }
                if !unused.is_empty() {
                    t.push_str(&format!("\noff-timeline clips: {}", unused.join(", ")));
                }
                t.push_str(&format!(
                    "\ntotal {} ({}f @{}fps)",
                    p.duration().clock_short(),
                    p.total_frames(),
                    fps
                ));
                // The same as data: items with timeline times in seconds.
                let secs = |f: i64| fps.frames_to_time(f).as_secs_f64();
                let v1: Vec<Value> = layout
                    .iter()
                    .map(|x| {
                        let mut v = json!({"kind": x.label(), "start": secs(x.start), "end": secs(x.end())});
                        if let PlacedKind::Clip { clip, asset, src_in, src_out, .. } = &x.kind {
                            v = json!({"kind": "clip", "clip": clip, "asset": asset, "start": secs(x.start), "end": secs(x.end()), "src_in": src_in.as_secs_f64(), "src_out": src_out.as_secs_f64()});
                        }
                        v
                    })
                    .collect();
                let data = json!({
                    "v1": v1,
                    "overlays": overlays.iter().map(|x| json!({"track": x.track, "clip": x.clip, "start": secs(x.start), "end": secs(x.end()), "follows": p.anchors.get(&x.clip)})).collect::<Vec<_>>(),
                    "audio": audio.iter().map(|x| json!({"track": x.track, "clip": x.clip, "start": x.start.as_secs_f64(), "end": x.end.as_secs_f64(), "follows": p.anchors.get(&x.clip)})).collect::<Vec<_>>(),
                    "titles": titles.iter().map(|x| json!({"title": x.title, "start": secs(x.start), "end": secs(x.start + x.frames), "follows": p.anchors.get(&x.title)})).collect::<Vec<_>>(),
                    "duration": p.duration().as_secs_f64(),
                });
                Reply {
                    ok: true,
                    text: t,
                    images: Vec::new(),
                    data,
                }
            }
            "annotations" => {
                let tag = req.tag.as_deref().map(|s| s.to_lowercase());
                let text = req.text.as_deref().map(|s| s.to_lowercase());
                let hits: Vec<_> = p
                    .annotations
                    .values()
                    .filter(|n| req.id.as_deref().is_none_or(|id| n.asset == id))
                    .filter(|n| tag.as_deref().is_none_or(|t| n.tags.iter().any(|x| x == t)))
                    .filter(|n| {
                        text.as_deref()
                            .is_none_or(|t| n.text.to_lowercase().contains(t))
                    })
                    .collect();
                // Notes other projects wrote about the same files (by fingerprint).
                let key = self.library_key();
                let mut library: Vec<String> = Vec::new();
                for (aid, a) in p.assets.iter().filter(|(_, a)| !a.is_drawn()) {
                    if req.id.as_deref().is_some_and(|id| id != aid) {
                        continue;
                    }
                    for n in self.cache.notes(&a.fingerprint) {
                        let dup = p.annotations.values().any(|m| {
                            m.asset == *aid
                                && m.start == n.start
                                && m.end == n.end
                                && m.text == n.text
                        });
                        if n.project == key
                            || dup
                            || tag
                                .as_deref()
                                .is_some_and(|t| !n.tags.iter().any(|x| x == t))
                            || text
                                .as_deref()
                                .is_some_and(|t| !n.text.to_lowercase().contains(t))
                        {
                            continue;
                        }
                        let from = n.project.rsplit(['/', '\\']).next().unwrap_or(&n.project);
                        library.push(format!(
                            "{aid} {}-{} \"{}\"{} by {}{} source=library ({from} #{})",
                            n.start.clock_short(),
                            n.end.clock_short(),
                            n.text,
                            if n.tags.is_empty() {
                                String::new()
                            } else {
                                format!(" #{}", n.tags.join(" #"))
                            },
                            n.method,
                            n.model
                                .as_deref()
                                .map(|m| format!("/{m}"))
                                .unwrap_or_default(),
                            n.id
                        ));
                    }
                }
                let total = hits.len() + library.len();
                let lines: Vec<String> = hits
                    .iter()
                    .map(|n| {
                        format!(
                            "{} {} {}-{} \"{}\"{}{} by {}{}",
                            n.id,
                            n.asset,
                            n.start.clock_short(),
                            n.end.clock_short(),
                            n.text,
                            if n.tags.is_empty() {
                                String::new()
                            } else {
                                format!(" #{}", n.tags.join(" #"))
                            },
                            n.confidence
                                .map(|c| format!(" conf={c:.2}"))
                                .unwrap_or_default(),
                            n.method,
                            n.model
                                .as_deref()
                                .map(|m| format!("/{m}"))
                                .unwrap_or_default()
                        )
                    })
                    .chain(library)
                    .skip(offset)
                    .take(limit)
                    .collect();
                Reply::ok(page("annotations", total, offset, lines))
            }
            "lint" => {
                let Ok(diags) = self.lint_with_flashes(&p, cancel) else {
                    return Reply::err("ERR cancelled");
                };
                let lines: Vec<String> = diags
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .map(|d| d.to_string())
                    .collect();
                let compared = self
                    .transcriber
                    .as_ref()
                    .and_then(|t| hearing::coverage(&p, &self.cache, t.key()))
                    .map(|line| format!("{line}\n"))
                    .unwrap_or_default();
                Reply::ok(
                    format!(
                        "lint: {}\n{compared}{}",
                        validate::summary(&diags),
                        lines.join("\n")
                    )
                    .trim_end()
                    .to_string(),
                )
                .with_data(serde_json::to_value(&diags).unwrap_or(Value::Null))
            }
            "spec" => match req.topic.as_deref() {
                None => Reply::ok(cinecut_lang::SPEC),
                Some(t) => match cinecut_lang::topic(t) {
                    Some(s) => Reply::ok(s),
                    None => Reply::err(format!(
                        "ERR unknown topic '{t}' (topics: {})",
                        cinecut_lang::TOPICS.join(", ")
                    )),
                },
            },
            "doctor" | "caps" => self.doctor(),
            "transcript" if req.verify => self.inspect_hearing(req, cancel),
            "transcript" => self.inspect_transcript(req, cancel),
            "search" => self.inspect_search(req),
            "proxy" => self.inspect_proxy(req.id.as_deref(), cancel),
            "effects" => self.inspect_effects(req),
            other => Reply::err(format!(
                "ERR unknown query '{other}' (status, assets, asset, timeline, annotations, transcript, search, proxy, effects, lint, spec, doctor)"
            )),
        }
    }

    fn inspect_asset(&mut self, req: &InspectReq, cancel: &CancelToken) -> Reply {
        let Some(id) = req.id.clone() else {
            return Reply::err("ERR q=asset needs id=<asset id>");
        };
        let Some(a) = self.project().assets.get(&id).cloned() else {
            let known: Vec<&str> = self.project().assets.keys().map(|s| s.as_str()).collect();
            return Reply::err(format!(
                "ERR no asset '{id}' (assets: {})",
                if known.is_empty() {
                    "none".into()
                } else {
                    known.join(", ")
                }
            ));
        };
        if let Some(d) = &a.drawing {
            return self.inspect_drawing(&a, d);
        }
        let mut t = asset_line(&a);
        t.push_str(&format!(
            "\npath: {}\nfingerprint: {}",
            a.path, a.fingerprint
        ));
        if let Some(v) = &a.media.video {
            t.push_str(&format!(
                "\nvideo: {} {}x{} (display {}x{}, rotation {}) {}fps{} pix={} color={}/{}/{}",
                v.codec,
                v.width,
                v.height,
                v.display_width,
                v.display_height,
                v.rotation,
                v.rate,
                if v.vfr { " VFR" } else { "" },
                v.pix_fmt.as_deref().unwrap_or("?"),
                v.color_space.as_deref().unwrap_or("?"),
                v.color_transfer.as_deref().unwrap_or("?"),
                v.color_primaries.as_deref().unwrap_or("?")
            ));
        }
        if let Some(au) = &a.media.audio {
            t.push_str(&format!(
                "\naudio: {} {}Hz {}ch {}",
                au.codec,
                au.sample_rate,
                au.channels,
                au.layout.as_deref().unwrap_or("")
            ));
        }
        if req.analyze {
            match self.analyze(&id, cancel) {
                Ok(s) => t.push_str(&format!("\n{s}")),
                Err(e) => t.push_str(&format!("\nanalysis failed: {e}")),
            }
        }
        let mut data = json!({ "asset": a });
        match self.cache.video(&a.fingerprint) {
            Some(v) => {
                t.push_str(&format!("\nshots ({}):", v.shots.len()));
                for s in v.shots.iter().take(req.limit.unwrap_or(40)) {
                    t.push_str(&format!(
                        "\n  #{} {}-{} rep {} motion {:.1} luma {:.0}{}",
                        s.n,
                        s.start.clock_short(),
                        s.end.clock_short(),
                        s.rep.clock_short(),
                        s.motion,
                        s.luma,
                        s.sharpness
                            .map(|v| format!(" sharpness {v:.0}"))
                            .unwrap_or_default()
                    ));
                }
                if !v.black.is_empty() {
                    t.push_str(&format!("\nblack: {}", ranges(&v.black)));
                }
                if !v.gradual.is_empty() {
                    let g: Vec<String> = v
                        .gradual
                        .iter()
                        .take(12)
                        .map(|g| {
                            format!(
                                "{} {}-{}",
                                g.kind.name(),
                                g.start.clock_short(),
                                g.end.clock_short()
                            )
                        })
                        .collect();
                    t.push_str(&format!("\ngradual: {}", g.join(", ")));
                }
                if !v.frozen.is_empty() {
                    t.push_str(&format!("\nfrozen: {}", ranges(&v.frozen)));
                }
                data["video_analysis"] = serde_json::to_value(&v).unwrap_or(Value::Null);
            }
            None => {
                t.push_str("\nshots: not analyzed (inspect with analyze=true, or watch mode=shots)")
            }
        }
        match self.cache.audio(&a.fingerprint) {
            Some(au) => {
                t.push_str(&format!(
                    "\naudio levels: peak {:.1} dBFS, {} | silence: {}",
                    au.peak_db,
                    au.lufs
                        .map(|l| format!("{l:.1} LUFS"))
                        .unwrap_or_else(|| "LUFS n/a".into()),
                    if au.silence.is_empty() {
                        "none".into()
                    } else {
                        ranges(&au.silence)
                    }
                ));
                match au.tempo {
                    Some(bpm) => {
                        let first: Vec<String> =
                            au.beats.iter().take(8).map(|b| b.clock_short()).collect();
                        t.push_str(&format!(
                            "\nbeats: {bpm:.1} BPM, {} beats: {}{} (beat(x, n) gives the n-th as a time)",
                            au.beats.len(),
                            first.join(" "),
                            if au.beats.len() > 8 { " …" } else { "" }
                        ));
                    }
                    None => t.push_str("\nbeats: no clear pulse"),
                }
            }
            None if a.media.audio.is_some() => t.push_str("\naudio levels: not analyzed"),
            None => {}
        }
        if let (Some(tr), true) = (&self.transcriber, a.media.audio.is_some()) {
            match self.cache.transcript(&a.fingerprint, tr.key()) {
                Some(tx) => t.push_str(&format!(
                    "\ntranscript: {} words{} by {} (inspect q=transcript)",
                    tx.words.len(),
                    tx.language
                        .as_deref()
                        .map(|l| format!(", language {l}"))
                        .unwrap_or_default(),
                    tx.model
                )),
                None => t.push_str("\ntranscript: not transcribed yet (inspect q=transcript)"),
            }
        }
        let notes: Vec<String> = self
            .project()
            .annotations
            .values()
            .filter(|n| n.asset == id)
            .map(|n| {
                format!(
                    "{} {}-{} \"{}\"",
                    n.id,
                    n.start.clock_short(),
                    n.end.clock_short(),
                    n.text
                )
            })
            .collect();
        if !notes.is_empty() {
            t.push_str(&format!("\nannotations: {}", notes.join("; ")));
        }
        Reply::ok(t).with_data(data)
    }

    /// `inspect q=asset` of a drawing: what draws it, its arguments and files, its uses. Never a
    /// path: it has no file.
    fn inspect_drawing(
        &self,
        a: &cinecut_model::Asset,
        d: &cinecut_model::effect::Drawing,
    ) -> Reply {
        use cinecut_model::effect::DrawingSource;
        let p = self.project();
        let mut t = asset_line(a);
        match &d.source {
            DrawingSource::Svg {
                text,
                file,
                images,
                fonts,
            } => {
                t.push_str(&format!(
                    "\ndrawn by Cinecut from {} ({} bytes of SVG, kept in the project)",
                    file.as_deref()
                        .map(|f| format!("the SVG template {f}"))
                        .unwrap_or_else(|| "an inline SVG template".into()),
                    text.len()
                ));
                let mut named: Vec<String> = images
                    .iter()
                    .map(|(k, f)| format!("image {k} = {}", f.path))
                    .collect();
                named.extend(
                    fonts
                        .iter()
                        .map(|(k, f)| format!("font {k} = {} ({})", f.path, f.name)),
                );
                if !named.is_empty() {
                    t.push_str(&format!("\nfiles: {}", named.join("; ")));
                }
            }
            DrawingSource::Effect { name } => {
                t.push_str(&format!("\ndrawn by Cinecut from effect {name}"));
            }
        }
        if !d.args.is_empty() {
            t.push_str(&format!(
                "\narguments: {}",
                clipped(&cinecut_model::effect::args_text(&d.args), 400)
            ));
        }
        t.push_str("\nno sound; drawn at the size of the render, so it needs no proxy or analysis");
        let uses: Vec<&str> = p
            .clips
            .values()
            .filter(|c| c.asset == a.id)
            .map(|c| c.id.as_str())
            .collect();
        if !uses.is_empty() {
            t.push_str(&format!("\nclips: {}", uses.join(", ")));
        }
        let mut drawing = json!(d);
        if let Some(text) = drawing.pointer_mut("/source/text") {
            *text = json!(format!("({} bytes)", text.as_str().map_or(0, str::len)));
        }
        let data = json!({ "asset": {
            "id": a.id,
            "duration": a.media.duration,
            "drawing": drawing,
        }});
        Reply::ok(t).with_data(data)
    }

    /// Cached audio analysis of an asset, computed on first use. `true` when computed now.
    pub(crate) fn audio_analysis(
        &self,
        a: &cinecut_model::Asset,
        cancel: &CancelToken,
    ) -> Result<(cinecut_perception::audio::AudioAnalysis, bool), String> {
        if let Some(r) = self.cache.audio(&a.fingerprint) {
            return Ok((r, false));
        }
        let au = a.media.audio.as_ref().ok_or_else(|| no_audio(a))?;
        let r = cinecut_media::decode::analyze_audio(
            self.need_backend()?,
            Path::new(&a.path),
            au.sample_rate,
            au.channels,
            a.media.duration,
            cancel,
        )
        .map_err(|e| e.to_string())?;
        self.cache.put_audio(&a.fingerprint, &r)?;
        Ok((r, true))
    }

    /// Run (or reuse) structural video analysis and audio analysis for an asset.
    pub fn analyze(&mut self, id: &str, cancel: &CancelToken) -> Result<String, String> {
        let a = self
            .project()
            .assets
            .get(id)
            .cloned()
            .ok_or_else(|| format!("no asset '{id}'"))?;
        if a.is_drawn() {
            return Err(format!(
                "'{id}' is a drawing, not footage: there is nothing to analyze"
            ));
        }
        let mut parts = Vec::new();
        let t0 = std::time::Instant::now();
        if let Some(v) = &a.media.video
            && self.cache.video(&a.fingerprint).is_none()
        {
            let proxy = self.proxy_of(&a);
            let backend = self.need_backend()?;
            // A proxy is H.264 at 720p, timed from 0 like Cinecut's source time.
            let (file, origin, hw, display) = match &proxy {
                Some(p) => (
                    p.clone(),
                    Time::ZERO,
                    None,
                    cinecut_media::proxy::proxy_size((v.display_width, v.display_height)),
                ),
                None => (
                    PathBuf::from(&a.path),
                    a.media.start,
                    backend
                        .caps
                        .analysis_hwaccel(&v.codec, v.pix_fmt.as_deref()),
                    (v.display_width, v.display_height),
                ),
            };
            let r = cinecut_media::decode::analyze_video(
                backend,
                &file,
                origin,
                a.video_duration(),
                v.rate,
                hw,
                cancel,
            )
            .map_err(|e| e.to_string())?;
            let mut r = r;
            cinecut_media::decode::measure_sharpness(backend, &file, &mut r.shots, display, cancel);
            if proxy.is_some() {
                parts.push("from its proxy".to_string());
            }
            self.cache.put_video(&a.fingerprint, &r)?;
            parts.push(format!(
                "video: {} frames, {} shots",
                r.frames,
                r.shots.len()
            ));
        }
        if a.media.audio.is_some() {
            let (r, computed) = self.audio_analysis(&a, cancel)?;
            if computed {
                parts.push(format!(
                    "audio: {} windows, {} silences",
                    r.rms_db10.len(),
                    r.silence.len()
                ));
            }
        }
        Ok(if parts.is_empty() {
            "analysis: cached".into()
        } else {
            format!(
                "analyzed in {} ms ({})",
                t0.elapsed().as_millis(),
                parts.join("; ")
            )
        })
    }

    pub fn doctor(&self) -> Reply {
        // Cinecut's own version first: an agent learns from it what this build can do.
        let mut t = format!("cinecut-core {}\n", env!("CARGO_PKG_VERSION"));
        match &self.backend {
            Some(b) => {
                let c = &b.caps;
                t.push_str(&format!(
                    "ffmpeg {} at {}\nffprobe at {}\n",
                    c.version, c.ffmpeg, c.ffprobe
                ));
                let (min_major, min_minor) = cinecut_media::MIN_FFMPEG;
                match c.version_check() {
                    VersionCheck::Supported => {}
                    VersionCheck::TooOld => t.push_str(&format!(
                        "WARN ffmpeg {} is older than the minimum supported {min_major}.{min_minor}; \
                         renders or analysis may fail (upgrade FFmpeg)\n",
                        c.version
                    )),
                    VersionCheck::Unknown => t.push_str(&format!(
                        "note: ffmpeg version '{}' is not a release number (development build?); \
                         cannot check the {min_major}.{min_minor} minimum\n",
                        c.version
                    )),
                }
                t.push_str(&format!(
                    "video encoder: {}\naac: {}\n",
                    c.video_encoder.as_deref().unwrap_or("NONE"),
                    if c.aac { "yes" } else { "NO" }
                ));
                if c.missing_filters.is_empty() {
                    t.push_str("filters: all required present\n");
                } else {
                    t.push_str(&format!(
                        "missing filters: {}\n",
                        c.missing_filters.join(", ")
                    ));
                }
                t.push_str(if c.can_render() {
                    "render: OK\n"
                } else {
                    "render: UNAVAILABLE\n"
                });
                t.push_str(&format!(
                    "hardware decode: {}\n",
                    if c.hwaccels.iter().any(|h| h == "videotoolbox") {
                        "videotoolbox (analysis of 10-bit HEVC; CINECUT_HWACCEL=off disables)"
                    } else {
                        "not used"
                    }
                ));
                t.push_str(if c.tonemap {
                    "HDR tone mapping: yes (zscale, tonemap: PQ/HLG sources render as SDR BT.709)\n"
                } else {
                    "HDR tone mapping: NO (no zscale/libzimg: HDR sources give HDR_UNSUPPORTED)\n"
                });
            }
            None => t.push_str(&format!(
                "media backend: UNAVAILABLE ({})\n",
                self.backend_err
            )),
        }
        match &self.transcriber {
            Some(tr) => t.push_str(&format!("transcription: {}\n", tr.describe())),
            None => t.push_str(&format!(
                "transcription: unavailable ({})\n",
                self.transcriber_err
            )),
        }
        if let Some(c) = cinecut_media::config::loaded() {
            t.push_str(&format!("config: {}\n", c.display()));
        }
        let cache_ok = std::fs::create_dir_all(self.cache.root()).is_ok();
        t.push_str(&format!(
            "cache: {} ({})\nroots: {}",
            self.cache.root().display(),
            if cache_ok { "writable" } else { "NOT writable" },
            self.fs.describe()
        ));
        let ok = self.backend.as_ref().is_some_and(|b| b.caps.can_render()) && cache_ok;
        let (min_major, min_minor) = cinecut_media::MIN_FFMPEG;
        let version_ok = self
            .backend
            .as_ref()
            .and_then(|b| match b.caps.version_check() {
                VersionCheck::Supported => Some(true),
                VersionCheck::TooOld => Some(false),
                VersionCheck::Unknown => None,
            });
        let data = json!({
            "ok": ok,
            "version": env!("CARGO_PKG_VERSION"),
            "caps": self.backend.as_ref().map(|b| &b.caps),
            "ffmpeg_min": format!("{min_major}.{min_minor}"),
            "ffmpeg_version_ok": version_ok,
            "transcriber": self.transcriber.as_ref().map(|t| t.model()),
        });
        Reply {
            ok,
            text: t,
            images: Vec::new(),
            data,
        }
    }
}

/// Gain, mute and fades of a positioned audio clip, e.g. `["-18.0dB", "fade_in 1s"]`.
/// Keyframed properties of a clip, e.g. `["volume -20.0→0.0dB (2 keys)", "keys: scale, pos"]`.
fn key_flags(c: &cinecut_model::Clip) -> Vec<String> {
    let k = &c.keys;
    let mut f = Vec::new();
    if let (Some(a), Some(b)) = (k.volume.first(), k.volume.last()) {
        f.push(format!(
            "volume {:.1}→{:.1}dB ({} keys)",
            a.v,
            b.v,
            k.volume.len()
        ));
    }
    let picture: Vec<&str> = [
        ("scale", k.scale.is_empty()),
        ("pos", k.pos.is_empty()),
        ("opacity", k.opacity.is_empty()),
    ]
    .iter()
    .filter(|(_, empty)| !empty)
    .map(|(n, _)| *n)
    .collect();
    if !picture.is_empty() {
        f.push(format!("keys: {}", picture.join(", ")));
    }
    f
}

fn audio_flags(c: &cinecut_model::Clip) -> Vec<String> {
    let mut f = vec![if c.mute {
        "mute".to_string()
    } else if !c.keys.volume.is_empty() {
        key_flags(c).remove(0)
    } else {
        format!("{:+.1}dB", c.gain_db)
    }];
    if !c.speed.is_one() {
        f.push(c.speed.to_string());
    }
    if let Some(l) = c.level {
        f.push(format!("loudness {l} LUFS"));
    }
    if c.fade_in.0 > 0 {
        f.push(format!("fade_in {}", c.fade_in.short()));
    }
    if c.fade_out.0 > 0 {
        f.push(format!("fade_out {}", c.fade_out.short()));
    }
    if let Some(d) = &c.duck {
        f.push(format!("duck {:+.1}dB/{}", d.db, d.fade.short()));
    }
    f
}

/// `s/` when V1 item `index` is sequence `s` (its clips are shown as `s/clip`).
fn seq_prefix(p: &Project, index: usize) -> String {
    match p.main_track().items.get(index) {
        Some(Item::Sequence { sequence }) => format!("{sequence}/"),
        _ => String::new(),
    }
}

/// `markers: 00:12.000 drop, 00:20.000 outro` (at most 12).
fn markers_line(p: &Project) -> Option<String> {
    if p.markers.is_empty() {
        return None;
    }
    let items: Vec<String> = p
        .markers
        .iter()
        .take(12)
        .map(|m| format!("{} {}", m.at.clock_short(), m.label))
        .collect();
    Some(format!(
        "markers: {}{}",
        items.join(", "),
        if p.markers.len() > 12 {
            format!(" …(+{})", p.markers.len() - 12)
        } else {
            String::new()
        }
    ))
}

/// Overlay items per track, in drawing order: `[("V2", 2), ("V3", 1)]`.
fn overlay_counts(p: &Project) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for x in p.overlay_layout() {
        match out.last_mut() {
            Some((t, n)) if *t == x.track => *n += 1,
            _ => out.push((x.track, 1)),
        }
    }
    out
}

/// `40%` or `33.3%`.
fn pct(v: f64) -> String {
    let p = (v * 1000.0).round() / 10.0;
    if p.fract() == 0.0 {
        format!("{p:.0}%")
    } else {
        format!("{p:.1}%")
    }
}

/// Transform, sound and fades of an overlay clip, e.g.
/// `["40%", "(0.75, 0.25)", "opacity 50%", "mute"]`; without a transform, `full frame`.
fn overlay_flags(c: &cinecut_model::Clip) -> Vec<String> {
    let mut f = Vec::new();
    match &c.transform {
        None => f.push("full frame".to_string()),
        Some(t) => {
            f.push(pct(t.scale));
            f.push(format!("({}, {})", t.x, t.y));
            if t.opacity < 1.0 {
                f.push(format!("opacity {}", pct(t.opacity)));
            }
            if t.crop != [0.0; 4] {
                let [l, tp, r, b] = t.crop;
                f.push(format!("crop ({l}, {tp}, {r}, {b})"));
            }
        }
    }
    if !c.speed.is_one() {
        f.push(c.speed.to_string());
    }
    f.extend(key_flags(c));
    if c.mute {
        f.push("mute".into());
    } else if c.gain_db != 0.0 {
        f.push(format!("{:+.1}dB", c.gain_db));
    }
    if c.fade_in.0 > 0 {
        f.push(format!("fade_in {}", c.fade_in.short()));
    }
    if c.fade_out.0 > 0 {
        f.push(format!("fade_out {}", c.fade_out.short()));
    }
    f
}

/// One line per overlay track: `V2: pip[00:01.000+90f 40%, (0.75, 0.25)]`.
fn overlay_lines(p: &Project) -> Vec<String> {
    let fps = p.settings.fps;
    let overlays = p.overlay_layout();
    overlay_counts(p)
        .into_iter()
        .map(|(track, n)| {
            let items: Vec<String> = overlays
                .iter()
                .filter(|x| x.track == track)
                .take(12)
                .map(|x| {
                    format!(
                        "{}[{}+{}f {}]",
                        x.clip,
                        fps.frames_to_time(x.start).clock_short(),
                        x.frames,
                        overlay_flags(&p.clips[&x.clip]).join(", ")
                    )
                })
                .collect();
            format!(
                "{track}: {}{}",
                items.join(" "),
                if n > 12 {
                    format!(" …(+{})", n - 12)
                } else {
                    String::new()
                }
            )
        })
        .collect()
}

/// The ready-made style and the font of a text, when they are not the defaults.
fn style_flags(s: &cinecut_model::text::TextStyle) -> Vec<String> {
    use cinecut_model::text::Preset;
    let preset = s.look.preset;
    let mut f = Vec::new();
    if preset != Preset::Classic {
        f.push(preset.name().to_string());
    }
    f.extend(s.look.font.as_ref().map(|font| font.name.clone()));
    f
}

/// Position, size, box and fades of a title, e.g. `["bottom", "7.0%", "box", "fade 0.3s"]`.
fn title_flags(t: &cinecut_model::project::Title) -> Vec<String> {
    use cinecut_model::project::TitlePos;
    let mut f = vec![
        match t.pos {
            TitlePos::Center => "center".to_string(),
            TitlePos::Top => "top".into(),
            TitlePos::Bottom => "bottom".into(),
            TitlePos::At { x, y } => format!("({x}, {y})"),
        },
        format!("{:.1}%", t.style.size * 100.0),
    ];
    f.extend(style_flags(&t.style));
    if t.style.bg.is_some() {
        f.push("box".into());
    }
    if t.fade_in.0 > 0 || t.fade_out.0 > 0 {
        f.push(if t.fade_in == t.fade_out {
            format!("fade {}", t.fade_in.short())
        } else {
            format!("fade {}/{}", t.fade_in.short(), t.fade_out.short())
        });
    }
    f
}

/// `subtitles: 12 cues from the transcripts of V1 (burned in, 5.5%)`.
fn subtitles_line(p: &Project) -> Option<String> {
    use cinecut_model::subtitle::SubtitleSource;
    let st = p.subtitles.as_ref()?;
    let source = match &st.source {
        SubtitleSource::File { path, offset } => format!(
            "file {}{}",
            path.rsplit(['/', '\\']).next().unwrap_or(path),
            if offset.0 != 0 {
                format!(" (offset {})", offset.short())
            } else {
                String::new()
            }
        ),
        SubtitleSource::Transcripts { assets } if assets.is_empty() => {
            "the transcripts of V1".to_string()
        }
        SubtitleSource::Transcripts { assets } => {
            format!("the transcript of {}", assets.join(", "))
        }
    };
    Some(format!(
        "subtitles: {} cues from {source} ({}, {:.1}%{})",
        st.cues.len(),
        if st.burn { "burned in" } else { "export only" },
        st.style.size * 100.0,
        style_flags(&st.style)
            .iter()
            .map(|f| format!(", {f}"))
            .collect::<String>()
    ))
}

/// One-line view of the title track: `T1: t1[00:02.000+3s "Hello"]`.
fn title_line(p: &Project) -> Option<String> {
    let fps = p.settings.fps;
    let titles = p.title_layout();
    if titles.is_empty() {
        return None;
    }
    let items: Vec<String> = titles
        .iter()
        .take(12)
        .map(|x| {
            let text = p.titles[&x.title].text.replace('\n', " / ");
            let short: String = text.chars().take(24).collect();
            format!(
                "{}[{}+{} \"{}{}\"]",
                x.title,
                fps.frames_to_time(x.start).clock_short(),
                fps.frames_to_time(x.frames).short(),
                short,
                if text.chars().count() > 24 { "…" } else { "" }
            )
        })
        .collect();
    Some(format!(
        "T1: {}{}",
        items.join(" "),
        if titles.len() > 12 {
            format!(" …(+{})", titles.len() - 12)
        } else {
            String::new()
        }
    ))
}

/// One-line view of the audio track: `A2: bed[00:00.500+13s -18.0dB, fade_out 2s]`.
fn audio_line(p: &Project) -> Option<String> {
    let audio = p.audio_layout();
    let mut lines = Vec::new();
    let mut ids: Vec<&str> = audio.iter().map(|x| x.track.as_str()).collect();
    ids.dedup();
    for id in ids {
        let on: Vec<_> = audio.iter().filter(|x| x.track == id).collect();
        let items: Vec<String> = on
            .iter()
            .take(12)
            .map(|x| {
                format!(
                    "{}[{}+{} {}]",
                    x.clip,
                    x.start.clock_short(),
                    x.end.saturating_sub(x.start).short(),
                    audio_flags(&p.clips[&x.clip]).join(", ")
                )
            })
            .collect();
        lines.push(format!(
            "{id}: {}{}",
            items.join(" "),
            if on.len() > 12 {
                format!(" …(+{})", on.len() - 12)
            } else {
                String::new()
            }
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn ranges(r: &[(Time, Time)]) -> String {
    let mut v: Vec<String> = r
        .iter()
        .take(12)
        .map(|(a, b)| format!("{}-{}", a.clock_short(), b.clock_short()))
        .collect();
    if r.len() > 12 {
        v.push(format!("…(+{})", r.len() - 12));
    }
    v.join(" ")
}

pub(crate) fn page(what: &str, total: usize, offset: usize, lines: Vec<String>) -> String {
    let shown = lines.len();
    let mut t = format!("{what}: {total}");
    if offset > 0 || shown < total {
        t.push_str(&format!(" (showing {}-{})", offset + 1, offset + shown));
    }
    for l in lines {
        t.push('\n');
        t.push_str(&l);
    }
    t
}

/// Why an asset has no sound to work with.
pub(crate) fn no_audio(a: &cinecut_model::Asset) -> String {
    if a.is_drawn() {
        format!("'{}' is a drawing and has no sound", a.id)
    } else {
        format!("asset '{}' has no audio stream", a.id)
    }
}

/// At most `max` bytes of `s` (on a character boundary), with `…` when cut.
fn clipped(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

pub fn asset_line(a: &cinecut_model::Asset) -> String {
    if let Some(d) = &a.drawing {
        let v = a
            .media
            .video
            .as_ref()
            .map(|v| format!("{}x{} {}fps", v.display_width, v.display_height, v.rate))
            .unwrap_or_default();
        return format!(
            "{}: drawing ({}) {} | {v} | no audio",
            a.id,
            d.label(),
            a.media.duration.clock_short()
        );
    }
    let v = a
        .media
        .video
        .as_ref()
        .map(|v| {
            format!(
                "{}x{} {}fps {}",
                v.display_width, v.display_height, v.rate, v.codec
            )
        })
        .unwrap_or_else(|| "no video".into());
    let au = a
        .media
        .audio
        .as_ref()
        .map(|x| format!("{} {}Hz {}ch", x.codec, x.sample_rate, x.channels))
        .unwrap_or_else(|| "no audio".into());
    format!(
        "{}: {} {} | {} | {}",
        a.id,
        a.file_name(),
        a.media.duration.clock_short(),
        v,
        au
    )
}

pub fn report_line(r: &RenderReport) -> String {
    let loud = match (r.loudness, r.peak_db) {
        (Some(l), Some(p)) => format!(
            "\nloudness {l:.1} LUFS, peak {p:.1} dBFS ({})",
            r.gain_db
                .map(|g| format!("gain {g:+.1} dB, limit {PEAK_LIMIT_DB} dBFS"))
                .unwrap_or_else(|| "silent mix, no gain".into())
        ),
        _ => String::new(),
    };
    let parts = match (r.parts, r.reused) {
        (n, (0, 0)) if n > 1 => format!(" in {n} parts, joined and"),
        (n, (pic, snd)) if pic + snd > 0 => format!(
            " in {n} part{} ({pic} picture{} and {snd} sound{} from the part cache), joined and",
            if n == 1 { "" } else { "s" },
            if pic == 1 { "" } else { "s" },
            if snd == 1 { "" } else { "s" }
        ),
        _ => String::new(),
    };
    let parts = if r.proxies > 0 {
        format!(" from proxies ({} inputs){parts}", r.proxies)
    } else {
        parts
    };
    format!(
        "rendered {} {}x{} {} frames {} audio {}Hz {:.1} MB in {} ms ({}){parts} verified{loud}",
        r.path,
        r.width,
        r.height,
        r.frames
            .map(|f| f.to_string())
            .unwrap_or_else(|| "?".into()),
        r.duration.unwrap_or(r.expected_duration).clock_short(),
        r.sample_rate.unwrap_or(0),
        r.size_bytes as f64 / 1e6,
        r.elapsed_ms,
        r.encoder
    )
}

/// ` follows start(c3) + 0.3s` for an anchored item, otherwise nothing.
fn anchor_note(p: &Project, id: &str) -> String {
    match p.anchors.get(id) {
        Some(a) => format!(
            " follows {}({}){}",
            if a.end { "end" } else { "start" },
            a.clip,
            match a.offset.0 {
                0 => String::new(),
                o if o < 0 => format!(" - {}", Time(-o)),
                _ => format!(" + {}", a.offset),
            }
        ),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_runs_fit_the_machine() {
        let n = default_render_inputs();
        assert!((24..=plan::MAX_RENDER_INPUTS).contains(&n), "{n}");
        assert!(out_of_resources(
            "render failed (exit 221): [in#172/mov] pthread_create() failed: Resource temporarily unavailable"
        ));
        assert!(!out_of_resources("No such filter: 'drawtext'"));
    }
}
