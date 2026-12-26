//! Media-aware lint: structural validation plus checks that need the filesystem or cached
//! analysis (missing/changed sources, black or frozen frames, clipping, very quiet audio,
//! cuts inside spoken words, captions that a speech check does not confirm). Analysis-based
//! checks only run for assets that have been analyzed, transcribed or checked; nothing is
//! inferred.

use crate::cache::Cache;
use cinecut_media::fonts::Fonts;
use cinecut_model::project::{PlacedKind, Project};
use cinecut_model::text::TextStyle;
use cinecut_model::time::Time;
use cinecut_model::transcript;
use cinecut_model::validate::{self, Diagnostic, Severity};
use cinecut_perception::text::{self, Font};
use cinecut_perception::video::BLURRY_LIMIT;
use std::collections::HashMap;
use std::path::Path;

fn overlap(a: (Time, Time), b: (Time, Time)) -> Option<(Time, Time)> {
    let s = a.0.max(b.0);
    let e = a.1.min(b.1);
    (e > s).then_some((s, e))
}

/// Titles whose font height is below this fraction of the shorter side of the frame (its
/// height, or the width of a vertical one) trigger `TEXT_TOO_SMALL`.
pub const TEXT_MIN_SIZE: f64 = 0.035;

/// A cut must lie at least this far inside a word to be reported (word times are estimates).
pub const WORD_CUT_MARGIN: Time = Time(35_280_000);

/// The font of a title or of the subtitles; a file that changed since it was chosen is a
/// warning, one that cannot be used any more an error (and no font). `prints`: the fingerprint
/// of each font file, read once in a lint (titles often share one).
fn text_font<'f>(
    fonts: &'f mut Fonts,
    prints: &mut HashMap<String, Option<String>>,
    style: &TextStyle,
    object: &str,
    out: &mut Vec<Diagnostic>,
) -> Option<&'f Font> {
    let font = fonts.get(style);
    if let Some(f) = &style.look.font {
        let print = prints
            .entry(f.path.clone())
            .or_insert_with(|| cinecut_media::probe::fingerprint(Path::new(&f.path)).ok());
        let bad = match &font {
            Err(e) => Some((Severity::Error, "MISSING_FONT", e.clone())),
            Ok(_) => (print.as_deref() != Some(&f.fingerprint))
            .then(|| {
                (
                    Severity::Warn,
                    "FONT_CHANGED",
                    format!(
                        "font file '{}' ({}) changed since it was chosen; it is drawn as it is now — run the statement again to accept it",
                        f.path, f.name
                    ),
                )
            }),
        };
        if let Some((severity, code, msg)) = bad {
            out.push(Diagnostic::new(severity, code, object, msg));
        }
    }
    font.ok()
}

/// The images, fonts and LUTs that shown drawings and effects name. Missing is an error; a
/// changed image or font a warning (it is drawn as it is now), a changed LUT an error, with the
/// codes of title fonts and clip LUTs.
fn drawn_files(p: &Project, out: &mut Vec<Diagnostic>) {
    use cinecut_model::effect::{FileKind, named_files};
    for f in named_files(p) {
        let path = Path::new(&f.path);
        let font = f
            .name
            .as_deref()
            .map(|n| format!(" ({n})"))
            .unwrap_or_default();
        let (missing, changed, what, severity) = match f.kind {
            FileKind::Image => ("MISSING_IMAGE", "IMAGE_CHANGED", "image", Severity::Warn),
            FileKind::Font => ("MISSING_FONT", "FONT_CHANGED", "font", Severity::Warn),
            FileKind::Lut => ("MISSING_LUT", "LUT_CHANGED", "LUT", Severity::Error),
        };
        let what = format!("{what} file");
        if !path.is_file() {
            out.push(Diagnostic::new(
                Severity::Error,
                missing,
                f.object,
                format!("{what} '{}'{font} is missing", f.path),
            ));
        } else if cinecut_media::probe::fingerprint(path).ok().as_deref() != Some(&f.fingerprint) {
            let then = if severity == Severity::Warn {
                "it is drawn as it is now — run the statement again to accept it"
            } else {
                "run the statement that names it again to use it as it is now"
            };
            out.push(Diagnostic::new(
                severity,
                changed,
                f.object,
                format!(
                    "{what} '{}'{font} changed since it was chosen; {then}",
                    f.path
                ),
            ));
        }
    }
}

/// `TEXT_MISSING_GLYPHS` for the characters of `text` the font cannot draw.
fn missing_glyphs(text: &str, font: &Font, object: &str) -> Option<Diagnostic> {
    let missing = text::missing_glyphs(text, font);
    (!missing.is_empty()).then(|| {
        let list: Vec<String> = missing.iter().map(|c| format!("'{c}'")).collect();
        Diagnostic::new(
            Severity::Warn,
            "TEXT_MISSING_GLYPHS",
            object,
            format!(
                "the font ({}) has no glyph for {}; it renders as an empty box",
                font.name(),
                list.join(" ")
            ),
        )
    })
}

