//! What drawings and effects read, and what the engine keeps for them between calls.
//!
//! - Files: the text of a drawing template or a pack, and pictures (PNG, JPEG), read through
//!   `FsPolicy` within limits that name themselves.
//! - [`Shelf`]: one `cinecut_effects::Library` of fonts, pictures and LUTs, kept between calls.
//!   A file is loaded under the reference of the file the project recorded, as it is on disk
//!   now: one that changed since (`IMAGE_CHANGED`, `FONT_CHANGED`: drawn as it is now) is loaded
//!   again.
//! - [`Compiled`]: definitions compiled once, by content.
//! - `inspect q=effects`.

use crate::fs::FsPolicy;
use crate::host::MAX_LUT_FILE;
use crate::{Engine, InspectReq, Reply, page};
use cinecut_effects::{Composer, Library, Planes, Rect, limits};
use cinecut_lang::fx::{Bound, Effect, Files, FxError, Place, font_ref, image_ref};
use cinecut_media::probe;
use cinecut_model::effect::EffectDef;
use cinecut_model::fx::{ImageFile, LutFile};
use cinecut_model::plan::Paint;
use cinecut_model::project::fnv1a64;
use cinecut_model::text::FontFile;
use cinecut_model::time::Time;
use serde_json::json;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Largest picture file a drawing or an effect reads.
pub const MAX_IMAGE_FILE: u64 = 32 << 20;
/// Files a [`Shelf`] holds before it starts again with only what is asked for.
const SHELF_FILES: usize = 256;
/// Compiled definitions kept before the table starts again.
const COMPILED: usize = 1_024;
/// Clips and drawings named per effect in the list of `inspect q=effects`.
const USES_SHOWN: usize = 6;

