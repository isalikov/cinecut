//! Exact time arithmetic.
//!
//! Canonical time is an `i64` count of *flicks* (1/705_600_000 s). The flick divides evenly
//! into every common video frame duration (24, 25, 30, 48, 50, 60, 120 fps and the NTSC
//! rates 24000/1001, 30000/1001, 60000/1001) and every common audio sample duration
//! (8 kHz … 192 kHz, including 44.1 kHz). An `i64` holds ±413 years.
//!
//! Floating-point seconds are never the canonical representation. Decimal literals such as
//! `12.4` are converted with integer arithmetic; conversions that are not exact (for example
//! an exotic frame rate) round to the nearest flick, ties to even.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Flicks per second.
pub const FLICKS: i64 = 705_600_000;

/// Divide `n` by `d` (`d > 0`) rounding to nearest, ties to even.
pub fn div_round(n: i128, d: i128) -> i128 {
    debug_assert!(d > 0);
    let q = n.div_euclid(d);
    let r = n.rem_euclid(d);
    let twice = 2 * r;
    if twice > d || (twice == d && q % 2 != 0) {
        q + 1
    } else {
        q
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeError(pub String);

impl fmt::Display for TimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TimeError {}

/// A point or duration in time, in flicks.
#[derive(
    Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Time(pub i64);

impl Time {
    pub const ZERO: Time = Time(0);

    pub fn from_secs(s: i64) -> Time {
        Time(s.saturating_mul(FLICKS))
    }

    pub fn from_millis(ms: i64) -> Time {
        Time(ms.saturating_mul(FLICKS / 1000))
    }

    /// Parse an exact decimal number of seconds, e.g. `"12.4"`, `"-0.5"`, `"3"`, `".25"`.
    /// Accepts up to 18 fractional digits; anything finer than a flick rounds to nearest.
    pub fn parse_secs(text: &str) -> Result<Time, TimeError> {
        let t = text.trim();
        let (neg, body) = match t.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        let (int_part, frac_part) = match body.split_once('.') {
            Some((a, b)) => (a, b),
            None => (body, ""),
        };
        let valid = |s: &str| s.chars().all(|c| c.is_ascii_digit());
        if (int_part.is_empty() && frac_part.is_empty()) || !valid(int_part) || !valid(frac_part) {
            return Err(TimeError(format!("invalid number of seconds '{text}'")));
        }
        if int_part.len() > 12 || frac_part.len() > 18 {
            return Err(TimeError(format!(
                "number of seconds out of range '{text}'"
            )));
        }
        let whole: i128 = if int_part.is_empty() {
            0
        } else {
            int_part
                .parse()
                .map_err(|_| TimeError(format!("invalid number '{text}'")))?
        };
        let mut flicks = whole * FLICKS as i128;
        if !frac_part.is_empty() {
            let digits: i128 = frac_part
                .parse()
                .map_err(|_| TimeError(format!("invalid number '{text}'")))?;
            let scale = 10i128.pow(frac_part.len() as u32);
            flicks += div_round(digits * FLICKS as i128, scale);
        }
        if neg {
            flicks = -flicks;
        }
        i64::try_from(flicks)
            .map(Time)
            .map_err(|_| TimeError(format!("time out of range '{text}'")))
    }

    /// Lossy conversion from floating-point seconds (used only for values that already arrive
    /// as floats, never for user-written literals).
    pub fn from_secs_f64(s: f64) -> Option<Time> {
        if !s.is_finite() {
            return None;
        }
        let f = (s * FLICKS as f64).round();
        if f.abs() > i64::MAX as f64 / 2.0 {
            return None;
        }
        Some(Time(f as i64))
    }

    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / FLICKS as f64
    }

    pub fn checked_add(self, o: Time) -> Option<Time> {
        self.0.checked_add(o.0).map(Time)
    }

    pub fn checked_sub(self, o: Time) -> Option<Time> {
        self.0.checked_sub(o.0).map(Time)
    }

    pub fn saturating_add(self, o: Time) -> Time {
        Time(self.0.saturating_add(o.0))
    }

    pub fn saturating_sub(self, o: Time) -> Time {
        Time(self.0.saturating_sub(o.0))
    }

    pub fn is_negative(self) -> bool {
        self.0 < 0
    }

    /// Exact decimal seconds with 9 fractional digits (nanosecond resolution, rounded to
    /// nearest). Used to build backend arguments without going through `f64`.
    pub fn decimal_secs(self) -> String {
        let nanos = div_round(self.0 as i128 * 1_000_000_000, FLICKS as i128);
        let neg = nanos < 0;
        let n = nanos.unsigned_abs();
        format!(
            "{}{}.{:09}",
            if neg { "-" } else { "" },
            n / 1_000_000_000,
            n % 1_000_000_000
        )
    }

    /// Milliseconds, rounded to nearest.
    pub fn millis(self) -> i64 {
        div_round(self.0 as i128 * 1000, FLICKS as i128) as i64
    }

    /// Compact seconds, e.g. `12.4s`, `0.033s`, `-1s` (millisecond display precision).
    pub fn short(self) -> String {
        let ms = self.millis();
        let neg = ms < 0;
        let a = ms.unsigned_abs();
        let mut s = format!("{}{}", if neg { "-" } else { "" }, a / 1000);
        let frac = a % 1000;
        if frac != 0 {
            let f = format!("{frac:03}");
            s.push('.');
            s.push_str(f.trim_end_matches('0'));
        }
        s.push('s');
        s
    }

    /// Timecode-like display `HH:MM:SS.mmm` (millisecond precision).
    pub fn clock(self) -> String {
        let ms = self.millis();
        let neg = ms < 0;
        let a = ms.unsigned_abs();
        let h = a / 3_600_000;
        let m = (a / 60_000) % 60;
        let s = (a / 1000) % 60;
        let f = a % 1000;
        format!("{}{h:02}:{m:02}:{s:02}.{f:03}", if neg { "-" } else { "" })
    }

    /// Compact clock `MM:SS.mmm`, or `H:MM:SS.mmm` beyond one hour.
    pub fn clock_short(self) -> String {
        let ms = self.millis().max(0) as u64;
        let h = ms / 3_600_000;
        let m = (ms / 60_000) % 60;
        let s = (ms / 1000) % 60;
        let f = ms % 1000;
        if h > 0 {
            format!("{h}:{m:02}:{s:02}.{f:03}")
        } else {
            format!("{m:02}:{s:02}.{f:03}")
        }
    }

    /// Number of audio samples at `rate` Hz covering this duration (nearest, ties to even).
    pub fn to_samples(self, rate: u32) -> i64 {
        div_round(self.0 as i128 * rate as i128, FLICKS as i128) as i64
    }

    pub fn from_samples(samples: i64, rate: u32) -> Time {
        Time(div_round(samples as i128 * FLICKS as i128, rate.max(1) as i128) as i64)
    }
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.short())
    }
}

