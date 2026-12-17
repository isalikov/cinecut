//! FFmpeg/FFprobe discovery and capability detection.

use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use serde::Serialize;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Filters the render planner and analyzers rely on.
pub const REQUIRED_FILTERS: &[&str] = &[
    "fps",
    "scale",
    "pad",
    "setsar",
    "format",
    "trim",
    "atrim",
    "tpad",
    "apad",
    "aresample",
    "aformat",
    "concat",
    "fade",
    "afade",
    "volume",
    "color",
    "anullsrc",
    "setpts",
    "asetpts",
    "showinfo",
    "amix",
    "adelay",
    "xfade",
    "acrossfade",
    "settb",
    "alimiter",
    "overlay",
    "crop",
    "lut",
    "atempo",
    "asetnsamples",
    "geq",
    "setparams",
];

/// H.264 encoders in order of preference, then a universally available fallback.
pub const VIDEO_ENCODERS: &[&str] = &[
    "libx264",
    "h264_videotoolbox",
    "libopenh264",
    "h264_mf",
    "mpeg4",
];

/// Oldest FFmpeg release Cinecut supports, as (major, minor). CI tests 6.1 (Ubuntu 24.04) and
/// the current Homebrew release; older versions are not tested.
pub const MIN_FFMPEG: (u32, u32) = (6, 0);

/// `major.minor` of an `ffmpeg -version` token such as `6.1.1-3ubuntu5`, `7.0`, `n6.1.2` or
/// `6.0-full_build-www.gyan.dev`. Development snapshots (`N-112345-g…`, dates) give `None`.
pub fn parse_version(v: &str) -> Option<(u32, u32)> {
    let v = v.strip_prefix('n').unwrap_or(v);
    let (major, rest) = v.split_once('.')?;
    let minor: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if major.is_empty() || !major.bytes().all(|b| b.is_ascii_digit()) || minor.is_empty() {
        return None;
    }
    let major: u32 = major.parse().ok()?;
    // Release majors are small; a year-like number is a dated snapshot, not a release.
    if major >= 100 {
        return None;
    }
    Some((major, minor.parse().ok()?))
}

/// Result of comparing the detected FFmpeg version with [`MIN_FFMPEG`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionCheck {
    Supported,
    TooOld,
    /// The version string is not a release number (e.g. a git build), so it cannot be checked.
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct Capabilities {
    pub ffmpeg: String,
    pub ffprobe: String,
    pub version: String,
    pub video_encoder: Option<String>,
    pub aac: bool,
    pub missing_filters: Vec<String>,
    /// Hardware decoders this build offers (`ffmpeg -hwaccels`).
    pub hwaccels: Vec<String>,
    /// `zscale` and `tonemap` are present, so HDR sources can be tone-mapped.
    pub tonemap: bool,
}

