//! Synthetic, reproducible media fixtures generated with FFmpeg test sources.
//!
//! - `red.mp4` / `blue.mp4`: 320x180, 30 fps, 4 s. The top half encodes the source frame
//!   number as 8 black/white blocks (bit 0 on the left); the bottom half is a solid color that
//!   identifies the file. Audio: a 440 Hz (red) or 880 Hz (blue) sine at 48 kHz.
//! - `shots.mp4`: 320x180, 30 fps, 8 s with hard cuts at 2 s, 3 s and 5 s: moving test
//!   pattern [0,2), black [2,3), static bars [3,5), zooming fractal [5,8). Audio: 440 Hz,
//!   silence [2,3), 660 Hz.
//! - `pal43.mp4`: 640x480 (4:3), 25 fps, 3 s, no audio.
//! - `red25.mp4`: like `red.mp4` (frame code, 440 Hz) at 25 fps, for rate conversion.
//! - `tone660.m4a`: audio only, a 660 Hz sine at 48 kHz, 6 s (a "music" source). All sines
//!   have FFmpeg's default amplitude (1/8, -18.1 dBFS), so their levels compare directly.

#![allow(
    dead_code,
    reason = "each integration test binary uses a different subset"
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub fn ffmpeg_available() -> bool {
    let ok = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
        && Command::new("ffprobe")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    if !ok && std::env::var("CINECUT_REQUIRE_FFMPEG").is_ok() {
        panic!("CINECUT_REQUIRE_FFMPEG is set but ffmpeg/ffprobe are not available");
    }
    if !ok {
        eprintln!(
            "SKIPPED: ffmpeg/ffprobe not found (set CINECUT_REQUIRE_FFMPEG=1 to fail instead)"
        );
    }
    ok
}

fn run(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .expect("spawn ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn framecode(color: &str) -> String {
    framecode_at(color, 30)
}

fn framecode_at(color: &str, rate: u32) -> String {
    format!(
        "color=c={color}:s=320x180:r={rate}:d=4,format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*8/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))'"
    )
}

pub fn fixtures() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("cinecut-fixtures-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("fixture dir");
        let enc = ["-c:v", "libx264", "-preset", "veryfast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k"];
        for (name, color, freq) in [("red", "red", 440), ("blue", "blue", 880)] {
            let out = dir.join(format!("{name}.mp4"));
            let mut args: Vec<String> = vec!["-f".into(), "lavfi".into(), "-i".into(), framecode(color), "-f".into(), "lavfi".into(), "-i".into()];
            args.push(format!("sine=f={freq}:sample_rate=48000:d=4"));
            args.extend(enc.iter().map(|s| s.to_string()));
            args.extend(["-shortest".into(), out.to_string_lossy().into_owned()]);
            run(&args.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        }
        let shots = dir.join("shots.mp4");
        let graph = "[0:v][1:v][2:v][3:v]concat=n=4:v=1:a=0,format=yuv420p[v];[4:a][5:a][6:a]concat=n=3:v=0:a=1[a]";
        let mut args: Vec<String> = Vec::new();
        for src in [
            "testsrc2=s=320x180:r=30:d=2",
            "color=c=black:s=320x180:r=30:d=1",
            "smptebars=s=320x180:r=30:d=2",
        ] {
            args.extend(["-f".into(), "lavfi".into(), "-i".into(), src.into()]);
        }
        args.extend(["-f".into(), "lavfi".into(), "-t".into(), "3".into(), "-i".into(), "mandelbrot=s=320x180:r=30".into()]);
        for src in ["sine=f=440:sample_rate=48000:d=2", "anullsrc=r=48000:cl=mono:d=1", "sine=f=660:sample_rate=48000:d=5"] {
            args.extend(["-f".into(), "lavfi".into(), "-i".into(), src.into()]);
        }
        args.extend(["-filter_complex".into(), graph.into(), "-map".into(), "[v]".into(), "-map".into(), "[a]".into()]);
        args.extend(enc.iter().map(|s| s.to_string()));
        args.push(shots.to_string_lossy().into_owned());
        run(&args.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        let red25 = dir.join("red25.mp4");
        let mut args: Vec<String> = vec!["-f".into(), "lavfi".into(), "-i".into(), framecode_at("red", 25), "-f".into(), "lavfi".into(), "-i".into(), "sine=f=440:sample_rate=48000:d=4".into()];
        args.extend(enc.iter().map(|s| s.to_string()));
        args.extend(["-shortest".into(), red25.to_string_lossy().into_owned()]);
        run(&args.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        let pal = dir.join("pal43.mp4");
        run(&["-f", "lavfi", "-i", "testsrc=s=640x480:r=25:d=3", "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", &pal.to_string_lossy()]);
        let tone = dir.join("tone660.m4a");
        run(&["-f", "lavfi", "-i", "sine=f=660:sample_rate=48000:d=6", "-c:a", "aac", "-b:a", "128k", &tone.to_string_lossy()]);
        dir
    })
}

/// A fresh working directory containing copies of (links to) the fixtures.
pub fn workdir(tag: &str) -> PathBuf {
    let src = fixtures();
    let dir = std::env::temp_dir().join(format!("cinecut-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("workdir");
    for f in [
        "red.mp4",
        "blue.mp4",
        "shots.mp4",
        "pal43.mp4",
        "red25.mp4",
        "tone660.m4a",
    ] {
        std::fs::copy(src.join(f), dir.join(f)).expect("copy fixture");
    }
    dir.canonicalize().expect("canonical workdir")
}

/// A stub `whisper-cli` and its model file for speech checks: it answers for the passes of a
/// check from 1 s ("we run home"; every second pass has "walk"), whose cuts start at 0.7 s
/// (three narrow passes) and 0 s (three wide ones), and logs one line per run to `runs.txt`.
/// While a file `slow` exists beside it, it hangs.
#[cfg(unix)]
pub fn whisper_stub(dir: &Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "whisper.cpp version: 0.0-stub"; exit 0; fi
dir=$(dirname "$0")
echo run >> "$dir/runs.txt"
[ -e "$dir/slow" ] && exec sleep 60
word() { echo "{\"offsets\":{\"from\":$1,\"to\":$(($1 + 300))},\"text\":\" $2\"}"; }
while [ $# -gt 0 ]; do
  if [ "$1" = -f ]; then
    case "$2" in *pass[012].wav) at=400 ;; *) at=1100 ;; esac
    case "$2" in *pass[024].wav) verb=run ;; *) verb=walk ;; esac
    echo "{\"transcription\":[$(word $at we),$(word $((at + 400)) $verb),$(word $((at + 800)) home)]}" > "$2.json"
    shift
  fi
  shift
done
"#;
    let bin = dir.join("whisper-cli");
    std::fs::write(&bin, script).expect("stub");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("stub mode");
    let model = dir.join("ggml-stub.bin");
    std::fs::write(&model, b"not a real model").expect("stub model");
    (bin, model)
}

/// Decode the frame code (top-half bit blocks) from an RGB frame.
pub fn read_framecode(img: &cinecut_perception::Image) -> u32 {
    let y = img.h / 4;
    let mut n = 0;
    for b in 0..8 {
        let x = img.w * (2 * b + 1) / 16;
        let [r, g, bl] = img.get(x, y);
        let luma = (r as u32 * 299 + g as u32 * 587 + bl as u32 * 114) / 1000;
        if luma > 128 {
            n |= 1 << b;
        }
    }
    n
}

/// "red", "blue" or "black" from the bottom-half color.
pub fn read_color(img: &cinecut_perception::Image) -> &'static str {
    let [r, g, b] = img.get(img.w / 2, img.h * 3 / 4);
    if r > 150 && g < 90 && b < 90 {
        "red"
    } else if b > 150 && r < 90 && g < 90 {
        "blue"
    } else if r < 40 && g < 40 && b < 40 {
        "black"
    } else {
        "other"
    }
}

