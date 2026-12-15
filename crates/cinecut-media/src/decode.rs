//! Frame extraction and streaming analysis decodes.

use crate::backend::Backend;
use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use cinecut_core::time::{Rate, Time};
use cinecut_perception::audio::{AudioAnalysis, AudioAnalyzer, AudioParams};
use cinecut_perception::image::Image;
use cinecut_perception::video::{VideoAnalysis, VideoAnalyzer, VideoParams};
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// Analysis frame size: tiny luma frames are enough for cut, black and freeze detection.
pub const ANALYSIS_W: usize = 64;
pub const ANALYSIS_H: usize = 36;

fn os(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// Fit a display size into `max_w` x `max_h`, preserving aspect, with even dimensions.
pub fn fit_size(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (sw, sh) = (src_w.max(2) as f64, src_h.max(2) as f64);
    let scale = (max_w as f64 / sw).min(max_h as f64 / sh).min(1.0);
    let even = |v: f64| ((v.round() as u32) / 2 * 2).max(2);
    (even(sw * scale), even(sh * scale))
}

/// Decode the frame presented at source time `t` (the first frame at or after `t`), scaled
/// to exactly `w` x `h`.
pub fn extract_frame(
    backend: &Backend,
    path: &Path,
    t: Time,
    w: u32,
    h: u32,
    cancel: &CancelToken,
) -> Result<Image, MediaError> {
    let mut args = os(&[
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file",
        "-ss",
    ]);
    args.push(t.max(Time::ZERO).decimal_secs().into());
    args.push("-i".into());
    args.push(Backend::input(path));
    args.extend(os(&[
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-an",
        "-sn",
        "-dn",
        "-vf",
    ]));
    args.push(format!("scale={w}:{h}:flags=bicubic,format=rgb24").into());
    args.extend(os(&["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]));
    let expect = w as usize * h as usize * 3;
    let (out, fin) = process::run(
        &backend.ffmpeg,
        &args,
        Limits {
            timeout: Duration::from_secs(60),
            max_stdout: expect + 1,
        },
        cancel,
    )?;
    process::check(&fin, "frame extraction")?;
    if out.len() < expect {
        return Err(MediaError::Failed {
            what: format!("frame extraction at {}", t.clock()),
            code: None,
            stderr: "no frame at this time (past the end of the stream?)".into(),
        });
    }
    Image::from_rgb(w, h, out[..expect].to_vec())
        .ok_or_else(|| MediaError::Parse("frame size mismatch".into()))
}

/// Extract several frames with bounded parallelism; results keep the order of `times`.
pub fn extract_frames(
    backend: &Backend,
    path: &Path,
    times: &[Time],
    w: u32,
    h: u32,
    cancel: &CancelToken,
) -> Vec<Result<Image, MediaError>> {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 6);
    let mut results: Vec<Option<Result<Image, MediaError>>> =
        (0..times.len()).map(|_| None).collect();
    for (chunk_idx, chunk) in times.chunks(workers).enumerate() {
        let out: Vec<Result<Image, MediaError>> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|&t| s.spawn(move || extract_frame(backend, path, t, w, h, cancel)))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(MediaError::Io("extraction thread panicked".into()))
                    })
                })
                .collect()
        });
        for (k, r) in out.into_iter().enumerate() {
            results[chunk_idx * workers + k] = Some(r);
        }
    }
    results
        .into_iter()
        .map(|r| r.unwrap_or(Err(MediaError::Cancelled)))
        .collect()
}

fn pts_time(line: &str) -> Option<String> {
    let i = line.find(" pts_time:")?;
    let rest = &line[i + 10..];
    Some(rest.split_whitespace().next().unwrap_or("").to_string())
}

fn analysis_timeout(duration: Time) -> Limits {
    let secs = 120 + (duration.as_secs_f64().max(0.0) * 3.0) as u64;
    Limits {
        timeout: Duration::from_secs(secs),
        max_stdout: usize::MAX,
    }
}

