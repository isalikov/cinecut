//! Loudness targets of clips (`| loudness(-21)`): measured on the clip's whole source range
//! and turned into a gain when a render is planned, so ranges and parts get the same gain.

use crate::Engine;
use cinecut_media::CancelToken;
use cinecut_model::Project;
use cinecut_model::plan::RenderPlan;
use std::collections::BTreeMap;

/// A level gain never lifts the clip's sample peak above this.
pub const LEVEL_PEAK_DB: f64 = -1.0;

impl Engine {
    /// Gain (dB) for every clip with a loudness target: target minus the measured loudness of
    /// its source range, lowered when that would lift its peak above `LEVEL_PEAK_DB`. Clips
    /// that are silent or too short to measure get none.
    pub(crate) fn level_gains(
        &self,
        p: &Project,
        cancel: &CancelToken,
    ) -> Result<BTreeMap<String, f64>, String> {
        let mut out = BTreeMap::new();
        for c in p.clips.values() {
            let Some(target) = c.level else { continue };
            let Some(a) = p.assets.get(&c.asset) else {
                continue;
            };
            if a.media.audio.is_none() {
                continue;
            }
            let (an, _) = self.audio_analysis(a, cancel)?;
            let Some(lufs) = an.range_lufs(c.src_in, c.src_out) else {
                continue;
            };
            let (peak, _, _) = an.range_levels(c.src_in, c.src_out);
            let gain = (target - lufs as f64).min(LEVEL_PEAK_DB - peak as f64);
            out.insert(c.id.clone(), gain);
        }
        Ok(out)
    }

    /// Apply the level gains to the segments and audio layers of every plan: the gain replaces
    /// the clip's constant gain (`volume(db)`, a bed's default level), and shifts its volume
    /// keys, which keep their shape around the target.
    pub(crate) fn apply_levels(
        &self,
        p: &Project,
        plans: &mut [&mut RenderPlan],
        cancel: &CancelToken,
    ) -> Result<(), String> {
        if p.clips.values().all(|c| c.level.is_none()) {
            return Ok(());
        }
        let gains = self.level_gains(p, cancel)?;
        for plan in plans.iter_mut() {
            for seg in &mut plan.segments {
                if let Some(g) = seg.clip.as_ref().and_then(|c| gains.get(c)) {
                    seg.gain_db = *g;
                    seg.volume_keys.iter_mut().for_each(|k| k.v += g);
                }
            }
            for layer in &mut plan.audio_layers {
                if let Some(g) = gains.get(&layer.clip) {
                    layer.gain_db = *g;
                    layer.volume_keys.iter_mut().for_each(|k| k.v += g);
                }
            }
        }
        Ok(())
    }
}
