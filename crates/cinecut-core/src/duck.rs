//! Ducking: a music or ambience bed is turned down while V1 is heard. The regions come from
//! the engine (speech in transcripts, otherwise sound above the silence threshold); this module
//! turns them into the bed's volume keyframes, so renders apply them like any keys.

use crate::project::{Curve, Ease, Key, interpolate, key_value};
use crate::time::Time;
use serde::{Deserialize, Serialize};

/// How a bed ducks: by `db` (negative) while V1 is heard, ramping over `fade` before and
/// after.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Duck {
    pub db: f64,
    pub fade: Time,
}

/// Accepted ducking depth (dB) and ramp length.
pub const DUCK_DB: (f64, f64) = (-60.0, 0.0);
pub const DUCK_FADE_MAX: Time = Time(5 * crate::time::FLICKS);
/// Default ramp.
pub const DUCK_FADE: Time = Time(crate::time::FLICKS / 4);

impl Duck {
    pub fn invalid(&self) -> Option<String> {
        if !(DUCK_DB.0..=DUCK_DB.1).contains(&self.db) {
            return Some(format!("duck={} dB must be within -60..0", self.db));
        }
        if self.fade.is_negative() || self.fade > DUCK_FADE_MAX {
            return Some(format!("duck_fade={} must be within 0..5s", self.fade));
        }
        None
    }
}

/// Sort and merge regions closer than `gap` (and overlapping ones).
pub fn merge(mut regions: Vec<(Time, Time)>, gap: Time) -> Vec<(Time, Time)> {
    regions.retain(|(a, b)| b > a);
    regions.sort();
    let mut out: Vec<(Time, Time)> = Vec::new();
    for (a, b) in regions {
        match out.last_mut() {
            Some(last) if a.saturating_sub(last.1) < gap => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// Volume keys of a bed of length `len` ducked over `regions` (item-local times): its own
/// level (`own` keys, or `gain_db` without keys) plus an envelope that is 0 dB outside the
/// regions and `duck.db` inside, ramping linearly over `duck.fade` before each region and after
/// it. Regions closer than two ramps merge, so the bed does not bob up between words.
/// `None` when no region touches the bed.
pub fn duck_keys(
    gain_db: f64,
    own: &[Key],
    regions: &[(Time, Time)],
    duck: &Duck,
    len: Time,
) -> Option<Vec<Key>> {
    let f = duck.fade;
    let regions: Vec<(Time, Time)> = merge(regions.to_vec(), f.saturating_add(f))
        .into_iter()
        .filter(|&(a, b)| b.saturating_add(f) > Time::ZERO && a.saturating_sub(f) < len)
        .collect();
    if regions.is_empty() {
        return None;
    }
    let mut env: Vec<(Time, f64)> = Vec::new();
    for &(a, b) in &regions {
        env.push((a.saturating_sub(f), 0.0));
        env.push((a, duck.db));
        env.push((b, duck.db));
        env.push((b.saturating_add(f), 0.0));
    }
    let mut times: Vec<Time> = env
        .iter()
        .map(|p| p.0)
        .chain(own.iter().map(|k| k.at))
        .chain([Time::ZERO, len])
        .filter(|t| !t.is_negative() && *t <= len)
        .collect();
    times.sort();
    times.dedup();
    let own_at = |t: Time| key_value(own, t).unwrap_or(gain_db);
    let env_at = |t: Time| interpolate(&env, t).unwrap_or(0.0);
    // The bed's own curve between two neighbouring times (no own key lies strictly inside).
    let own_curve = |t0: Time, t1: Time| -> Curve {
        match own.iter().position(|k| k.at > t0) {
            Some(j) if j > 0 => {
                let (k0, k1) = (own[j - 1], own[j]);
                let d = ((k1.at.0 - k0.at.0) as f64).max(1.0);
                k0.curve
                    .part((t0.0 - k0.at.0) as f64 / d, (t1.0 - k0.at.0) as f64 / d)
            }
            _ => Curve::default(),
        }
    };
    let key = |t: Time, curve: Curve| Key {
        at: t,
        v: own_at(t) + env_at(t),
        curve,
    };
    let mut keys = Vec::new();
    for w in times.windows(2) {
        let (t0, t1) = (w[0], w[1]);
        let c = own_curve(t0, t1);
        let env_flat = (env_at(t0) - env_at(t1)).abs() < 1e-9;
        if env_flat || c.is_linear() {
            // A constant plus a curve, or two lines: exact.
            keys.push(key(t0, if env_flat { c } else { Curve::default() }));
        } else if c.ease == Ease::Hold {
            // The bed holds its level while the envelope ramps, then jumps at its next key.
            keys.push(key(t0, Curve::default()));
            let end = Time(t1.0 - 1);
            keys.push(Key {
                at: end,
                v: own_at(t0) + env_at(end),
                curve: Curve::of(Ease::Hold),
            });
        } else {
            // An eased level under a ramp: sampled every 20 ms.
            let step = Time::from_millis(20);
            let mut t = t0;
            while t < t1 {
                keys.push(key(t, Curve::default()));
                t = t.saturating_add(step);
            }
        }
    }
    if let Some(&last) = times.last() {
        keys.push(key(last, Curve::default()));
    }
    Some(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: f64) -> Time {
        Time::from_millis((x * 1000.0) as i64)
    }

    #[test]
    fn beds_duck_over_regions_with_ramps() {
        let duck = Duck {
            db: -12.0,
            fade: s(0.25),
        };
        // Words 0.1 s apart merge; a pause of 1 s lets the bed come back.
        let regions = [(s(1.0), s(2.0)), (s(2.1), s(3.0)), (s(4.0), s(5.0))];
        let keys = duck_keys(-18.0, &[], &regions, &duck, s(8.0)).unwrap();
        let at = |t: f64| {
            interpolate(&keys.iter().map(|k| (k.at, k.v)).collect::<Vec<_>>(), s(t)).unwrap()
        };
        assert_eq!(at(0.5), -18.0);
        assert_eq!(at(0.875), -24.0, "half way down the ramp");
        assert_eq!(at(2.05), -30.0, "merged across the short pause");
        assert_eq!(at(3.5), -18.0, "back up in the long pause");
        assert_eq!(at(4.5), -30.0);
        assert_eq!(at(7.0), -18.0);
        assert_eq!((keys[0].at, keys.last().unwrap().at), (Time::ZERO, s(8.0)));
        // Own keys are kept and the envelope adds to them.
        let own = [Key::new(Time::ZERO, -20.0), Key::new(s(8.0), -10.0)];
        let keys = duck_keys(0.0, &own, &regions, &duck, s(8.0)).unwrap();
        let v = interpolate(
            &keys.iter().map(|k| (k.at, k.v)).collect::<Vec<_>>(),
            s(4.0),
        )
        .unwrap();
        assert!((v - (-15.0 - 12.0)).abs() < 1e-9, "{v}");
        assert!(duck_keys(0.0, &[], &[(s(20.0), s(21.0))], &duck, s(8.0)).is_none());
        assert!(
            Duck {
                db: 3.0,
                fade: s(0.1)
            }
            .invalid()
            .is_some()
        );
    }
}