/// Decode every frame at 64x36 luma and run structural analysis. Frame times come from the
/// decoder (`showinfo`), normalized so that `origin` (the container start) is source time 0.
pub fn analyze_video(
    backend: &Backend,
    path: &Path,
    origin: Time,
    duration: Time,
    fallback_rate: Rate,
    cancel: &CancelToken,
) -> Result<VideoAnalysis, MediaError> {
    let mut args = os(&[
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "info",
        "-protocol_whitelist",
        "file",
        "-i",
    ]);
    args.push(Backend::input(path));
    args.extend(os(&[
        "-map",
        "0:v:0",
        "-an",
        "-sn",
        "-dn",
        "-fps_mode",
        "passthrough",
        "-vf",
    ]));
    args.push(format!("scale={ANALYSIS_W}:{ANALYSIS_H}:flags=area,format=gray,showinfo").into());
    args.extend(os(&["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"]));
    let mut an = VideoAnalyzer::new(ANALYSIS_W, ANALYSIS_H);
    let frame = ANALYSIS_W * ANALYSIS_H;
    let fin = process::run_stream(
        &backend.ffmpeg,
        &args,
        analysis_timeout(duration),
        cancel,
        frame,
        pts_time,
        &mut |buf| {
            if buf.len() == frame {
                an.push(Time::ZERO, buf);
            }
            true
        },
    )?;
    process::check(&fin, "video analysis")?;
    let pts: Vec<Time> = fin
        .kept
        .iter()
        .filter_map(|s| Time::parse_secs(s).ok())
        .map(|t| t.saturating_sub(origin).max(Time::ZERO))
        .collect();
    if !an.retime(&pts) {
        an.retime_uniform(fallback_rate);
    }
    Ok(an.finish(duration, &VideoParams::default()))
}

/// Decode the first audio stream as interleaved f32 at its native rate and channel count.
pub fn analyze_audio(
    backend: &Backend,
    path: &Path,
    sample_rate: u32,
    channels: u32,
    duration: Time,
    cancel: &CancelToken,
) -> Result<AudioAnalysis, MediaError> {
    let sr = sample_rate.clamp(8_000, 384_000);
    let ch = channels.clamp(1, 32);
    let mut args = os(&[
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file",
        "-i",
    ]);
    args.push(Backend::input(path));
    args.extend(os(&[
        "-map",
        "0:a:0",
        "-vn",
        "-sn",
        "-dn",
        "-acodec",
        "pcm_f32le",
        "-f",
        "f32le",
        "-ar",
    ]));
    args.push(sr.to_string().into());
    args.push("-ac".into());
    args.push(ch.to_string().into());
    args.push("pipe:1".into());
    let mut an = AudioAnalyzer::new(sr, ch, AudioParams::default());
    let frame_bytes = 4 * ch as usize;
    let mut samples: Vec<f32> = Vec::with_capacity(4096 * ch as usize);
    let fin = process::run_stream(
        &backend.ffmpeg,
        &args,
        analysis_timeout(duration),
        cancel,
        4096 * frame_bytes,
        |_| None,
        &mut |buf| {
            samples.clear();
            samples.extend(
                buf.chunks_exact(4)
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            );
            an.push(&samples);
            true
        },
    )?;
    process::check(&fin, "audio analysis")?;
    Ok(an.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_size_keeps_aspect_and_even() {
        assert_eq!(fit_size(1920, 1080, 320, 320), (320, 180));
        assert_eq!(fit_size(1080, 1920, 320, 320), (180, 320));
        assert_eq!(fit_size(640, 480, 1280, 1280), (640, 480), "never upscale");
        assert_eq!(fit_size(1919, 1081, 333, 1000), (332, 188));
    }

    #[test]
    fn parses_showinfo_pts_time() {
        let l =
            "[Parsed_showinfo_2 @ 0x7f] n:  12 pts:   6144 pts_time:0.4     duration:512 fmt:gray";
        assert_eq!(pts_time(l).as_deref(), Some("0.4"));
        assert_eq!(pts_time("frame=  10 fps=0.0"), None);
    }
}