fn extension(p: &Path) -> String {
    p.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// At most `max` bytes of the file (one more tells that it is longer).
fn read_at_most(p: &Path, path: &str, max: u64) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(p)
        .map_err(|e| format!("cannot read '{path}': {e}"))?
        .len();
    let too_big = || format!("'{path}' is larger than {} bytes", max);
    if len > max {
        return Err(too_big());
    }
    let mut bytes = Vec::with_capacity(len as usize);
    std::fs::File::open(p)
        .and_then(|f| f.take(max + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("cannot read '{path}': {e}"))?;
    if bytes.len() as u64 > max {
        return Err(too_big());
    }
    Ok(bytes)
}

/// The text of a drawing template (`what` "an SVG file", extensions `["svg"]`) or a pack of
/// effects: allowed by the policy, with one of `extensions`, at most `max` bytes, UTF-8. `path` is
/// relative to the project folder or absolute.
pub fn read_text(
    fs: &FsPolicy,
    base: &Path,
    path: &str,
    max: usize,
    extensions: &[&str],
    what: &str,
) -> Result<String, String> {
    let p = fs.input(base, path)?;
    if !extensions.contains(&extension(&p).as_str()) {
        let list: Vec<String> = extensions.iter().map(|e| format!(".{e}")).collect();
        return Err(format!("'{path}' is not {what} ({})", list.join(" or ")));
    }
    let bytes = read_at_most(&p, path, max as u64)?;
    String::from_utf8(bytes).map_err(|e| format!("'{path}' is not UTF-8 text: {e}"))
}

/// A picture a drawing or an effect shows: PNG or JPEG, allowed by the policy, at most
/// [`MAX_IMAGE_FILE`] bytes and the pixels `cinecut_effects::image_size` accepts. Its canonical
/// path, fingerprint and size.
pub fn read_image(fs: &FsPolicy, base: &Path, path: &str) -> Result<ImageFile, String> {
    let p = fs.input(base, path)?;
    if !["png", "jpg", "jpeg"].contains(&extension(&p).as_str()) {
        return Err(format!(
            "'{path}' is not a PNG or JPEG picture (.png, .jpg or .jpeg)"
        ));
    }
    let bytes = read_at_most(&p, path, MAX_IMAGE_FILE).map_err(|e| {
        if e.ends_with(" bytes") {
            format!(
                "'{path}' is larger than {} MB; drawings take picture files of at most {} MB",
                MAX_IMAGE_FILE >> 20,
                MAX_IMAGE_FILE >> 20
            )
        } else {
            e
        }
    })?;
    let (width, height) =
        cinecut_effects::image_size(&bytes).map_err(|e| format!("'{path}': {e}"))?;
    Ok(ImageFile {
        fingerprint: probe::fingerprint(&p).map_err(|e| e.to_string())?,
        path: p.to_string_lossy().into_owned(),
        width,
        height,
    })
}

/// A file a library holds, by the reference drawings use for it.
enum Want<'a> {
    Image(&'a ImageFile),
    Font(&'a FontFile),
    Lut(&'a LutFile),
}

impl Want<'_> {
    fn reference(&self) -> String {
        match self {
            Want::Image(f) => image_ref(f),
            Want::Font(f) => font_ref(f),
            // The library finds a LUT by the fingerprint the project recorded.
            Want::Lut(f) => format!("lut:{}", f.fingerprint),
        }
    }

    fn path(&self) -> &str {
        match self {
            Want::Image(f) => &f.path,
            Want::Font(f) => &f.path,
            Want::Lut(f) => &f.path,
        }
    }

    fn what(&self) -> &'static str {
        match self {
            Want::Image(_) => "image",
            Want::Font(_) => "font",
            Want::Lut(_) => "LUT",
        }
    }
}

/// The fonts and pictures of drawings and effects, kept between calls. Each file is loaded under
/// the reference of the file the project recorded, as it is on disk now. A clone shares the
/// library; the first to load more then starts its own.
#[derive(Debug, Clone)]
pub struct Shelf {
    lib: Arc<Library>,
    /// Reference → fingerprint of the bytes loaded under it.
    loaded: HashMap<String, String>,
}

impl Default for Shelf {
    fn default() -> Self {
        Shelf::new()
    }
}

impl Shelf {
    pub fn new() -> Shelf {
        Shelf {
            lib: Arc::new(Library::new()),
            loaded: HashMap::new(),
        }
    }

    /// Files it holds besides the bundled fonts.
    pub fn len(&self) -> usize {
        self.loaded.len()
    }

    pub fn is_empty(&self) -> bool {
        self.loaded.is_empty()
    }

    /// The library, with every file of `images` and `fonts` loaded as it is now. A file is read
    /// only when it is new to the library or changed on disk since it was loaded. Paths go
    /// through the policy again (a project file may have been edited by hand).
    pub fn load(
        &mut self,
        fs: &FsPolicy,
        base: &Path,
        images: &[ImageFile],
        fonts: &[FontFile],
        luts: &[LutFile],
    ) -> Result<Arc<Library>, String> {
        let wants: Vec<Want> = (images.iter().map(Want::Image))
            .chain(fonts.iter().map(Want::Font))
            .chain(luts.iter().map(Want::Lut))
            .collect();
        let mut now: Vec<(PathBuf, String)> = Vec::with_capacity(wants.len());
        for w in &wants {
            let p = fs
                .input(base, w.path())
                .map_err(|e| format!("{} file '{}': {e}", w.what(), w.path()))?;
            let fp = probe::fingerprint(&p)
                .map_err(|e| format!("{} file '{}' is missing: {e}", w.what(), w.path()))?;
            now.push((p, fp));
        }
        let stale = |loaded: &HashMap<String, String>| -> Vec<usize> {
            (0..wants.len())
                .filter(|&i| loaded.get(&wants[i].reference()) != Some(&now[i].1))
                .collect()
        };
        let mut todo = stale(&self.loaded);
        if todo.is_empty() {
            return Ok(Arc::clone(&self.lib));
        }
        // A library still drawing elsewhere, or a full one, is replaced by one with only these.
        if Arc::get_mut(&mut self.lib).is_none() || self.loaded.len() + todo.len() > SHELF_FILES {
            self.lib = Arc::new(Library::new());
            self.loaded.clear();
            todo = stale(&self.loaded);
        }
        let Some(lib) = Arc::get_mut(&mut self.lib) else {
            return Err("the library of drawings is in use".into());
        };
        for i in todo {
            let (p, fp) = &now[i];
            let w = &wants[i];
            let added = match w {
                Want::Image(f) => read_at_most(p, &f.path, MAX_IMAGE_FILE)
                    .and_then(|bytes| lib.add_image(f, bytes)),
                Want::Font(f) => read_at_most(p, &f.path, limits::FONT_BYTES as u64)
                    .and_then(|bytes| lib.add_font(f, bytes)),
                Want::Lut(f) => read_at_most(p, &f.path, MAX_LUT_FILE)
                    .and_then(|bytes| {
                        String::from_utf8(bytes)
                            .map_err(|_| format!("'{}' is not a .cube LUT (not text)", f.path))
                    })
                    .and_then(|text| lib.add_lut(f, &text)),
            };
            if let Err(e) = added {
                // The library may hold part of it; it is not trusted again.
                self.loaded.remove(&w.reference());
                return Err(e);
            }
            self.loaded.insert(w.reference(), fp.clone());
        }
        Ok(Arc::clone(&self.lib))
    }

    /// Everything that would fail when drawing frame `at` of `bound`, without drawing, with the
    /// files it uses loaded first (`cinecut_effects::check`): the pictures and fonts it may use
    /// (`Bound::files`) and the LUTs of its definition (`Bound::luts`).
    pub fn check_frame(
        &mut self,
        fs: &FsPolicy,
        base: &Path,
        bound: &Bound,
        at: Time,
    ) -> Result<(), FxError> {
        let (images, fonts) = bound.files();
        let lib = self
            .load(fs, base, &images, &fonts, bound.luts())
            .map_err(|m| FxError::new(Place::default(), m))?;
        cinecut_effects::check(bound, &lib, at)
    }
}

/// The paints of a render made ready to draw: their pictures, fonts and LUTs loaded in one library,
/// as they are on disk now, and for each paint the key of its pictures.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub library: Arc<Library>,
    /// `Paint::key` → the key of its pictures.
    keys: HashMap<String, String>,
}

