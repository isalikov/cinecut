//! Proxies of heavy sources, built on request (`inspect q=proxy id=`) and cached by content
//! fingerprint: once one exists, analysis, `watch` of the source and previews read it, final
//! renders read the original (`cinecut_media::proxy`).

use crate::{Engine, Reply};
use cinecut_media::CancelToken;
use cinecut_media::proxy::{PROXY_VERSION, make_proxy, proxy_size};
use cinecut_model::Project;
use cinecut_model::plan::{RenderPlan, SegmentSource, SourcePicture, source_picture};
use cinecut_model::project::Asset;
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
    /// conversion left), those of its paints too: their inputs get the proxy's size and a
    /// fingerprint that says it is a proxy, so that a picture painted from a proxy has a key of
    /// its own and never stands in for one painted from the original. Returns how many inputs
    /// read a proxy.
    pub(crate) fn use_proxies(&self, p: &Project, plan: &mut RenderPlan) -> usize {
        for paint in plan.paints_mut() {
            for input in &mut paint.inputs {
                if let Some(proxy) = p.assets.get(&input.asset).and_then(|a| self.proxy_of(a)) {
                    input.path = proxy.to_string_lossy().into_owned();
                    input.picture = SourcePicture::default();
                    input.size = proxy_size(input.size);
                    input.fingerprint = format!("proxy-{}:{}", input.size.1, input.fingerprint);
                }
            }
        }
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
                // The crop is cut in pixels of the picture read: the proxy's. A painted
                // overlay's picture is the frame's size and stays.
                if o.paint.is_none() {
                    o.src_size = proxy_size(o.src_size);
                }
                n += 1;
            }
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use crate::fs::FsPolicy;
    use crate::{Config, Engine};
    use cinecut_model::Project;
    use cinecut_model::effect::{EffectDef, EffectUse};
    use cinecut_model::project::{Asset, Clip, Item, drawn_media};
    use cinecut_model::time::Time;
    use std::collections::BTreeMap;

    #[test]
    fn a_picture_painted_from_a_proxy_has_a_key_of_its_own() {
        let dir = std::env::temp_dir().join(format!("cinecut-proxy-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let e = Engine::new(Config {
            fs: FsPolicy::new(std::slice::from_ref(&dir)).expect("policy"),
            cache_dir: dir.join(".cache"),
            project: None,
            base_dir: dir.clone(),
        })
        .expect("engine");
        let mut p = Project::new("proxies");
        (p.settings.width, p.settings.height) = (3840, 2160);
        let footage = Asset {
            id: "uhd".into(),
            path: dir.join("uhd.mov").to_string_lossy().into_owned(),
            fingerprint: "fp-uhd".into(),
            media: drawn_media(&p.settings, Time::from_secs(10)),
            drawing: None,
        };
        p.assets.insert("uhd".into(), footage.clone());
        p.effects.insert(
            "soft".into(),
            EffectDef::new("effect soft() {\n  picture | opacity(0.5)\n}"),
        );
        let mut c = Clip::new("c", "uhd", Time::ZERO, Time::from_secs(1));
        c.fx = vec![EffectUse::new("soft", BTreeMap::new())];
        p.clips.insert("c".into(), c);
        p.main_track_mut().items = vec![Item::Clip { clip: "c".into() }];
        let plan = cinecut_model::plan::plan(&p, None).expect("a plan");
        let key = |plan: &cinecut_model::plan::RenderPlan| plan.paints().map(|x| x.key()).next();

        // No proxy: nothing changes.
        let mut same = plan.clone();
        assert_eq!(e.use_proxies(&p, &mut same), 0);
        assert_eq!(same, plan);

        let proxy = e.proxy_file(&footage.fingerprint);
        std::fs::create_dir_all(proxy.parent().expect("a folder")).expect("cache");
        std::fs::write(&proxy, b"a proxy").expect("proxy");
        let mut from_proxy = plan.clone();
        assert_eq!(e.use_proxies(&p, &mut from_proxy), 1);
        let input = &from_proxy.paints().next().expect("a paint").inputs[0];
        assert_eq!(input.path, proxy.to_string_lossy());
        assert_eq!(input.size, (1280, 720));
        assert_eq!(input.fingerprint, "proxy-720:fp-uhd");
        assert_ne!(
            key(&from_proxy),
            key(&plan),
            "a picture painted from a proxy never stands in for one from the original"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
