//! Media inventory via ffprobe, and content fingerprints.

use crate::backend::Backend;
use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use cinecut_model::project::{AudioInfo, MediaInfo, VideoInfo, fnv1a64};
use cinecut_model::time::{Rate, Time};
use serde_json::Value;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Extensions accepted as source media. Playlists and concat lists are rejected because they
/// can make the backend open other files.
pub const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "m4v", "mkv", "webm", "avi", "mts", "m2ts", "ts", "mxf", "mpg", "mpeg", "wmv",
    "flv", "3gp", "wav", "mp3", "m4a", "aac", "flac", "ogg", "opus", "aif", "aiff",
];

pub fn check_extension(path: &Path) -> Result<(), MediaError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if MEDIA_EXTENSIONS.contains(&ext.as_str()) {
        Ok(())
    } else {
        Err(MediaError::Unsupported(format!(
            "'{}' does not have a supported media extension ({})",
            path.display(),
            MEDIA_EXTENSIONS.join(", ")
        )))
    }
}

const SAMPLE: u64 = 1 << 20;

/// Sampled content fingerprint: FNV-1a-64 over the size plus the first, middle and last MiB.
/// Fast on huge files and stable across copies/renames. It is not cryptographic and does not
/// see edits confined to unsampled regions that keep the size identical.
pub fn fingerprint(path: &Path) -> Result<String, MediaError> {
    let mut f = File::open(path).map_err(|e| MediaError::Io(format!("{}: {e}", path.display())))?;
    let size = f
        .metadata()
        .map_err(|e| MediaError::Io(e.to_string()))?
        .len();
    let mut data = Vec::with_capacity((3 * SAMPLE + 8) as usize);
    data.extend_from_slice(&size.to_le_bytes());
    let offsets = [
        0,
        size.saturating_sub(SAMPLE) / 2,
        size.saturating_sub(SAMPLE),
    ];
    for off in offsets {
        f.seek(SeekFrom::Start(off))
            .map_err(|e| MediaError::Io(e.to_string()))?;
        let mut buf = Vec::with_capacity(SAMPLE as usize);
        (&mut f)
            .take(SAMPLE)
            .read_to_end(&mut buf)
            .map_err(|e| MediaError::Io(e.to_string()))?;
        data.extend_from_slice(&buf);
    }
    Ok(format!("{:016x}-{size:x}", fnv1a64(&data)))
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str())
}

fn time_field(v: &Value, k: &str) -> Option<Time> {
    s(v, k).and_then(|t| Time::parse_secs(t).ok())
}

fn u64_field(v: &Value, k: &str) -> Option<u64> {
    match v.get(k) {
        Some(Value::String(t)) => t.parse().ok(),
        Some(Value::Number(n)) => n.as_u64(),
        _ => None,
    }
}

fn rate_field(v: &Value, k: &str) -> Option<Rate> {
    s(v, k).and_then(|r| Rate::parse(r).ok())
}

/// Parse `ffprobe -print_format json -show_format -show_streams` output.
pub fn parse_probe(json: &str) -> Result<MediaInfo, MediaError> {
    let v: Value = serde_json::from_str(json).map_err(|e| MediaError::Parse(e.to_string()))?;
    let format = v
        .get("format")
        .ok_or_else(|| MediaError::Parse("no format section".into()))?;
    let streams = v
        .get("streams")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    let start = time_field(format, "start_time").unwrap_or(Time::ZERO);
    let mut video = None;
    let mut audio = None;
    let mut audio_streams = 0u32;
    for st in &streams {
        match s(st, "codec_type") {
            Some("video") => {
                let attached = st
                    .get("disposition")
                    .and_then(|d| d.get("attached_pic"))
                    .and_then(|x| x.as_i64())
                    == Some(1);
                if attached || video.is_some() {
                    continue;
                }
                let width = u64_field(st, "width").unwrap_or(0) as u32;
                let height = u64_field(st, "height").unwrap_or(0) as u32;
                let rotation = st
                    .get("side_data_list")
                    .and_then(|l| l.as_array())
                    .and_then(|l| {
                        l.iter()
                            .find_map(|d| d.get("rotation").and_then(|r| r.as_f64()))
                    })
                    .or_else(|| {
                        st.get("tags")
                            .and_then(|t| s(t, "rotate"))
                            .and_then(|r| r.parse::<f64>().ok())
                    })
                    .map(|r| r.round() as i32)
                    .unwrap_or(0);
                let quarter = rotation.rem_euclid(180) == 90;
                // Non-square pixels: the display width is the storage width times the sample
                // aspect ratio (before rotation).
                let shown_w = s(st, "sample_aspect_ratio")
                    .and_then(|r| r.split_once(':'))
                    .and_then(|(n, d)| Some((n.parse::<u64>().ok()?, d.parse::<u64>().ok()?)))
                    .filter(|&(n, d)| n > 0 && d > 0 && n != d)
                    .map(|(n, d)| ((width as u64 * n / d).div_ceil(2) * 2) as u32)
                    .unwrap_or(width);
                let avg = rate_field(st, "avg_frame_rate");
                let real = rate_field(st, "r_frame_rate");
                let rate = avg.or(real).unwrap_or(Rate::fps(30));
                let stream_start = time_field(st, "start_time").unwrap_or(start);
                let duration = time_field(st, "duration")
                    .map(|d| d.saturating_add(stream_start.saturating_sub(start)));
                video = Some(VideoInfo {
                    codec: s(st, "codec_name").unwrap_or("unknown").to_string(),
                    width,
                    height,
                    display_width: if quarter { height } else { shown_w },
                    display_height: if quarter { shown_w } else { height },
                    rotation,
                    rate,
                    vfr: matches!((avg, real), (Some(a), Some(r)) if a != r),
                    duration,
                    frames: u64_field(st, "nb_frames"),
                    pix_fmt: s(st, "pix_fmt").map(String::from),
                    color_space: s(st, "color_space").map(String::from),
                    color_transfer: s(st, "color_transfer").map(String::from),
                    color_primaries: s(st, "color_primaries").map(String::from),
                    color_range: s(st, "color_range").map(String::from),
                });
            }
            Some("audio") => {
                audio_streams += 1;
                if audio.is_none() {
                    audio = Some(AudioInfo {
                        codec: s(st, "codec_name").unwrap_or("unknown").to_string(),
                        sample_rate: u64_field(st, "sample_rate").unwrap_or(0) as u32,
                        channels: u64_field(st, "channels").unwrap_or(0) as u32,
                        layout: s(st, "channel_layout").map(String::from),
                        duration: time_field(st, "duration"),
                    });
                }
            }
            _ => {}
        }
    }
    if video.is_none() && audio.is_none() {
        return Err(MediaError::Unsupported("no video or audio streams".into()));
    }
    let fmt_duration = time_field(format, "duration");
    let duration = [
        fmt_duration,
        video.as_ref().and_then(|v| v.duration),
        audio.as_ref().and_then(|a| a.duration),
    ]
    .into_iter()
    .flatten()
    .max()
    .ok_or_else(|| MediaError::Parse("no duration reported".into()))?;
    Ok(MediaInfo {
        container: s(format, "format_name").unwrap_or("unknown").to_string(),
        duration,
        start,
        size_bytes: u64_field(format, "size").unwrap_or(0),
        bit_rate: u64_field(format, "bit_rate"),
        video,
        audio,
        audio_streams,
    })
}

