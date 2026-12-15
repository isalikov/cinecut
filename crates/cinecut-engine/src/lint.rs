//! Media-aware lint: structural validation plus checks that need the filesystem or cached
//! analysis (missing/changed sources, black or frozen frames, clipping, very quiet audio,
//! cuts inside spoken words). Analysis-based checks only run for assets that have been
//! analyzed or transcribed; nothing is inferred.

use crate::cache::Cache;
use cinecut_core::project::{PlacedKind, Project};
use cinecut_core::time::Time;
use cinecut_core::transcript;
use cinecut_core::validate::{self, Diagnostic, Severity};
use std::path::Path;

fn overlap(a: (Time, Time), b: (Time, Time)) -> Option<(Time, Time)> {
    let s = a.0.max(b.0);
    let e = a.1.min(b.1);
    (e > s).then_some((s, e))
}

/// A cut must lie at least this far inside a word to be reported (word times are estimates).
pub const WORD_CUT_MARGIN: Time = Time(35_280_000);

/// `transcript_key` is the configured transcriber's cache key; without one, transcripts are
/// not consulted.
pub fn lint(p: &Project, cache: &Cache, transcript_key: Option<&str>) -> Vec<Diagnostic> {
    let mut out = validate::validate(p);
    for a in p.assets.values() {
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
    let fps = p.settings.fps;
    for placed in p.layout() {
        let PlacedKind::Clip {
            clip,
            asset,
            src_in,
            src_out,
        } = &placed.kind
        else {
            continue;
        };
        let Some(a) = p.assets.get(asset) else {
            continue;
        };
        let Some(c) = p.clips.get(clip) else { continue };
        let tl0 = fps.frames_to_time(placed.start);
        let to_tl = |t: Time| tl0.saturating_add(t.saturating_sub(*src_in));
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
    if let Some(t) = p.settings.loudness {
        if let Some(l) = cache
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
    }
    validate::apply_policy(p, &mut out);
    out
}