/// A frame rate expressed as a rational number of frames per second (`num/den`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rate {
    pub num: u32,
    pub den: u32,
}

impl Rate {
    pub fn new(num: u32, den: u32) -> Result<Rate, TimeError> {
        if num == 0 || den == 0 {
            return Err(TimeError(format!("invalid frame rate {num}/{den}")));
        }
        let g = gcd(num as u64, den as u64) as u32;
        Ok(Rate {
            num: num / g,
            den: den / g,
        })
    }

    pub fn fps(fps: u32) -> Rate {
        Rate {
            num: fps.max(1),
            den: 1,
        }
    }

    /// Parse `"30000/1001"`, `"25"`, `"29.97"` (NTSC decimals map to their exact rationals).
    pub fn parse(text: &str) -> Result<Rate, TimeError> {
        let t = text.trim();
        if let Some((a, b)) = t.split_once('/') {
            let num: u32 = a
                .trim()
                .parse()
                .map_err(|_| TimeError(format!("invalid frame rate '{text}'")))?;
            let den: u32 = b
                .trim()
                .parse()
                .map_err(|_| TimeError(format!("invalid frame rate '{text}'")))?;
            return Rate::new(num, den);
        }
        match t {
            "23.976" | "23.98" => return Rate::new(24000, 1001),
            "29.97" => return Rate::new(30000, 1001),
            "47.952" | "47.95" => return Rate::new(48000, 1001),
            "59.94" => return Rate::new(60000, 1001),
            "119.88" => return Rate::new(120000, 1001),
            _ => {}
        }
        let (int_part, frac) = t.split_once('.').unwrap_or((t, ""));
        if int_part.is_empty()
            || !int_part.chars().all(|c| c.is_ascii_digit())
            || !frac.chars().all(|c| c.is_ascii_digit())
            || frac.len() > 6
        {
            return Err(TimeError(format!("invalid frame rate '{text}'")));
        }
        let scale = 10u64.pow(frac.len() as u32);
        let whole: u64 = int_part
            .parse()
            .map_err(|_| TimeError(format!("invalid frame rate '{text}'")))?;
        let f: u64 = if frac.is_empty() {
            0
        } else {
            frac.parse()
                .map_err(|_| TimeError(format!("invalid frame rate '{text}'")))?
        };
        let num = whole * scale + f;
        if num == 0 || num > u32::MAX as u64 {
            return Err(TimeError(format!("invalid frame rate '{text}'")));
        }
        Rate::new(num as u32, scale as u32)
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// True when one frame is an exact whole number of flicks.
    pub fn is_flick_exact(self) -> bool {
        (FLICKS as u128 * self.den as u128).is_multiple_of(self.num as u128)
    }

    /// Start time of frame `n` (nearest flick).
    pub fn frames_to_time(self, n: i64) -> Time {
        Time(div_round(
            n as i128 * FLICKS as i128 * self.den as i128,
            self.num as i128,
        ) as i64)
    }

    /// Duration in frames, rounded to nearest (ties to even).
    pub fn time_to_frames_round(self, t: Time) -> i64 {
        div_round(
            t.0 as i128 * self.num as i128,
            FLICKS as i128 * self.den as i128,
        ) as i64
    }

    /// Index of the frame containing `t` (floor).
    pub fn time_to_frames_floor(self, t: Time) -> i64 {
        (t.0 as i128 * self.num as i128).div_euclid(FLICKS as i128 * self.den as i128) as i64
    }

    /// Duration of one frame (nearest flick).
    pub fn frame_duration(self) -> Time {
        self.frames_to_time(1)
    }

    /// Audio samples at `sample_rate` from timeline start to the start of frame `n`.
    /// Using cumulative positions keeps audio and video in sync to within one sample
    /// regardless of how many segments a timeline has.
    pub fn frames_to_samples(self, n: i64, sample_rate: u32) -> i64 {
        div_round(
            n as i128 * sample_rate as i128 * self.den as i128,
            self.num as i128,
        ) as i64
    }

    pub fn label(self) -> String {
        if self.den == 1 {
            format!("{}", self.num)
        } else {
            let v = self.as_f64();
            let s = format!("{v:.3}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        }
    }

    /// `num/den` notation for backends.
    pub fn ratio(self) -> String {
        format!("{}/{}", self.num, self.den)
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

pub fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

/// Playback speed as an exact ratio `num/den` (2/1 plays twice as fast, 1/2 at half speed),
/// so timeline lengths of sped clips are computed with integers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speed {
    pub num: u32,
    pub den: u32,
}

impl Default for Speed {
    fn default() -> Self {
        Speed::ONE
    }
}

impl Speed {
    pub const ONE: Speed = Speed { num: 1, den: 1 };

    /// A reduced ratio, or `None` for zero terms.
    pub fn new(num: u64, den: u64) -> Option<Speed> {
        if num == 0 || den == 0 {
            return None;
        }
        let g = gcd(num, den);
        Some(Speed {
            num: u32::try_from(num / g).ok()?,
            den: u32::try_from(den / g).ok()?,
        })
    }

    /// The exact ratio of a decimal held as a time (`1.25` parsed as 1.25 s), so `speed(1.25)`
    /// is 5/4 exactly.
    pub fn from_decimal(t: Time) -> Option<Speed> {
        u64::try_from(t.0)
            .ok()
            .and_then(|n| Speed::new(n, FLICKS as u64))
    }

    pub fn is_one(&self) -> bool {
        self.num == self.den
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den.max(1) as f64
    }

    /// Source duration played during a timeline duration (nearest flick).
    pub fn src(self, timeline: Time) -> Time {
        Time(div_round(
            timeline.0 as i128 * self.num as i128,
            self.den.max(1) as i128,
        ) as i64)
    }

    /// Timeline duration of a source duration (nearest flick).
    pub fn timeline(self, src: Time) -> Time {
        Time(div_round(src.0 as i128 * self.den as i128, self.num.max(1) as i128) as i64)
    }
}

impl fmt::Display for Speed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let v = self.as_f64();
        if (v * 1000.0).fract() == 0.0 {
            write!(f, "{v}x")
        } else {
            write!(f, "{}/{}x", self.num, self.den)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flicks_divide_common_rates() {
        for (n, d) in [
            (24, 1),
            (25, 1),
            (30, 1),
            (48, 1),
            (50, 1),
            (60, 1),
            (120, 1),
            (24000, 1001),
            (30000, 1001),
            (60000, 1001),
        ] {
            assert!(Rate::new(n, d).unwrap().is_flick_exact(), "{n}/{d}");
        }
        for sr in [
            8000i64, 16000, 22050, 24000, 32000, 44100, 48000, 88200, 96000, 192000,
        ] {
            assert_eq!(FLICKS % sr, 0, "{sr}");
        }
    }

    #[test]
    fn decimal_parse_is_exact() {
        assert_eq!(
            Time::parse_secs("12.4").unwrap(),
            Time(12 * FLICKS + 4 * FLICKS / 10)
        );
        assert_eq!(Time::parse_secs(".5").unwrap(), Time(FLICKS / 2));
        assert_eq!(
            Time::parse_secs("-1.25").unwrap(),
            Time(-(FLICKS + FLICKS / 4))
        );
        assert_eq!(Time::parse_secs("3").unwrap(), Time::from_secs(3));
        assert!(Time::parse_secs("1e3").is_err());
        assert!(Time::parse_secs("").is_err());
        assert!(Time::parse_secs(".").is_err());
        assert!(Time::parse_secs("99999999999999").is_err());
    }

    #[test]
    fn ntsc_frame_round_trip() {
        let r = Rate::parse("29.97").unwrap();
        assert_eq!(
            r,
            Rate {
                num: 30000,
                den: 1001
            }
        );
        for n in [0i64, 1, 29, 30, 1798, 1799, 107_892] {
            let t = r.frames_to_time(n);
            assert_eq!(r.time_to_frames_round(t), n);
            assert_eq!(r.time_to_frames_floor(t), n);
        }
        // One hour of 29.97 is 107,892.1 frames: nearest is 107,892.
        assert_eq!(r.time_to_frames_round(Time::from_secs(3600)), 107_892);
    }

    #[test]
    fn rounding_ties_to_even() {
        assert_eq!(div_round(5, 2), 2);
        assert_eq!(div_round(7, 2), 4);
        assert_eq!(div_round(-5, 2), -2);
        assert_eq!(div_round(-7, 2), -4);
        // Half a frame at 30 fps rounds to the even neighbour.
        let r = Rate::fps(30);
        assert_eq!(r.time_to_frames_round(Time(FLICKS / 60)), 0);
        assert_eq!(r.time_to_frames_round(Time(3 * FLICKS / 60)), 2);
    }

    #[test]
    fn cumulative_samples_stay_in_sync() {
        let r = Rate::new(30000, 1001).unwrap();
        // 1601.6 samples per frame at 48 kHz: cumulative positions never drift.
        let total: i64 = (0..100)
            .map(|k| r.frames_to_samples(k + 1, 48000) - r.frames_to_samples(k, 48000))
            .sum();
        assert_eq!(total, r.frames_to_samples(100, 48000));
        assert_eq!(r.frames_to_samples(100, 48000), 160_160);
    }

    #[test]
    fn display_formats() {
        let t = Time::parse_secs("75.5").unwrap();
        assert_eq!(t.short(), "75.5s");
        assert_eq!(t.clock(), "00:01:15.500");
        assert_eq!(t.clock_short(), "01:15.500");
        assert_eq!(t.decimal_secs(), "75.500000000");
        assert_eq!(
            Time::parse_secs("-0.04").unwrap().decimal_secs(),
            "-0.040000000"
        );
        assert_eq!(Rate::new(30000, 1001).unwrap().label(), "29.97");
        assert_eq!(Rate::fps(25).label(), "25");
    }

    #[test]
    fn rate_parse_variants() {
        assert_eq!(Rate::parse("25/1").unwrap(), Rate::fps(25));
        assert_eq!(Rate::parse("12.5").unwrap(), Rate { num: 25, den: 2 });
        assert_eq!(
            Rate::parse("24000/1001").unwrap(),
            Rate {
                num: 24000,
                den: 1001
            }
        );
        assert!(Rate::parse("0/1").is_err());
        assert!(Rate::parse("abc").is_err());
    }

    #[test]
    fn speed_is_an_exact_ratio() {
        let s = Speed::from_decimal(Time::parse_secs("1.25").unwrap()).unwrap();
        assert_eq!((s.num, s.den), (5, 4));
        let third = Speed::from_decimal(Time::parse_secs("0.333").unwrap()).unwrap();
        assert_eq!((third.num, third.den), (333, 1000));
        assert_eq!(Speed::new(4, 2), Some(Speed { num: 2, den: 1 }));
        assert!(Speed::new(0, 1).is_none() && Speed::from_decimal(Time(-1)).is_none());
        let half = Speed::new(1, 2).unwrap();
        assert_eq!(half.src(Time::from_secs(2)), Time::from_secs(1));
        assert_eq!(half.timeline(Time::from_secs(1)), Time::from_secs(2));
        assert_eq!(s.timeline(Time::from_secs(5)), Time::from_secs(4));
        assert_eq!(
            (
                s.to_string(),
                half.to_string(),
                Speed::new(1, 3).unwrap().to_string()
            ),
            ("1.25x".to_string(), "0.5x".to_string(), "1/3x".to_string())
        );
        assert!(Speed::ONE.is_one() && Speed::default().is_one());
    }
}
