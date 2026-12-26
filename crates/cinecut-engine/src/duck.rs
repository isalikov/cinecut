//! Ducking at render time: where V1 is heard, from transcripts or measured sound, turned into
//! the volume keys of the beds that duck (`cinecut_model::duck`).

use crate::Engine;
use cinecut_media::CancelToken;
use cinecut_model::Project;
use cinecut_model::duck::{duck_keys, merge};
use cinecut_model::plan::RenderPlan;
use cinecut_model::project::PlacedKind;
use cinecut_model::time::Time;
use cinecut_model::transcript::speech_regions;
use std::collections::BTreeMap;

/// Pauses between words shorter than this keep the bed down.
const WORD_GAP: Time = Time(cinecut_model::time::FLICKS / 2);

impl Engine {
    /// Timeline ranges where V1 is heard: the words of a clip's source when it is transcribed,
    /// otherwise its sound outside measured silences (audio analysis: RMS below −45 dBFS for
    /// 0.4 s or more; analysed now when it is missing). Muted clips do not count.
    pub(crate) fn heard(
        &self,
        p: &Project,
        cancel: &CancelToken,
    ) -> Result<Vec<(Time, Time)>, String> {
        let fps = p.settings.fps;
        let mut out = Vec::new();
        for x in p.layout() {
            let PlacedKind::Clip {
                clip,
                asset,
                src_in,
                src_out,
                speed,
            } = &x.kind
            else {
                continue;
            };
            let Some(a) = p.assets.get(asset) else {
                continue;
            };
            if p.clips.get(clip).is_none_or(|c| c.mute) || a.media.audio.is_none() {
                continue;
            }
            let words = self
                .transcriber
                .as_ref()
                .and_then(|t| self.cache.transcript(&a.fingerprint, t.key()));
            let source: Vec<(Time, Time)> = match words {
                Some(t) => merge(t.words.iter().map(|w| (w.start, w.end)).collect(), WORD_GAP),
                None => {
                    let (an, _) = self.audio_analysis(a, cancel)?;
                    speech_regions(a.audio_duration(), &an.silence, Time::ZERO, Time::ZERO)
                }
            };
            let start = fps.frames_to_time(x.start);
            for (s0, s1) in source {
                let (s0, s1) = (s0.max(*src_in), s1.min(*src_out));
                if s1 > s0 {
                    out.push((
                        start.saturating_add(speed.timeline(s0.saturating_sub(*src_in))),
                        start.saturating_add(speed.timeline(s1.saturating_sub(*src_in))),
                    ));
                }
            }
        }
        Ok(merge(out, Time::ZERO))
    }

    /// Give the beds that duck their volume keys in every plan (the whole render and its
    /// parts, which share the beds' item-local times).
    pub(crate) fn apply_ducking(
        &self,
        p: &Project,
        plans: &mut [&mut RenderPlan],
        cancel: &CancelToken,
    ) -> Result<(), String> {
        let beds: BTreeMap<String, (cinecut_model::duck::Duck, Time, Time)> = p
            .audio_layout()
            .into_iter()
            .filter_map(|x| {
                let d = p.clips.get(&x.clip)?.duck.as_deref().copied()?;
                Some((x.clip.clone(), (d, x.start, x.end.saturating_sub(x.start))))
            })
            .collect();
        if beds.is_empty() {
            return Ok(());
        }
        let heard = self.heard(p, cancel)?;
        for plan in plans.iter_mut() {
            for layer in &mut plan.audio_layers {
                let Some((duck, start, len)) = beds.get(&layer.clip) else {
                    continue;
                };
                let local: Vec<(Time, Time)> = heard
                    .iter()
                    .map(|&(a, b)| (a.saturating_sub(*start), b.saturating_sub(*start)))
                    .collect();
                if let Some(keys) = duck_keys(layer.gain_db, &layer.volume_keys, &local, duck, *len)
                {
                    layer.volume_keys = keys;
                }
            }
        }
        Ok(())
    }
}