/// `transcript_key` is the configured transcriber's cache key; without one, transcripts are
/// not consulted. `tonemap` says whether the media backend can tone-map HDR (`None`: no
/// backend, nothing is said). Drawings and effects are judged by the engine (`fx_lint`).
pub fn lint(
    p: &Project,
    cache: &Cache,
    transcript_key: Option<&str>,
    tonemap: Option<bool>,
) -> Vec<Diagnostic> {
    let mut out = checks(p, cache, transcript_key, tonemap);
    validate::apply_policy(p, &mut out);
    out
}

/// The findings of [`lint`] before the project's lint policy is applied, so that others can
/// be added first.
pub fn checks(
    p: &Project,
    cache: &Cache,
    transcript_key: Option<&str>,
    tonemap: Option<bool>,
) -> Vec<Diagnostic> {
    let mut out = validate::validate(p);
    // HDR sources shown on a video track.
    let mut shown: Vec<&str> = p
        .layout()
        .iter()
        .filter_map(|x| match &x.kind {
            PlacedKind::Clip { asset, .. } => p.assets.get(asset).map(|a| a.id.as_str()),
            _ => None,
        })
        .collect();
    let overlays = p.overlay_layout();
    shown.extend(overlays.iter().map(|o| o.asset.as_str()));
    shown.sort_unstable();
    shown.dedup();
    for id in shown {
        let a = &p.assets[id];
        let Some(t) = cinecut_model::plan::source_picture(a).hdr else {
            continue;
        };
        match tonemap {
            Some(false) => out.push(Diagnostic::new(
                Severity::Error,
                "HDR_UNSUPPORTED",
                a.id.clone(),
                format!(
                    "'{}' is HDR ({t}); this FFmpeg build lacks the zscale (libzimg) filter needed to tone-map it to SDR, so it cannot be rendered — use an FFmpeg built with libzimg",
                    a.file_name()
                ),
            )),
            Some(true) => out.push(Diagnostic::new(
                Severity::Info,
                "HDR_TONEMAPPED",
                a.id.clone(),
                format!("'{}' is HDR ({t}); renders tone-map it to SDR BT.709 (Hable curve)", a.file_name()),
            )),
            None => {}
        }
    }
    // LUTs of the whole frame and of the clips on video tracks.
    let mut looks: Vec<(String, &cinecut_model::look::Lut)> = Vec::new();
    if let Some(l) = p.settings.look.as_ref().and_then(|l| l.lut.as_ref()) {
        looks.push(("settings".into(), l));
    }
    let mut used: Vec<&str> = p
        .layout()
        .iter()
        .filter_map(|x| match &x.kind {
            PlacedKind::Clip { clip, .. } => p.clips.get(clip).map(|c| c.id.as_str()),
            _ => None,
        })
        .collect();
    used.extend(
        overlays
            .iter()
            .filter_map(|o| p.clips.get(&o.clip).map(|c| c.id.as_str())),
    );
    used.sort_unstable();
    used.dedup();
    for id in used {
        if let Some(l) = p.clips[id].look.as_ref().and_then(|l| l.lut.as_ref()) {
            looks.push((id.to_string(), l));
        }
    }
    for (object, l) in looks {
        let path = Path::new(&l.path);
        if !path.is_file() {
            out.push(Diagnostic::new(
                Severity::Error,
                "MISSING_LUT",
                object,
                format!("LUT file '{}' is missing", l.path),
            ));
        } else if cinecut_media::probe::fingerprint(path).ok().as_deref() != Some(&l.fingerprint) {
            out.push(Diagnostic::new(
                Severity::Error,
                "LUT_CHANGED",
                object,
                format!(
                    "LUT file '{}' changed since it was chosen; run lut(\"...\") again to use it as it is now",
                    l.path
                ),
            ));
        }
    }
    // Heavy sources on video tracks without a proxy.
    let layout = p.layout();
    let mut heavy: Vec<&str> = layout
        .iter()
        .filter_map(|x| match &x.kind {
            PlacedKind::Clip { asset, .. } => Some(asset.as_str()),
            _ => None,
        })
        .chain(overlays.iter().map(|o| o.asset.as_str()))
        .collect();
    heavy.sort_unstable();
    heavy.dedup();
    for id in heavy {
        let Some(a) = p.assets.get(id) else { continue };
        let proxy = cache.media_path(&a.fingerprint).join(format!(
            "proxy-v{}.mp4",
            cinecut_media::proxy::PROXY_VERSION
        ));
        if crate::proxy::is_heavy(a) && !proxy.is_file() {
            out.push(Diagnostic::new(
                Severity::Info,
                "HEAVY_SOURCE",
                a.id.clone(),
                format!("'{}' is heavy to decode; inspect q=proxy id={} makes a 720p proxy for watch, analysis and previews (exports keep the original)", a.file_name(), a.id),
            ));
        }
    }
    // Drawings have no file; the files they name are checked below.
    for a in p.assets.values().filter(|a| !a.is_drawn()) {
        let path = Path::new(&a.path);
        if !path.is_file() {
            out.push(Diagnostic::new(
                Severity::Error,
                "MISSING_MEDIA",
                a.id.clone(),
                format!("source file '{}' is missing", a.path),
            ));
            continue;
        }
        if cache.unchanged(path, &a.fingerprint) == Some(false) {
            out.push(Diagnostic::new(
                Severity::Error,
                "SOURCE_CHANGED",
                a.id.clone(),
                format!(
                    "'{}' changed on disk since import; re-run {}= load(\"...\") to refresh it",
                    a.file_name(),
                    a.id
                ),
            ));
        }
    }
    drawn_files(p, &mut out);
    let fps = p.settings.fps;
    for placed in p.layout() {
        let PlacedKind::Clip {
            clip,
            asset,
            src_in,
            src_out,
            speed,
        } = &placed.kind
        else {
            continue;
        };
        let Some(a) = p.assets.get(asset) else {
            continue;
        };
        let Some(c) = p.clips.get(clip) else { continue };
        let tl0 = fps.frames_to_time(placed.start);
        let to_tl = |t: Time| tl0.saturating_add(speed.timeline(t.saturating_sub(*src_in)));
        let src = (*src_in, *src_out);
        if let (false, Some(_), Some(t)) = (
            c.mute,
            a.media.audio.as_ref(),
            transcript_key.and_then(|k| cache.transcript(&a.fingerprint, k)),
        ) {
            for (edge, at) in [("starts", *src_in), ("ends", *src_out)] {
                if let Some(w) = transcript::word_cut_at(&t.words, at, WORD_CUT_MARGIN) {
                    let (s, e) = (w.start.max(*src_in), w.end.min(*src_out));
                    out.push(
                        Diagnostic::new(
                            Severity::Warn,
                            "CUT_IN_SPEECH",
                            clip.clone(),
                            format!(
                                "{edge} inside the spoken word \"{}\" ({}-{} in {}); move the cut to a pause",
                                w.text,
                                w.start.clock_short(),
                                w.end.clock_short(),
                                a.id
                            ),
                        )
                        .at(to_tl(s), to_tl(e)),
                    );
                }
            }
        }
        if let Some(v) = cache.video(&a.fingerprint) {
            for shot in &v.shots {
                let Some(sh) = shot.sharpness.filter(|s| *s < BLURRY_LIMIT) else {
                    continue;
                };
                if let Some((s, e)) = overlap(src, (shot.start, shot.end)) {
                    out.push(
                        Diagnostic::new(
                            Severity::Warn,
                            "BLURRY_SHOT",
                            clip.clone(),
                            format!(
                                "shot {} of {} (source {}-{}) measures sharpness {sh:.0} (Laplacian variance of its representative frame at 320 px; below {BLURRY_LIMIT:.0}, as for a strong blur)",
                                shot.n,
                                a.id,
                                shot.start.clock_short(),
                                shot.end.clock_short()
                            ),
                        )
                        .at(to_tl(s), to_tl(e)),
                    );
                }
            }
            for r in &v.black {
                if let Some((s, e)) = overlap(src, *r) {
                    out.push(
                        Diagnostic::new(
                            Severity::Warn,
                            "BLACK_FRAMES",
                            clip.clone(),
                            format!(
                                "{} of black frames from {} at source {}",
                                e.saturating_sub(s),
                                a.id,
                                s.clock_short()
                            ),
                        )
                        .at(to_tl(s), to_tl(e)),
                    );
                }
            }
            for r in &v.frozen {
                if let Some((s, e)) = overlap(src, *r) {
                    out.push(
                        Diagnostic::new(
                            Severity::Warn,
                            "FROZEN_FRAMES",
                            clip.clone(),
                            format!(
                                "{} of frozen picture from {} at source {}",
                                e.saturating_sub(s),
                                a.id,
                                s.clock_short()
                            ),
                        )
                        .at(to_tl(s), to_tl(e)),
                    );
                }
            }
        }
        if c.mute || a.media.audio.is_none() {
            continue;
        }
        if let Some(au) = cache.audio(&a.fingerprint) {
            let (peak, rms, clipped) = au.range_levels(src.0, src.1);
            let gained_peak = peak + c.gain_db as f32;
            if clipped > 0 || gained_peak > 0.0 {
                out.push(
                    Diagnostic::new(
                        Severity::Warn,
                        "AUDIO_CLIPPING",
                        clip.clone(),
                        format!("peak {gained_peak:.1} dBFS after gain ({clipped} clipped windows in the source); lower volume()"),
                    )
                    .at(to_tl(src.0), to_tl(src.1)),
                );
            }
            let gained_rms = rms + c.gain_db as f32;
            if gained_rms > -9.0 && clipped == 0 && gained_peak <= 0.0 {
                out.push(
                    Diagnostic::new(
                        Severity::Warn,
                        "LOUD_AUDIO",
                        clip.clone(),
                        format!(
                            "mean level {gained_rms:.1} dBFS is excessively loud; lower volume()"
                        ),
                    )
                    .at(to_tl(src.0), to_tl(src.1)),
                );
            }
            if gained_rms < -50.0 {
                out.push(
                    Diagnostic::new(Severity::Warn, "QUIET_AUDIO", clip.clone(), format!("mean level {gained_rms:.1} dBFS is very quiet; raise volume() or mute it intentionally"))
                        .at(to_tl(src.0), to_tl(src.1)),
                );
            }
        }
    }
    // Titles: size, the 90 % title-safe area (at the project resolution), glyphs.
    let frame = (p.settings.width, p.settings.height);
    let mut fonts = Fonts::default();
    let mut prints = HashMap::new();
    for x in p.title_layout() {
        let t = &p.titles[&x.title];
        let (s, e) = (
            fps.frames_to_time(x.start),
            fps.frames_to_time(x.start + x.frames),
        );
        let short = frame.0.min(frame.1);
        let size = t.style.size * frame.1 as f64 / short as f64;
        if size < TEXT_MIN_SIZE {
            out.push(
                Diagnostic::new(
                    Severity::Warn,
                    "TEXT_TOO_SMALL",
                    t.id.clone(),
                    format!(
                        "font height {:.1}% of the shorter side of the frame ({:.0} px at {}p) is below {:.1}%; hard to read on small screens",
                        size * 100.0,
                        t.style.size * frame.1 as f64,
                        short,
                        TEXT_MIN_SIZE * 100.0
                    ),
                )
                .at(s, e),
            );
        }
        let Some(font) = text_font(&mut fonts, &mut prints, &t.style, &t.id, &mut out) else {
            continue;
        };
        let (_, bx, by, bw, bh) = text::title_layout(&t.text, t.pos, &t.style, font, frame);
        let (fw, fh) = (frame.0 as f64, frame.1 as f64);
        if (bx as f64) < fw * 0.05
            || (by as f64) < fh * 0.05
            || (bx + bw as i64) as f64 > fw * 0.95
            || (by + bh as i64) as f64 > fh * 0.95
        {
            out.push(
                Diagnostic::new(
                    Severity::Warn,
                    "TEXT_OUTSIDE_SAFE_AREA",
                    t.id.clone(),
                    format!(
                        "text box at ({bx}, {by}) size {bw}x{bh} leaves the 90% title-safe area of {}x{}; move it inward or shorten it",
                        frame.0, frame.1
                    ),
                )
                .at(s, e),
            );
        }
        out.extend(missing_glyphs(&t.text, font, &t.id).map(|d| d.at(s, e)));
    }
    if let Some(st) = &p.subtitles {
        if st.burn
            && let Some(font) = text_font(&mut fonts, &mut prints, &st.style, "subtitles", &mut out)
        {
            let all: String = st.cues.iter().map(|c| c.text.as_str()).collect();
            out.extend(missing_glyphs(&all, font, "subtitles"));
        }
        for (i, c) in st.cues.iter().enumerate() {
            if let Some(why) = cinecut_model::subtitle::overflow(c) {
                out.push(
                    Diagnostic::new(
                        Severity::Warn,
                        "SUBTITLE_OVERFLOW",
                        format!("cue{}", i + 1),
                        format!("\"{}\": {why}", c.text.replace('\n', " / ")),
                    )
                    .at(c.start, c.end),
                );
            }
        }
    }
    if let Some(key) = transcript_key {
        out.extend(crate::hearing::lint_subtitles(p, cache, key));
    }
    if let Some(t) = p.settings.loudness
        && let Some(l) = cache
            .loudness("render", &p.content_id())
            .and_then(|r| r.lufs)
    {
        let off = l as f64 - t;
        if off.abs() > 1.0 {
            out.push(Diagnostic::new(
                    Severity::Warn,
                    "LOUDNESS_OFF_TARGET",
                    "timeline",
                    format!(
                        "the last full render measured {l:.1} LUFS, {off:+.1} LU from the {t} LUFS target; the -1 dBFS peak limit caps loud mixes (lower the target or the loudest parts)"
                    ),
                ));
        }
    }
    out
}
