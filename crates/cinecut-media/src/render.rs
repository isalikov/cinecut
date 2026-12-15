//! Compile a `RenderPlan` into one FFmpeg invocation and verify what it produced.
//!
//! Every segment becomes an input seeked to its source in point (`-ss` before `-i`, which is
//! frame-accurate when transcoding). Its video is resampled to the timeline rate, fitted and
//! letterboxed, padded by repeating the last frame if the source runs short, and cut to an
//! exact frame count; its audio is resampled, padded with silence and cut to an exact sample
//! count. Segments are concatenated. Positioned audio layers (music) are decoded from their
//! item start, faded on their full length, cut to the plan range sample-exactly, delayed to
//! their offset and mixed over the concatenated audio with `amix` (no normalization), cut to
//! the plan's exact sample count. Output goes to a temporary file that is renamed into
//! place only after the result has been verified, so a failed render never leaves a
//! truncated file at the destination.

use crate::backend::Backend;
use crate::error::MediaError;
use crate::probe;
use crate::process::{self, CancelToken, Limits};
use cinecut_core::plan::{RenderPlan, SegmentSource};
use cinecut_core::time::Time;
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Inputs per render; longer timelines should be rendered in ranges.
pub const MAX_RENDER_SEGMENTS: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Fast, small: long side at most 640 px, ultrafast encode.
    Preview,
    /// Full timeline resolution, quality encode.
    Final,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderReport {
    pub path: String,
    pub profile: Profile,
    pub width: u32,
    pub height: u32,
    pub expected_frames: i64,
    pub frames: Option<u64>,
    pub expected_duration: Time,
    pub duration: Option<Time>,
    pub has_audio: bool,
    pub sample_rate: Option<u32>,
    pub size_bytes: u64,
    pub encoder: String,
    pub elapsed_ms: u64,
    /// Verification problems; empty when the output matches the plan.
    pub problems: Vec<String>,
}