/// Dominant frequency estimate from zero crossings of mono f32 samples.
pub fn zero_cross_hz(samples: &[f32], rate: u32) -> f64 {
    let crossings = samples
        .windows(2)
        .filter(|w| (w[0] <= 0.0) != (w[1] <= 0.0))
        .count();
    crossings as f64 / 2.0 / (samples.len() as f64 / rate as f64)
}

/// Level in dBFS of the `freq` component of mono f32 samples: the amplitude of a sine at that
/// frequency (Goertzel/DTFT at exactly `freq`, Hann window), so mixed tones are measured
/// separately. A full-scale sine reads 0 dB; FFmpeg's default `sine` source reads -18.1 dB.
pub fn tone_db(samples: &[f32], rate: u32, freq: f64) -> f64 {
    let n = samples.len();
    if n < 2 {
        return f64::NEG_INFINITY;
    }
    let (mut re, mut im, mut wsum) = (0.0f64, 0.0f64, 0.0f64);
    for (i, &v) in samples.iter().enumerate() {
        let w = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / (n - 1) as f64).cos();
        let ph = std::f64::consts::TAU * freq * i as f64 / rate as f64;
        re += v as f64 * w * ph.cos();
        im -= v as f64 * w * ph.sin();
        wsum += w;
    }
    let amp = 2.0 * re.hypot(im) / wsum;
    20.0 * amp.max(1e-12).log10()
}

/// Decode mono f32 audio of `[from, from+dur)` seconds from a file.
pub fn decode_audio(path: &Path, from: f64, dur: f64) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-ss",
            &format!("{from}"),
            "-t",
            &format!("{dur}"),
            "-i",
        ])
        .arg(path)
        .args(["-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .output()
        .expect("decode audio");
    out.stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

/// Integrated loudness (LUFS) and sample peak (dBFS) of a file, measured by FFmpeg's own
/// `ebur128` filter (independent of Cinecut's analyzer).
pub fn ebur128(path: &Path) -> (f64, f64) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-nostats", "-hide_banner", "-i"])
        .arg(path)
        .args(["-filter_complex", "ebur128=peak=sample", "-f", "null", "-"])
        .output()
        .expect("run ebur128");
    let text = String::from_utf8_lossy(&out.stderr);
    let summary = text.rsplit("Summary:").next().unwrap_or("");
    let value = |key: &str| -> f64 {
        summary
            .lines()
            .find_map(|l| l.trim().strip_prefix(key))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("no '{key}' in ebur128 output:\n{text}"))
    };
    (value("I:"), value("Peak:"))
}
