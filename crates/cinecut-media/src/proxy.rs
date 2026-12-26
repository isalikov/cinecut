//! Proxies: light copies of heavy sources (4K, 10-bit HEVC) for looking and previewing.
//!
//! A proxy is the source as Cinecut's renders see it — the conversions of `render` applied
//! (non-square pixels stretched, BT.601 and full range converted, HDR tone-mapped), tagged SDR
//! BT.709 — fitted into `PROXY_MAX`, with every frame kept at its timestamp (source time 0 at
//! the first frame, like Cinecut's source time). H.264 with a key frame every 12 frames and no
//! B-frames makes frame extraction cheap; the sound is AAC. Final renders never use proxies.

use crate::backend::Backend;
use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use crate::render::{SDR709, convert, stretch, tonemap};
use cinecut_model::plan::SourcePicture;
use cinecut_model::time::Time;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// Proxies fit into this size.
pub const PROXY_MAX: (u32, u32) = (1280, 720);
/// Bump when the proxy recipe changes (cached proxies are rebuilt).
pub const PROXY_VERSION: u32 = 1;

/// The size of a source's proxy: its display size fitted into `PROXY_MAX`, even.
pub fn proxy_size(display: (u32, u32)) -> (u32, u32) {
    crate::decode::fit_size(display.0, display.1, PROXY_MAX.0, PROXY_MAX.1)
}

fn os(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// Write the proxy of `src` (display size `display`, converted as `picture` says) to `out`,
/// through a temporary sibling, so a failed or cancelled build leaves nothing.
pub fn make_proxy(
    backend: &Backend,
    src: &Path,
    picture: &SourcePicture,
    display: (u32, u32),
    duration: Time,
    out: &Path,
    cancel: &CancelToken,
) -> Result<(), MediaError> {
    if picture.hdr.is_some() && !backend.caps.tonemap {
        return Err(MediaError::Unsupported(
            "an HDR source needs FFmpeg's zscale (libzimg) to be tone-mapped into a proxy".into(),
        ));
    }
    let (w, h) = proxy_size(display);
    let tmp = out.with_extension("part.mp4");
    let mut args = os(&["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
    args.extend(os(&["-protocol_whitelist", "file", "-i"]));
    args.push(Backend::input(src));
    args.extend(os(&["-map", "0:v:0", "-map", "0:a:0?", "-vf"]));
    args.push(
        format!(
            "{}scale={w}:{h}:flags=bicubic{},{}setsar=1,format=yuv420p,{SDR709}",
            stretch(picture),
            convert(picture),
            tonemap(picture)
        )
        .into(),
    );
    let video: &[&str] = if backend.caps.video_encoder.as_deref() == Some("libx264") {
        &["-c:v", "libx264", "-preset", "veryfast", "-crf", "20"]
    } else {
        &["-b:v", "8M"]
    };
    if video[0] != "-c:v" {
        let enc = backend.caps.video_encoder.clone().ok_or_else(|| {
            MediaError::Unsupported("no usable video encoder in this FFmpeg build".into())
        })?;
        args.extend(["-c:v".into(), enc.into()]);
    }
    args.extend(os(video));
    args.extend(os(&[
        "-g",
        "12",
        "-bf",
        "0",
        "-pix_fmt",
        "yuv420p",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-color_range",
        "tv",
        "-fps_mode",
        "passthrough",
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
    ]));
    args.push(tmp.as_os_str().to_os_string());
    let secs = duration.as_secs_f64().max(1.0);
    let run = process::run(
        &backend.ffmpeg,
        &args,
        Limits {
            timeout: Duration::from_secs(120 + (secs * 20.0) as u64),
            max_stdout: 1 << 20,
        },
        cancel,
    )
    .and_then(|(_, fin)| process::check(&fin, "proxy"));
    if let Err(e) = run {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        MediaError::Io(format!("cannot move the proxy into place: {e}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxies_fit_into_720p() {
        assert_eq!(proxy_size((3840, 2160)), (1280, 720));
        assert_eq!(proxy_size((2160, 3840)), (404, 720));
        assert_eq!(proxy_size((1280, 720)), (1280, 720));
    }
}