pub fn probe(
    backend: &Backend,
    path: &Path,
    cancel: &CancelToken,
) -> Result<MediaInfo, MediaError> {
    check_extension(path)?;
    let mut args: Vec<OsString> = [
        "-v",
        "error",
        "-hide_banner",
        "-protocol_whitelist",
        "file",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(Backend::input(path));
    let (out, fin) = process::run(
        &backend.ffprobe,
        &args,
        Limits {
            timeout: std::time::Duration::from_secs(60),
            max_stdout: 16 << 20,
        },
        cancel,
    )?;
    process::check(&fin, "ffprobe")?;
    parse_probe(&String::from_utf8_lossy(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_JSON: &str = r#"{
      "streams": [
        {"index":0,"codec_name":"h264","codec_type":"video","width":1920,"height":1080,"pix_fmt":"yuv420p",
         "r_frame_rate":"30000/1001","avg_frame_rate":"30000/1001","start_time":"0.000000","duration":"10.010000",
         "nb_frames":"300","color_space":"bt709","side_data_list":[{"side_data_type":"Display Matrix","rotation":-90}],
         "disposition":{"attached_pic":0}},
        {"index":1,"codec_name":"aac","codec_type":"audio","sample_rate":"48000","channels":2,"channel_layout":"stereo","duration":"10.005333"},
        {"index":2,"codec_name":"mjpeg","codec_type":"video","width":300,"height":300,"disposition":{"attached_pic":1}}
      ],
      "format": {"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"10.010000","start_time":"0.000000","size":"1234567","bit_rate":"986666"}
    }"#;

    #[test]
    fn parses_streams_rotation_and_rates() {
        let m = parse_probe(SAMPLE_JSON).unwrap();
        let v = m.video.unwrap();
        assert_eq!(
            v.rate,
            Rate {
                num: 30000,
                den: 1001
            }
        );
        assert_eq!((v.display_width, v.display_height), (1080, 1920));
        assert_eq!(v.rotation, -90);
        assert_eq!(v.frames, Some(300));
        assert!(!v.vfr);
        assert_eq!(v.duration, Some(Time::parse_secs("10.01").unwrap()));
        let a = m.audio.unwrap();
        assert_eq!((a.sample_rate, a.channels), (48000, 2));
        assert_eq!(m.duration, Time::parse_secs("10.01").unwrap());
        assert_eq!(m.size_bytes, 1234567);
    }

    #[test]
    fn rejects_streamless_and_bad_json() {
        assert!(parse_probe(r#"{"streams":[],"format":{"duration":"1"}}"#).is_err());
        assert!(parse_probe("not json").is_err());
    }

    #[test]
    fn extension_policy() {
        assert!(check_extension(Path::new("/a/b.MP4")).is_ok());
        assert!(check_extension(Path::new("/a/list.m3u8")).is_err());
        assert!(check_extension(Path::new("/a/concat.txt")).is_err());
        assert!(check_extension(Path::new("/a/noext")).is_err());
    }

    #[test]
    fn fingerprint_tracks_content() {
        let dir = std::env::temp_dir().join(format!("cinecut-fp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.bin");
        std::fs::write(&p, b"hello world").unwrap();
        let a = fingerprint(&p).unwrap();
        std::fs::write(&p, b"hello World").unwrap();
        let b = fingerprint(&p).unwrap();
        assert_ne!(a, b);
        std::fs::write(&p, b"hello world").unwrap();
        assert_eq!(a, fingerprint(&p).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