impl Prepared {
    /// The key of the pictures of `paint`, for caches: its own key, the renderer's version, and
    /// the current fingerprint of every file it draws with that changed since it was chosen (a
    /// changed picture is drawn as it is now and never reuses a picture of the old one). `None`
    /// for a paint that was not prepared.
    pub fn key(&self, paint: &Paint) -> Option<&str> {
        self.keys.get(&paint.key()).map(String::as_str)
    }
}

/// The painters of a render over cinecut-effects: a `Composer` per paint and size, over the
/// library its paints were prepared with.
pub struct FxPainters {
    prepared: Prepared,
}

impl FxPainters {
    pub fn new(prepared: Prepared) -> FxPainters {
        FxPainters { prepared }
    }

    /// The key of the pictures of `paint` (`Prepared::key`); one that was not prepared gets a
    /// key no picture has.
    pub fn key(&self, paint: &Paint) -> String {
        match self.prepared.key(paint) {
            Some(k) => format!("fx-{k}"),
            None => format!("unprepared-{}", fnv1a64(paint.key().as_bytes())),
        }
    }
}

impl cinecut_media::Painters for FxPainters {
    fn painter(
        &self,
        paint: &Paint,
        size: (u32, u32),
        alpha: bool,
    ) -> Result<Box<dyn cinecut_media::Painter + '_>, String> {
        let library = Arc::clone(&self.prepared.library);
        let composer = Composer::new(paint, library, size, alpha).map_err(|e| e.to_string())?;
        Ok(Box::new(FxPainter(composer)))
    }

    fn key(&self, paint: &Paint) -> String {
        FxPainters::key(self, paint)
    }
}

struct FxPainter(Composer);

impl cinecut_media::Painter for FxPainter {
    fn paint(
        &self,
        n: i64,
        picture: Option<cinecut_media::Picture>,
        out: &mut [u8],
    ) -> Result<(), String> {
        let picture = picture.map(|p| cinecut_effects::Picture {
            planes: Planes {
                w: p.w,
                h: p.h,
                data: p.yuv,
                alpha: p.alpha,
            },
            inside: Rect {
                x: p.inside.x,
                y: p.inside.y,
                w: p.inside.w,
                h: p.inside.h,
            },
        });
        self.0.paint(n, picture, out).map_err(|e| e.to_string())
    }
}