impl RenderReport {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Output size for a profile.
pub fn output_size(plan: &RenderPlan, profile: Profile) -> (u32, u32) {
    match profile {
        Profile::Final => (plan.width, plan.height),
        Profile::Preview => crate::decode::fit_size(plan.width, plan.height, 640, 640),
    }
}

fn encoder_args(encoder: &str, profile: Profile) -> Vec<String> {
    let v: &[&str] = match (encoder, profile) {
        ("libx264", Profile::Preview) => &[
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "28",
            "-pix_fmt",
            "yuv420p",
        ],
        ("libx264", Profile::Final) => &[
            "-c:v", "libx264", "-preset", "medium", "-crf", "18", "-pix_fmt", "yuv420p",
        ],
        ("h264_videotoolbox", Profile::Preview) => &[
            "-c:v",
            "h264_videotoolbox",
            "-b:v",
            "1500k",
            "-pix_fmt",
            "yuv420p",
        ],
        ("h264_videotoolbox", Profile::Final) => &[
            "-c:v",
            "h264_videotoolbox",
            "-b:v",
            "12M",
            "-pix_fmt",
            "yuv420p",
        ],
        ("libopenh264", _) => &["-c:v", "libopenh264", "-b:v", "6M", "-pix_fmt", "yuv420p"],
        ("h264_mf", _) => &["-c:v", "h264_mf", "-b:v", "8M", "-pix_fmt", "yuv420p"],
        (_, Profile::Preview) => &["-c:v", "mpeg4", "-q:v", "6", "-pix_fmt", "yuv420p"],
        (_, Profile::Final) => &["-c:v", "mpeg4", "-q:v", "2", "-pix_fmt", "yuv420p"],
    };
    v.iter().map(|s| s.to_string()).collect()
}

/// Build the FFmpeg argument vector (without the leading program).
pub fn compile(
    plan: &RenderPlan,
    profile: Profile,
    encoder: &str,
    out: &Path,
) -> Result<Vec<OsString>, MediaError> {
    if plan.segments.is_empty() {
        return Err(MediaError::Unsupported("nothing to render".into()));
    }
    let inputs = plan.segments.len() + plan.audio_layers.len();
    if inputs > MAX_RENDER_SEGMENTS {
        return Err(MediaError::Unsupported(format!(
            "{inputs} segments and audio layers exceed {MAX_RENDER_SEGMENTS} per render; render the timeline in ranges"
        )));
    }
    let (w, h) = output_size(plan, profile);
    let fps = plan.fps.ratio();
    let sr = plan.sample_rate;
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .iter()
        .map(OsString::from)
        .collect();
    let mut graph: Vec<String> = Vec::new();
    let mut input = 0usize;
    let mut concat_in = String::new();
    for (i, seg) in plan.segments.iter().enumerate() {
        let n = seg.frames;
        let s = seg.samples;
        let (vsrc, asrc) = match &seg.source {
            SegmentSource::Media {
                path,
                src_in,
                has_audio,
                ..
            } => {
                let seg_len = plan.fps.frames_to_time(n);
                args.extend(
                    ["-protocol_whitelist", "file", "-ss"]
                        .iter()
                        .map(OsString::from),
                );
                args.push(src_in.decimal_secs().into());
                args.push("-t".into());
                args.push(
                    seg_len
                        .saturating_add(Time::from_millis(500))
                        .decimal_secs()
                        .into(),
                );
                args.push("-i".into());
                args.push(Backend::input(Path::new(path)));
                let k = input;
                input += 1;
                let v = format!(
                    "[{k}:v:0]setpts=PTS-STARTPTS,fps={fps},scale={w}:{h}:force_original_aspect_ratio=decrease:flags=bicubic,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=yuv420p,tpad=stop_mode=clone:stop=-1,trim=end_frame={n},setpts=PTS-STARTPTS"
                );
                let a = if *has_audio {
                    format!(
                        "[{k}:a:0]asetpts=PTS-STARTPTS,aresample={sr},aformat=sample_fmts=fltp:channel_layouts=stereo,apad=whole_len={s},atrim=end_sample={s},asetpts=PTS-STARTPTS"
                    )
                } else {
                    format!("anullsrc=r={sr}:cl=stereo,atrim=end_sample={s},asetpts=PTS-STARTPTS")
                };
                (v, a)
            }
            SegmentSource::Gap => (
                format!(
                    "color=c=black:s={w}x{h}:r={fps},format=yuv420p,setsar=1,trim=end_frame={n},setpts=PTS-STARTPTS"
                ),
                format!("anullsrc=r={sr}:cl=stereo,atrim=end_sample={s},asetpts=PTS-STARTPTS"),
            ),
        };
        let mut v = vsrc;
        let mut a = asrc;
        if seg.fade_in_frames > 0 {
            v.push_str(&format!(
                ",fade=t=in:start_frame=0:nb_frames={}",
                seg.fade_in_frames
            ));
            let ns = plan.fps.frames_to_samples(seg.fade_in_frames, sr).max(1);
            a.push_str(&format!(",afade=t=in:start_sample=0:nb_samples={ns}"));
        }
        if seg.fade_out_frames > 0 {
            v.push_str(&format!(
                ",fade=t=out:start_frame={}:nb_frames={}",
                n - seg.fade_out_frames,
                seg.fade_out_frames
            ));
            let ns = plan.fps.frames_to_samples(seg.fade_out_frames, sr).max(1);
            a.push_str(&format!(
                ",afade=t=out:start_sample={}:nb_samples={ns}",
                (s - ns).max(0)
            ));
        }
        if seg.mute {
            a.push_str(",volume=0");
        } else if seg.gain_db != 0.0 {
            a.push_str(&format!(",volume={:.3}dB", seg.gain_db));
        }
        graph.push(format!("{v}[v{i}]"));
        graph.push(format!("{a}[a{i}]"));
        concat_in.push_str(&format!("[v{i}][a{i}]"));
    }
    let concat_audio = if plan.audio_layers.is_empty() {
        "aout"
    } else {
        "abed"
    };
    graph.push(format!(
        "{concat_in}concat=n={}:v=1:a=1[vout][{concat_audio}]",
        plan.segments.len()
    ));
    if !plan.audio_layers.is_empty() {
        let mut mix_in = String::from("[abed]");
        for (j, layer) in plan.audio_layers.iter().enumerate() {
            // Decode from the item start so fades keep their shape when the range starts
            // inside the item; the head is cut off afterwards.
            let needed = layer.head + layer.samples;
            args.extend(
                ["-protocol_whitelist", "file", "-ss"]
                    .iter()
                    .map(OsString::from),
            );
            args.push(layer.src_in.decimal_secs().into());
            args.push("-t".into());
            args.push(
                Time::from_samples(needed, sr)
                    .saturating_add(Time::from_millis(500))
                    .decimal_secs()
                    .into(),
            );
            args.push("-i".into());
            args.push(Backend::input(Path::new(&layer.path)));
            let k = input;
            input += 1;
            let mut a = format!(
                "[{k}:a:0]asetpts=PTS-STARTPTS,aresample={sr},aformat=sample_fmts=fltp:channel_layouts=stereo,apad=whole_len={needed},atrim=end_sample={needed}"
            );
            if layer.fade_in_samples > 0 {
                a.push_str(&format!(
                    ",afade=t=in:start_sample=0:nb_samples={}",
                    layer.fade_in_samples
                ));
            }
            let fade_out_at = layer.item_samples - layer.fade_out_samples;
            if layer.fade_out_samples > 0 && fade_out_at < needed {
                a.push_str(&format!(
                    ",afade=t=out:start_sample={fade_out_at}:nb_samples={}",
                    layer.fade_out_samples
                ));
            }
            if layer.gain_db != 0.0 {
                a.push_str(&format!(",volume={:.3}dB", layer.gain_db));
            }
            if layer.head > 0 {
                a.push_str(&format!(
                    ",atrim=start_sample={},asetpts=PTS-STARTPTS",
                    layer.head
                ));
            }
            if layer.offset > 0 {
                a.push_str(&format!(",adelay=delays={}S:all=1", layer.offset));
            }
            graph.push(format!("{a}[m{j}]"));
            mix_in.push_str(&format!("[m{j}]"));
        }
        // `duration=first` truncates the mix on FFmpeg 6.1 in some graphs; layers never
        // extend past the plan, so the longest input is the concatenated audio and `atrim`
        // pins the exact sample count.
        graph.push(format!(
            "{mix_in}amix=inputs={}:normalize=0:duration=longest,atrim=end_sample={}[aout]",
            plan.audio_layers.len() + 1,
            plan.total_samples
        ));
    }
    args.push("-filter_complex".into());
    args.push(graph.join(";").into());
    args.extend(
        ["-map", "[vout]", "-map", "[aout]"]
            .iter()
            .map(OsString::from),
    );
    args.extend(
        encoder_args(encoder, profile)
            .into_iter()
            .map(OsString::from),
    );
    args.push("-r".into());
    args.push(fps.into());
    let abr = if profile == Profile::Preview {
        "96k"
    } else {
        "192k"
    };
    args.extend(
        ["-c:a", "aac", "-b:a", abr, "-ac", "2", "-ar"]
            .iter()
            .map(OsString::from),
    );
    args.push(sr.to_string().into());
    args.extend(
        ["-movflags", "+faststart", "-f", "mp4"]
            .iter()
            .map(OsString::from),
    );
    args.push(out.as_os_str().to_os_string());
    Ok(args)
}

fn render_timeout(plan: &RenderPlan, profile: Profile) -> Duration {
    let secs = plan.duration().as_secs_f64().max(1.0);
    let factor = if profile == Profile::Preview {
        4.0
    } else {
        12.0
    };
    Duration::from_secs(60 + (secs * factor) as u64)
}

fn temp_sibling(out: &Path) -> PathBuf {
    let name = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "render".into());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    out.with_file_name(format!(".{name}.{}-{stamp}.part.mp4", std::process::id()))
}