impl Capabilities {
    /// The hardware decoder to use for analysis decodes of a stream, if any: VideoToolbox for
    /// HEVC with more than 8 bits per sample. Measured on Apple M3 Pro (FFmpeg 9.0.2, 64x36
    /// analysis decode): 10-bit HEVC 1.3-1.8x faster in hardware, 8-bit H.264 and HEVC
    /// 1.5-6.5x slower, so everything else stays in software. Other hardware decoders (VAAPI)
    /// are not used: not measured. `CINECUT_HWACCEL=off` turns it off.
    pub fn analysis_hwaccel(&self, codec: &str, pix_fmt: Option<&str>) -> Option<&'static str> {
        if crate::config::var("CINECUT_HWACCEL").is_some_and(|v| v == "off" || v == "0") {
            return None;
        }
        let deep = pix_fmt.is_some_and(|f| {
            f.contains("p10") || f.contains("p12") || f.starts_with("p010") || f.starts_with("p012")
        });
        (codec == "hevc" && deep && self.hwaccels.iter().any(|h| h == "videotoolbox"))
            .then_some("videotoolbox")
    }

    pub fn can_render(&self) -> bool {
        self.video_encoder.is_some() && self.aac && self.missing_filters.is_empty()
    }

    pub fn version_check(&self) -> VersionCheck {
        match parse_version(&self.version) {
            Some(v) if v >= MIN_FFMPEG => VersionCheck::Supported,
            Some(_) => VersionCheck::TooOld,
            None => VersionCheck::Unknown,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Backend {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub caps: Capabilities,
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Locate an executable: explicit env override (`CINECUT_FFMPEG` / `CINECUT_FFPROBE`), then
/// `PATH`.
pub fn find_tool(base: &str, env_var: &str) -> Option<PathBuf> {
    if let Some(p) = crate::config::var_os(env_var) {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let name = exe_name(base);
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(&name))
            .find(|p| p.is_file())
    })
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

fn text_of(program: &Path, list: &[&str]) -> Result<String, MediaError> {
    let (out, fin) = process::run(program, &args(list), Limits::secs(20), &CancelToken::new())?;
    process::check(&fin, &format!("{} {}", program.display(), list.join(" ")))?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

impl Backend {
    pub fn detect() -> Result<Backend, MediaError> {
        let ffmpeg = find_tool("ffmpeg", "CINECUT_FFMPEG").ok_or_else(|| {
            MediaError::Missing(
                "ffmpeg not found on PATH (install FFmpeg or set CINECUT_FFMPEG)".into(),
            )
        })?;
        let ffprobe = find_tool("ffprobe", "CINECUT_FFPROBE").ok_or_else(|| {
            MediaError::Missing(
                "ffprobe not found on PATH (install FFmpeg or set CINECUT_FFPROBE)".into(),
            )
        })?;
        let version_text = text_of(&ffmpeg, &["-hide_banner", "-version"])?;
        let version = version_text
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("ffmpeg version "))
            .map(|v| v.split_whitespace().next().unwrap_or(v).to_string())
            .unwrap_or_else(|| "unknown".into());
        let encoders = text_of(&ffmpeg, &["-hide_banner", "-encoders"])?;
        let enc_names: BTreeSet<&str> = encoders
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .collect();
        let filters = text_of(&ffmpeg, &["-hide_banner", "-filters"])?;
        let filter_names: BTreeSet<&str> = filters
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .collect();
        let video_encoder = VIDEO_ENCODERS
            .iter()
            .find(|e| enc_names.contains(**e))
            .map(|s| s.to_string());
        let missing_filters = REQUIRED_FILTERS
            .iter()
            .filter(|f| !filter_names.contains(**f))
            .map(|s| s.to_string())
            .collect();
        let hwaccels = text_of(&ffmpeg, &["-hide_banner", "-hwaccels"])
            .map(|t| {
                t.lines()
                    .skip(1)
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let caps = Capabilities {
            ffmpeg: ffmpeg.display().to_string(),
            ffprobe: ffprobe.display().to_string(),
            version,
            video_encoder,
            aac: enc_names.contains("aac"),
            missing_filters,
            hwaccels,
            tonemap: filter_names.contains("zscale") && filter_names.contains("tonemap"),
        };
        Ok(Backend {
            ffmpeg,
            ffprobe,
            caps,
        })
    }

    /// Input argument for a local file. The `file:` protocol prefix stops FFmpeg from
    /// interpreting names such as `http://...`, `concat:...` or `-x` as URLs or options.
    pub fn input(path: &Path) -> OsString {
        let mut s = OsString::from("file:");
        s.push(path.as_os_str());
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(version: &str) -> Capabilities {
        Capabilities {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            version: version.into(),
            video_encoder: Some("libx264".into()),
            aac: true,
            missing_filters: Vec::new(),
            hwaccels: Vec::new(),
            tonemap: false,
        }
    }

    #[test]
    fn hardware_decode_only_for_deep_hevc() {
        let mut c = caps("9.0.2");
        assert_eq!(
            c.analysis_hwaccel("hevc", Some("yuv420p10le")),
            None,
            "not offered"
        );
        c.hwaccels = vec!["videotoolbox".into()];
        assert_eq!(
            c.analysis_hwaccel("hevc", Some("yuv420p10le")),
            Some("videotoolbox")
        );
        assert_eq!(
            c.analysis_hwaccel("hevc", Some("p010le")),
            Some("videotoolbox")
        );
        assert_eq!(c.analysis_hwaccel("hevc", Some("yuv420p")), None);
        assert_eq!(c.analysis_hwaccel("h264", Some("yuv420p10le")), None);
        assert_eq!(c.analysis_hwaccel("hevc", None), None);
    }

    #[test]
    fn parses_release_versions() {
        assert_eq!(parse_version("6.1.1-3ubuntu5"), Some((6, 1)));
        assert_eq!(parse_version("9.0.2"), Some((9, 0)));
        assert_eq!(parse_version("7.0"), Some((7, 0)));
        assert_eq!(parse_version("n6.1.2"), Some((6, 1)));
        assert_eq!(parse_version("6.0-full_build-www.gyan.dev"), Some((6, 0)));
        assert_eq!(parse_version("4.4.2-0ubuntu0.22.04.1"), Some((4, 4)));
        assert_eq!(parse_version("5.1.4"), Some((5, 1)));
    }

    #[test]
    fn snapshots_are_unknown() {
        for v in [
            "N-112345-g1a2b3c4d5e",
            "2024-01-15-git-abcdef",
            "2024.01",
            "git-2023-06-01-abcdef",
            "unknown",
            "",
            "6",
            "6.x",
        ] {
            assert_eq!(parse_version(v), None, "{v}");
        }
    }

    #[test]
    fn checks_against_the_minimum() {
        assert_eq!(caps("6.0").version_check(), VersionCheck::Supported);
        assert_eq!(
            caps("6.1.1-3ubuntu5").version_check(),
            VersionCheck::Supported
        );
        assert_eq!(caps("9.0.2").version_check(), VersionCheck::Supported);
        assert_eq!(caps("5.1.4").version_check(), VersionCheck::TooOld);
        assert_eq!(caps("4.4.2").version_check(), VersionCheck::TooOld);
        assert_eq!(
            caps("N-112345-g1a2b3c").version_check(),
            VersionCheck::Unknown
        );
    }
}