impl Shelf {
    /// Loads the files of `paints` (see `Paint::files`) and keys their pictures. Every file
    /// must exist: a missing one is an error here, as in lint.
    pub fn prepare<'p>(
        &mut self,
        fs: &FsPolicy,
        base: &Path,
        paints: impl IntoIterator<Item = &'p Paint>,
    ) -> Result<Prepared, String> {
        let mut images: Vec<ImageFile> = Vec::new();
        let mut fonts: Vec<FontFile> = Vec::new();
        let mut luts: Vec<LutFile> = Vec::new();
        let mut now: HashMap<String, String> = HashMap::new();
        let mut current = |path: &str, what: &str| -> Result<String, String> {
            if let Some(fp) = now.get(path) {
                return Ok(fp.clone());
            }
            let fp = fs
                .input(base, path)
                .and_then(|p| probe::fingerprint(&p).map_err(|e| e.to_string()))
                .map_err(|e| format!("{what} file '{path}' is missing: {e}"))?;
            now.insert(path.to_string(), fp.clone());
            Ok(fp)
        };
        let mut keys = HashMap::new();
        for paint in paints {
            let files = paint.files();
            let mut changed: Vec<(&str, String)> = Vec::new();
            let recorded = (files
                .images
                .iter()
                .map(|f| (&f.path, &f.fingerprint, "image")))
            .chain(
                files
                    .fonts
                    .iter()
                    .map(|f| (&f.path, &f.fingerprint, "font")),
            )
            .chain(files.luts.iter().map(|f| (&f.path, &f.fingerprint, "LUT")));
            for (path, fingerprint, what) in recorded {
                let fp = current(path, what)?;
                if &fp != fingerprint {
                    changed.push((fingerprint.as_str(), fp));
                }
            }
            changed.sort();
            let own = paint.key();
            let key = json!([own, cinecut_effects::RENDERER_VERSION, changed]);
            keys.insert(own, format!("{:016x}", fnv1a64(key.to_string().as_bytes())));
            for f in files.images {
                if !images.contains(&f) {
                    images.push(f);
                }
            }
            for f in files.fonts {
                if !fonts.contains(&f) {
                    fonts.push(f);
                }
            }
            for f in files.luts {
                if !luts.contains(&f) {
                    luts.push(f);
                }
            }
        }
        let library = self.load(fs, base, &images, &fonts, &luts)?;
        Ok(Prepared { library, keys })
    }
}

/// Definitions compiled once, by their content (source and stored files).
#[derive(Debug, Clone, Default)]
pub struct Compiled {
    map: HashMap<u64, Result<Effect, FxError>>,
}

impl Compiled {
    /// The compiled definition, or why it does not compile.
    pub fn effect(&mut self, def: &EffectDef) -> Result<Effect, FxError> {
        let key = fnv1a64(serde_json::to_string(def).unwrap_or_default().as_bytes());
        if let Some(r) = self.map.get(&key) {
            return r.clone();
        }
        let files = Files {
            drawings: &def.drawings,
            images: &def.images,
            fonts: &def.fonts,
            luts: &def.luts,
        };
        let r = Effect::compile(&def.source, &files);
        if self.map.len() >= COMPILED {
            self.map.clear();
        }
        self.map.insert(key, r.clone());
        r
    }
}

/// `name(a, b="x")`: the parameters, with defaults as written.
fn signature(name: &str, fx: &Result<Effect, FxError>) -> String {
    match fx {
        Ok(fx) => {
            let params: Vec<String> = (fx.params().iter())
                .map(|p| match &p.default {
                    Some(d) => format!("{}={d}", p.name),
                    None => p.name.clone(),
                })
                .collect();
            format!("{name}({})", params.join(", "))
        }
        Err(e) => format!("{name}: does not compile ({e})"),
    }
}

/// `a, b, c +4 more`.
fn some(ids: &[&str], max: usize) -> String {
    let mut t = ids[..ids.len().min(max)].join(", ");
    if ids.len() > max {
        t.push_str(&format!(" +{} more", ids.len() - max));
    }
    t
}