/// Render `plan` to `out` (MP4), verify it, and move it into place. On any failure the
/// destination is left untouched.
pub fn render(
    backend: &Backend,
    plan: &RenderPlan,
    profile: Profile,
    out: &Path,
    cancel: &CancelToken,
) -> Result<RenderReport, MediaError> {
    let encoder = backend.caps.video_encoder.clone().ok_or_else(|| {
        MediaError::Unsupported("no usable video encoder in this FFmpeg build".into())
    })?;
    if !backend.caps.missing_filters.is_empty() {
        return Err(MediaError::Unsupported(format!(
            "FFmpeg lacks required filters: {}",
            backend.caps.missing_filters.join(", ")
        )));
    }
    let tmp = temp_sibling(out);
    let args = compile(plan, profile, &encoder, &tmp)?;
    let t0 = Instant::now();
    let result = process::run(
        &backend.ffmpeg,
        &args,
        Limits {
            timeout: render_timeout(plan, profile),
            max_stdout: 1 << 20,
        },
        cancel,
    )
    .and_then(|(_, fin)| process::check(&fin, "render"));
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let report = verify(backend, plan, profile, &tmp, &encoder, elapsed_ms, cancel);
    match report {
        Ok(mut r) => {
            if let Err(e) = std::fs::rename(&tmp, out) {
                let _ = std::fs::remove_file(&tmp);
                return Err(MediaError::Io(format!(
                    "cannot move render into place: {e}"
                )));
            }
            r.path = out.display().to_string();
            Ok(r)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Probe the output and compare it with the plan.
pub fn verify(
    backend: &Backend,
    plan: &RenderPlan,
    profile: Profile,
    file: &Path,
    encoder: &str,
    elapsed_ms: u64,
    cancel: &CancelToken,
) -> Result<RenderReport, MediaError> {
    let info = probe::probe(backend, file, cancel)?;
    let (w, h) = output_size(plan, profile);
    let mut problems = Vec::new();
    let v = info.video.as_ref();
    match v {
        None => problems.push("output has no video stream".to_string()),
        Some(v) => {
            if (v.width, v.height) != (w, h) {
                problems.push(format!("size {}x{} != expected {w}x{h}", v.width, v.height));
            }
            if v.rate != plan.fps {
                problems.push(format!("frame rate {} != expected {}", v.rate, plan.fps));
            }
            match v.frames {
                Some(f) if f as i64 != plan.total_frames => {
                    problems.push(format!("{f} frames != expected {}", plan.total_frames));
                }
                _ => {}
            }
        }
    }
    let expected_duration = plan.duration();
    let tol = plan.fps.frame_duration();
    let vdur = v.and_then(|v| v.duration);
    if let Some(d) = vdur {
        if d.saturating_sub(expected_duration).0.abs() > tol.0 {
            problems.push(format!(
                "video duration {} != expected {}",
                d, expected_duration
            ));
        }
    }
    let audio = info.audio.as_ref();
    match audio {
        None => problems.push("output has no audio stream".to_string()),
        Some(a) => {
            if a.sample_rate != plan.sample_rate {
                problems.push(format!(
                    "sample rate {} != expected {}",
                    a.sample_rate, plan.sample_rate
                ));
            }
            if let Some(d) = a.duration {
                // AAC adds encoder priming; allow two AAC frames plus one video frame.
                let slack = tol.saturating_add(Time::from_samples(2048, plan.sample_rate));
                if d.saturating_sub(expected_duration).0.abs() > slack.0 {
                    problems.push(format!(
                        "audio duration {} != expected {}",
                        d, expected_duration
                    ));
                }
            }
        }
    }
    let size_bytes = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    let report = RenderReport {
        path: file.display().to_string(),
        profile,
        width: w,
        height: h,
        expected_frames: plan.total_frames,
        frames: v.and_then(|v| v.frames),
        expected_duration,
        duration: vdur,
        has_audio: audio.is_some(),
        sample_rate: audio.map(|a| a.sample_rate),
        size_bytes,
        encoder: encoder.to_string(),
        elapsed_ms,
        problems,
    };
    if report.ok() {
        Ok(report)
    } else {
        Err(MediaError::Failed {
            what: "render verification".into(),
            code: None,
            stderr: report.problems.join("; "),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinecut_core::plan::Segment;
    use cinecut_core::time::Rate;

    fn plan() -> RenderPlan {
        let fps = Rate::fps(30);
        RenderPlan {
            width: 1280,
            height: 720,
            fps,
            sample_rate: 48000,
            start_frame: 0,
            total_frames: 90,
            total_samples: 144000,
            segments: vec![
                Segment {
                    timeline_start: 0,
                    frames: 60,
                    samples: 96000,
                    source: SegmentSource::Media {
                        asset: "a".into(),
                        path: "/m/http://x.mp4".into(),
                        src_in: Time::parse_secs("1.5").unwrap(),
                        has_audio: true,
                    },
                    clip: Some("c".into()),
                    fade_in_frames: 15,
                    fade_out_frames: 0,
                    gain_db: -6.0,
                    mute: false,
                },
                Segment {
                    timeline_start: 60,
                    frames: 30,
                    samples: 48000,
                    source: SegmentSource::Gap,
                    clip: None,
                    fade_in_frames: 0,
                    fade_out_frames: 0,
                    gain_db: 0.0,
                    mute: false,
                },
            ],
            audio_layers: Vec::new(),
            content_id: "x".into(),
        }
    }

    #[test]
    fn compiles_exact_counts_and_safe_inputs() {
        let args = compile(&plan(), Profile::Final, "libx264", Path::new("/out/x.mp4")).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let i = joined.iter().position(|a| a == "-i").unwrap();
        assert_eq!(
            joined[i + 1],
            "file:/m/http://x.mp4",
            "inputs are forced to the file protocol"
        );
        assert_eq!(joined[i - 3], "1.500000000");
        let g = &joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        assert!(g.contains("trim=end_frame=60"), "{g}");
        assert!(g.contains("atrim=end_sample=96000"));
        assert!(g.contains("fade=t=in:start_frame=0:nb_frames=15"));
        assert!(g.contains("afade=t=in:start_sample=0:nb_samples=24000"));
        assert!(g.contains("volume=-6.000dB"));
        assert!(g.contains("color=c=black:s=1280x720:r=30/1"));
        assert!(g.ends_with("[v0][a0][v1][a1]concat=n=2:v=1:a=1[vout][aout]"));
        assert_eq!(joined.last().unwrap(), "/out/x.mp4");
    }

    #[test]
    fn audio_layers_are_delayed_faded_and_mixed() {
        use cinecut_core::plan::AudioLayer;
        let mut p = plan();
        p.audio_layers = vec![
            AudioLayer {
                clip: "bed".into(),
                asset: "song".into(),
                path: "/m/song.m4a".into(),
                src_in: Time::from_secs(10),
                item_samples: 192_000,
                head: 0,
                samples: 72_000,
                offset: 72_000,
                fade_in_samples: 48_000,
                fade_out_samples: 24_000,
                gain_db: -18.0,
            },
            AudioLayer {
                clip: "sting".into(),
                asset: "song".into(),
                path: "/m/song.m4a".into(),
                src_in: Time::ZERO,
                item_samples: 96_000,
                head: 24_000,
                samples: 48_000,
                offset: 0,
                fade_in_samples: 0,
                fade_out_samples: 48_000,
                gain_db: 0.0,
            },
        ];
        let args = compile(&p, Profile::Final, "libx264", Path::new("/out/x.mp4")).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(joined.iter().filter(|a| *a == "-i").count(), 3);
        assert!(joined.contains(&"file:/m/song.m4a".to_string()));
        assert!(
            joined.contains(&"10.000000000".to_string()),
            "bed seeks to its item start"
        );
        let g = &joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        assert!(g.contains("concat=n=2:v=1:a=1[vout][abed]"), "{g}");
        // bed: fade-out lies beyond the rendered part, so only the fade-in is applied.
        assert!(
            g.contains("[1:a:0]asetpts=PTS-STARTPTS,aresample=48000"),
            "{g}"
        );
        assert!(g.contains("apad=whole_len=72000,atrim=end_sample=72000,afade=t=in:start_sample=0:nb_samples=48000,volume=-18.000dB,adelay=delays=72000S:all=1[m0]"), "{g}");
        // sting: decoded from the item start, faded on the full item, head cut afterwards.
        assert!(g.contains("atrim=end_sample=72000,afade=t=out:start_sample=48000:nb_samples=48000,atrim=start_sample=24000,asetpts=PTS-STARTPTS[m1]"), "{g}");
        assert!(
            g.ends_with(
                "[abed][m0][m1]amix=inputs=3:normalize=0:duration=longest,atrim=end_sample=144000[aout]"
            ),
            "{g}"
        );
    }

    #[test]
    fn preview_is_small() {
        let p = plan();
        assert_eq!(output_size(&p, Profile::Preview), (640, 360));
        let args = compile(&p, Profile::Preview, "libx264", Path::new("p.mp4")).unwrap();
        assert!(args.iter().any(|a| a == "ultrafast"));
    }
}
