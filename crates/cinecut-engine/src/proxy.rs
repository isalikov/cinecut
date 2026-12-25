//! Proxies of heavy sources, built on request (`inspect q=proxy id=`) and cached by content
//! fingerprint: once one exists, analysis, `watch` of the source and previews read it, final
//! renders read the original (`cinecut_media::proxy`).

use crate::{Engine, Reply};
use cinecut_core::Project;
use cinecut_core::plan::{RenderPlan, SegmentSource, SourcePicture, source_picture};
use cinecut_core::project::Asset;
use cinecut_media::CancelToken;
use cinecut_media::proxy::{PROXY_VERSION, make_proxy, proxy_size};
use std::path::PathBuf;

/// A source is heavy — worth a proxy — above 1920x1080 or above 8 bits per sample. A drawing
/// never is: it has no file to decode.
pub fn is_heavy(a: &Asset) -> bool {
    !a.is_drawn()
        && a.media.video.as_ref().is_some_and(|v| {
            v.display_width as u64 * v.display_height as u64 > 1920 * 1080
                || v.pix_fmt
                    .as_deref()
                    .is_some_and(|f| f.contains("10") || f.contains("12"))
        })
}

impl Engine {
    fn proxy_file(&self, fingerprint: &str) -> PathBuf {
        self.cache
            .media_path(fingerprint)
            .join(format!("proxy-v{PROXY_VERSION}.mp4"))
    }

    /// The asset's proxy, when it has been built (never for a drawing).
    pub fn proxy_of(&self, a: &Asset) -> Option<PathBuf> {
        if a.is_drawn() {
            return None;
        }
        let p = self.proxy_file(&a.fingerprint);
        p.is_file().then_some(p)
    }

    /// `inspect q=proxy id=`: build the asset's proxy (or report the one there is).
    pub(crate) fn inspect_proxy(&mut self, id: Option<&str>, cancel: &CancelToken) -> Reply {
        let p = self.project();
        let Some(a) = id.and_then(|id| p.assets.get(id)).cloned() else {
            return Reply::err(format!(
                "ERR proxy needs id=<asset> (assets: {})",
                p.assets.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        };
        if a.is_drawn() {
            return Reply::err(format!(
                "ERR '{}' is a drawing: Cinecut draws it at the size of each render, so it needs no proxy",
                a.id
            ));
        }
        let Some(v) = a.media.video.clone() else {
            return Reply::err(format!("ERR '{}' has no video", a.id));
        };
        let display = (v.display_width, v.display_height);
        let (w, h) = proxy_size(display);
        if let Some(path) = self.proxy_of(&a) {
            return Reply::ok(format!(
                "proxy of '{}' exists ({w}x{h}, {}): watch, analysis and previews use it; exports use the original",
                a.id,
                path.display()
            ));
        }
        let out = self.proxy_file(&a.fingerprint);
        if let Some(dir) = out.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            return Reply::err(format!("ERR cannot create '{}': {e}", dir.display()));
        }
        let backend = match self.need_backend() {
            Ok(b) => b,
            Err(e) => return Reply::err(format!("ERR {e}")),
        };
        let t0 = std::time::Instant::now();
        match make_proxy(
            backend,
            std::path::Path::new(&a.path),
            &source_picture(&a),
            display,
            a.video_duration(),
            &out,
            cancel,
        ) {
            Ok(()) => {
                let mb = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0) as f64 / 1e6;
                Reply::ok(format!(
                    "proxy of '{}' built: {}x{} -> {w}x{h} H.264, {mb:.1} MB in {:.1} s. watch, analysis and previews use it from now on; exports use the original",
                    a.id,
                    display.0,
                    display.1,
                    t0.elapsed().as_secs_f64()
                ))
            }
            Err(e) => Reply::err(format!("ERR proxy of '{}' failed: {e}", a.id)),
        }
    }

    /// Point a preview plan's sources at their proxies (already converted: no picture
    /// conversion left). Returns how many inputs read a proxy.
    pub(crate) fn use_proxies(&self, p: &Project, plan: &mut RenderPlan) -> usize {
        let mut n = 0;
        for seg in &mut plan.segments {
            if let SegmentSource::Media {
                asset,
                path,
                picture,
                ..
            } = &mut seg.source
                && let Some(proxy) = p.assets.get(asset).and_then(|a| self.proxy_of(a))
            {
                *path = proxy.to_string_lossy().into_owned();
                *picture = SourcePicture::default();
                n += 1;
            }
        }
        for o in &mut plan.overlays {
            let asset = p.clips.get(&o.clip).and_then(|c| p.assets.get(&c.asset));
            if let Some(proxy) = asset.and_then(|a| self.proxy_of(a)) {
                o.path = proxy.to_string_lossy().into_owned();
                o.picture = SourcePicture::default();
                n += 1;
            }
        }
        n
    }
}