impl Engine {
    /// `inspect q=effects`: every definition with its parameters and uses; with `id=` one
    /// definition with its source and files.
    pub(crate) fn inspect_effects(&mut self, req: &InspectReq) -> Reply {
        let p = Arc::clone(self.session.project());
        let uses = |name: &str| -> (Vec<&str>, Vec<&str>) {
            let clips = (p.clips.values())
                .filter(|c| c.fx.iter().any(|u| u.effect == name))
                .map(|c| c.id.as_str())
                .collect();
            let drawings = (p.assets.values())
                .filter(|a| a.drawing.as_deref().and_then(|d| d.effect()) == Some(name))
                .map(|a| a.id.as_str())
                .collect();
            (clips, drawings)
        };
        let uses_text = |fx: &Result<Effect, FxError>, clips: &[&str], drawings: &[&str]| {
            let kind = match fx {
                Ok(fx) if fx.uses_picture() => "on clips",
                Ok(_) => "a drawing",
                Err(_) => "",
            };
            let mut used: Vec<String> = Vec::new();
            if !clips.is_empty() {
                used.push(some(clips, USES_SHOWN));
            }
            if !drawings.is_empty() {
                used.push(format!("drawn as {}", some(drawings, USES_SHOWN)));
            }
            let used = if used.is_empty() {
                "unused".to_string()
            } else {
                used.join("; ")
            };
            if kind.is_empty() {
                used
            } else {
                format!("{kind}: {used}")
            }
        };
        if let Some(id) = req.id.as_deref() {
            let Some(def) = p.effects.get(id) else {
                let known: Vec<&str> = p.effects.keys().map(String::as_str).collect();
                return Reply::err(format!(
                    "ERR no effect '{id}' (effects: {})",
                    if known.is_empty() {
                        "none".into()
                    } else {
                        known.join(", ")
                    }
                ));
            };
            let fx = self.compiled.effect(def);
            let (clips, drawings) = uses(id);
            let mut t = format!(
                "{} — {}",
                signature(id, &fx),
                uses_text(&fx, &clips, &drawings)
            );
            let mut files: Vec<String> = (def.drawings.iter())
                .map(|(k, s)| format!("drawing {k} ({} bytes, kept in the project)", s.len()))
                .collect();
            files.extend(
                def.images
                    .iter()
                    .map(|(k, f)| format!("image {k} = {}", f.path)),
            );
            files.extend(
                (def.fonts.iter()).map(|(k, f)| format!("font {k} = {} ({})", f.path, f.name)),
            );
            files.extend(
                def.luts
                    .iter()
                    .map(|(k, f)| format!("lut {k} = {}", f.path)),
            );
            if !files.is_empty() {
                t.push_str(&format!("\nfiles: {}", files.join("; ")));
            }
            t.push_str(&format!("\nsource:\n{}", def.source));
            let params: Vec<serde_json::Value> = match &fx {
                Ok(fx) => (fx.params().iter())
                    .map(|p| json!({ "name": p.name, "default": p.default }))
                    .collect(),
                Err(_) => Vec::new(),
            };
            let data = json!({
                "effect": id,
                "params": params,
                "error": fx.as_ref().err().map(|e| e.to_string()),
                "clips": clips,
                "drawings": drawings,
                "source": def.source,
                "drawing_files": def.drawings,
            });
            return Reply::ok(t).with_data(data);
        }
        let limit = req.limit.unwrap_or(50).clamp(1, 500);
        let offset = req.offset.unwrap_or(0);
        let mut lines = Vec::new();
        for (name, def) in p.effects.iter().skip(offset).take(limit) {
            let fx = self.compiled.effect(def);
            let (clips, drawings) = uses(name);
            lines.push(format!(
                "{} — {}",
                signature(name, &fx),
                uses_text(&fx, &clips, &drawings)
            ));
        }
        let mut t = page("effects", p.effects.len(), offset, lines);
        if !p.effects.is_empty() {
            t.push_str("\n(id=NAME shows a definition's source)");
        }
        Reply::ok(t)
    }
}
