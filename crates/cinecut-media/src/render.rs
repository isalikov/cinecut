//! Compile a `RenderPlan` into one FFmpeg invocation and verify what it produced.
//!
//! Every segment becomes an input seeked to its source in point (`-ss` before `-i`, which is
//! frame-accurate when transcoding). Its video is resampled to the timeline rate, fitted and
//! letterboxed, padded by repeating the last frame if the source runs short, and cut to an
//! exact frame count; its audio is resampled, padded with silence and cut to an exact sample
//! count. Segments are concatenated. Positioned audio layers (music) are decoded from their
//! item start, faded on their full length, cut to the plan range sample-exactly, delayed to
//! their offset and mixed over the concatenated audio with `amix` (no normalization), cut to
//! the plan's exact sample count. Overlay clips (V2+) are decoded from their item start,
//! cropped, scaled to their transform's even pixel size, given alpha fades and opacity, cut
//! to the range, shifted to their output frame and overlaid in track order; titles go on
//! top. Output goes to a temporary file that is renamed into
//! place only after the result has been verified, so a failed render never leaves a
//! truncated file at the destination.

use crate::backend::Backend;
use crate::error::MediaError;
use crate::painted::{self, At, NoPainters, PaintedFiles, Painters};
use crate::probe;
use crate::process::{self, CancelToken, Limits};
use cinecut_model::plan::{PlannedOverlay, RenderPlan, Segment, SegmentSource, SourcePicture};
use cinecut_model::project::{Curve, Ease, Key, PosKey};
use cinecut_model::time::{Speed, Time};
use cinecut_perception::audio::{AudioAnalysis, AudioAnalyzer, AudioParams};
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub use cinecut_model::plan::MAX_RENDER_INPUTS;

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
    /// Measured integrated loudness (LUFS) and sample peak (dBFS) of the output, and the
    /// master gain applied; filled by the engine when the project has a loudness target.
    pub loudness: Option<f32>,
    pub peak_db: Option<f32>,
    pub gain_db: Option<f64>,
    /// FFmpeg runs whose pictures and sound were joined into the file (1: rendered whole).
    pub parts: usize,
    /// Part pictures and part sounds taken from the part cache instead of rendered.
    pub reused: (usize, usize),
    /// Inputs read from proxies (previews only; set by the engine).
    pub proxies: usize,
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

/// A rendered title image (straight-alpha PNG) and the top-left pixel where it goes, for the
/// plan's title with the same index.
#[derive(Debug, Clone, PartialEq)]
pub struct TitleImage {
    pub path: PathBuf,
    pub x: i64,
    pub y: i64,
}

/// Render the plan's titles at the output size into `dir`.
pub fn title_images(
    plan: &RenderPlan,
    size: (u32, u32),
    dir: &Path,
) -> Result<Vec<TitleImage>, MediaError> {
    let mut out = Vec::new();
    let mut fonts = crate::fonts::Fonts::default();
    for (j, t) in plan.titles.iter().enumerate() {
        let font = fonts.get(&t.style).map_err(MediaError::Io)?;
        let (style, x, y, _, _) =
            cinecut_perception::text::title_layout(&t.text, t.pos, &t.style, font, size);
        let img =
            cinecut_perception::text::render(&t.text, &style, font).map_err(MediaError::Io)?;
        let path = dir.join(format!("title{j}.png"));
        std::fs::write(&path, cinecut_perception::encode::png_rgba(&img))
            .map_err(|e| MediaError::Io(format!("cannot write '{}': {e}", path.display())))?;
        let (x, y) = (x - img.left as i64, y - img.top as i64);
        out.push(TitleImage { path, x, y });
    }
    Ok(out)
}

/// Inputs are seeked this far before the first source time they need, so the source frame
/// shown at the start (which may lie before it) is decoded too.
const SEEK_LEAD: Time = Time(352_800_000);

/// The seek point for a stream that must start at source time `at`, and how far before `at`
/// it lies.
fn seek_point(at: Time) -> (Time, Time) {
    let e = at.saturating_sub(SEEK_LEAD).max(Time::ZERO);
    (e, at.saturating_sub(e))
}

/// `setpts` that puts source time `at` (`off` after the seek point) at 0 and plays at `speed`
/// (an exact ratio). Timestamps stay relative to `at`, not to the first decoded frame, so the
/// `fps` stage (`start_time=0`) picks the source frame nearest to `at + k · speed / fps`
/// wherever `at` falls between source frames — the same frames a longer clip shows there.
pub(crate) fn setpts(speed: Speed, off: Time) -> String {
    let base = if off.0 == 0 {
        "PTS".to_string()
    } else {
        format!("PTS-{}/TB", off.decimal_secs())
    };
    if speed.is_one() {
        format!("setpts={base}")
    } else {
        format!("setpts=({base})*{}/{}", speed.den, speed.num)
    }
}

/// Stretch non-square pixels to the display size (before any fitting).
pub(crate) fn stretch(p: &SourcePicture) -> String {
    match p.stretch {
        Some((w, h)) => format!("scale={w}:{h}:flags=bicubic,setsar=1,"),
        None => String::new(),
    }
}

/// Conversion options for a fitting `scale`: BT.601 values to the BT.709 matrix, full range
/// to limited range.
pub(crate) fn convert(p: &SourcePicture) -> String {
    let mut o = String::new();
    if p.bt601 {
        o.push_str(":in_color_matrix=bt601:out_color_matrix=bt709");
    }
    if p.full_range {
        o.push_str(":in_range=pc:out_range=tv");
    }
    o
}

/// Labels converted frames as SDR BT.709, limited range. Every picture entering the joins
/// and overlays carries it, so no FFmpeg version converts between them on its own.
pub(crate) const SDR709: &str =
    "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";

/// Baked looks of a render: one 3D `.cube` per distinct look (`Look::key`).
pub type LookFiles = std::collections::BTreeMap<String, PathBuf>;

/// Bake every look the plans use (clips, the whole frame, and footage decoded for its effects)
/// into `dir`: the grade, then the LUT file read again and blended by its mix, as one 33³ LUT
/// (`perception::look::bake`).
pub fn bake_looks(plans: &[RenderPlan], dir: &Path) -> Result<LookFiles, MediaError> {
    let mut files = LookFiles::new();
    let looks = plans.iter().flat_map(|p| {
        // A drawn source's look is the painter's.
        let painted = (p.segments.iter().filter_map(|s| s.paint.as_deref()))
            .chain(p.overlays.iter().filter_map(|o| o.paint.as_deref()))
            .filter(|paint| !paint.inputs.is_empty())
            .filter_map(|paint| paint.look.as_ref());
        p.segments
            .iter()
            .filter_map(|s| s.look.as_ref())
            .chain(p.overlays.iter().filter_map(|o| o.look.as_ref()))
            .chain(p.look.as_ref())
            .chain(painted)
    });
    for look in looks {
        let key = look.key();
        if files.contains_key(&key) {
            continue;
        }
        let cube = match &look.lut {
            Some(l) => {
                let text = std::fs::read_to_string(&l.path)
                    .map_err(|e| MediaError::Io(format!("cannot read LUT '{}': {e}", l.path)))?;
                let cube = cinecut_perception::look::parse_cube(&text)
                    .map_err(|e| MediaError::Parse(format!("LUT '{}': {e}", l.path)))?;
                Some((cube, l.mix))
            }
            None => None,
        };
        let text = cinecut_perception::look::bake(&look.grade, cube.as_ref().map(|(c, m)| (c, *m)));
        let file = dir.join(format!("look{}.cube", files.len()));
        std::fs::write(&file, text).map_err(|e| MediaError::Io(e.to_string()))?;
        files.insert(key, file);
    }
    Ok(files)
}

/// The filters that apply a baked look, ending with a comma (empty without a look): to
/// 16-bit RGB with the BT.709 matrix, `lut3d`, back to limited-range BT.709 YUV. `alpha` keeps
/// an alpha plane through the LUT.
pub(crate) fn look_filter(
    look: Option<&cinecut_model::look::Look>,
    files: &LookFiles,
    alpha: bool,
) -> Result<String, MediaError> {
    let Some(look) = look else {
        return Ok(String::new());
    };
    let file = files
        .get(&look.key())
        .ok_or_else(|| MediaError::Unsupported("a look was not baked before rendering".into()))?;
    Ok(format!(
        "scale=in_color_matrix=bt709:in_range=tv,format={},lut3d=file='{}':interp=tetrahedral,scale=out_color_matrix=bt709:out_range=tv,",
        if alpha { "gbrap16le" } else { "gbrp16le" },
        file.to_string_lossy().replace('\'', "'\\''")
    ))
}

/// Tone mapping of an HDR (PQ or HLG, BT.2020) picture to SDR BT.709: to linear light at a
/// 100-nit reference, to BT.709 primaries, Hable curve, back to the BT.709 transfer and
/// matrix. Needs FFmpeg's `zscale` (libzimg) and `tonemap`.
pub(crate) fn tonemap(p: &SourcePicture) -> String {
    match &p.hdr {
        Some(t) => format!(
            "zscale=tin={t}:min=bt2020nc:pin=bt2020:rin=tv:t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,"
        ),
        None => String::new(),
    }
}

/// Drops the seek lead from a stream's sound (sample-exact).
fn lead_trim(off: Time, sr: u32) -> String {
    let n = off.to_samples(sr);
    if n > 0 {
        format!(",atrim=start_sample={n},asetpts=PTS-STARTPTS")
    } else {
        String::new()
    }
}

/// `atempo` stages that play sound at `speed` with its pitch kept, each within 0.5..2 (the
/// range every supported FFmpeg accepts); empty at normal speed.
fn atempo(speed: Speed) -> String {
    if speed.is_one() {
        return String::new();
    }
    let mut s = speed.as_f64();
    let mut out = String::new();
    while s > 2.0 {
        out.push_str(",atempo=2");
        s /= 2.0;
    }
    while s < 0.5 {
        out.push_str(",atempo=0.5");
        s /= 0.5;
    }
    out.push_str(&format!(",atempo={s:.6}"));
    out
}

/// A number for an FFmpeg expression.
fn num(v: f64) -> String {
    format!("{v:.6}")
}

/// A piecewise FFmpeg expression of `var` (seconds) through `(seconds, value, curve)` points,
/// each point's curve to the next, held before the first and after the last point — the same
/// curve as `cinecut_model::project::key_value`.
fn piecewise(points: &[(f64, f64, Curve)], var: &str) -> String {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return "0".into();
    };
    if points.len() == 1 {
        return num(first.1);
    }
    let mut e = num(last.1);
    for w in points.windows(2).rev() {
        let ((t0, v0, c), (t1, v1, _)) = (w[0], w[1]);
        let u = format!("({var}-{})/{}", num(t0), num((t1 - t0).max(1e-9)));
        let seg = match c.ease {
            Ease::Linear => format!("{}+({})*{u}", num(v0), num(v1 - v0)),
            Ease::Hold => num(v0),
            ease => {
                let (a, b) = c.span.unwrap_or((0.0, 1.0));
                let x = if c.span.is_none() {
                    format!("({u})")
                } else {
                    format!("({}+{}*{u})", num(a), num(b - a))
                };
                let f = match ease {
                    Ease::Ease => format!("{x}*{x}*(3-2*{x})"),
                    Ease::EaseIn => format!("{x}*{x}"),
                    _ => format!("{x}*(2-{x})"),
                };
                let (fa, fb) = (ease.f(a), ease.f(b));
                if c.span.is_none() {
                    format!("{}+({})*{f}", num(v0), num(v1 - v0))
                } else {
                    format!(
                        "{}+({})*({f}-{})/{}",
                        num(v0),
                        num(v1 - v0),
                        num(fa),
                        num((fb - fa).max(1e-12))
                    )
                }
            }
        };
        e = format!("if(lt({var},{}),{seg},{e})", num(t1));
    }
    format!("if(lt({var},{}),{},{e})", num(first.0), num(first.1))
}

fn key_points(keys: &[Key]) -> Vec<(f64, f64, Curve)> {
    keys.iter()
        .map(|k| (k.at.as_secs_f64(), k.v, k.curve))
        .collect()
}

/// `t` shifted by `offset` seconds, for expressions in item-local time.
fn local_t(var: &str, offset: f64) -> String {
    if offset == 0.0 {
        var.to_string()
    } else {
        format!("({var}+{})", num(offset))
    }
}

/// Volume keyframes in dB as a per-frame `volume` stage (frames of 256 samples, so a ramp
/// moves in 5 ms steps at 48 kHz); `offset` is the item-local time of the stream's start.
fn volume_keys(keys: &[Key], offset: f64) -> String {
    format!(
        ",asetnsamples=n=256:p=0,volume=volume='pow(10,({})/20)':eval=frame",
        piecewise(&key_points(keys), &local_t("t", offset))
    )
}

/// The frames a run keeps of a segment's graph: `skip..end` after resampling, of a source played
/// at `speed`. A segment's own are `Cut::of`; footage that cannot be seeked to a frame is decoded
/// through one graph from the clip's start whatever frames a part keeps (`painted::link`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cut {
    pub speed: Speed,
    pub skip: i64,
    pub end: i64,
}

impl Cut {
    pub(crate) fn of(seg: &Segment) -> Cut {
        Cut {
            speed: seg.speed,
            skip: seg.skip,
            end: seg.skip + seg.frames,
        }
    }
}

/// The input of a segment's source, seeked before the first frame it needs, and how far
/// before its in point the seek lands.
pub(crate) fn segment_input(
    plan: &RenderPlan,
    cut: Cut,
    src_in: Time,
    path: &str,
) -> (Vec<OsString>, Time) {
    let (seek, off) = seek_point(src_in);
    let seg_len = cut.speed.src(plan.fps.frames_to_time(cut.end));
    let mut args: Vec<OsString> = ["-protocol_whitelist", "file", "-ss"]
        .iter()
        .map(OsString::from)
        .collect();
    args.push(seek.decimal_secs().into());
    args.push("-t".into());
    args.push(
        seg_len
            .saturating_add(off)
            .saturating_add(Time::from_millis(500))
            .decimal_secs()
            .into(),
    );
    args.push("-i".into());
    args.push(Backend::input(Path::new(path)));
    (args, off)
}

/// A segment's picture from input `k`: resampled to the timeline rate, stretched, fitted and
/// letterboxed, converted, graded (`look`, from `look_filter`), padded by repeating its last
/// frame and cut to its frames.
pub(crate) fn segment_picture(
    k: usize,
    plan: &RenderPlan,
    cut: Cut,
    picture: &SourcePicture,
    off: Time,
    (w, h): (u32, u32),
    look: &str,
) -> String {
    let fps = plan.fps.ratio();
    format!(
        "[{k}:v:0]{},fps={fps}:start_time=0,{}scale={w}:{h}:force_original_aspect_ratio=decrease:flags=bicubic{},pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,{}{look}setsar=1,format=yuv420p,{SDR709},tpad=stop_mode=clone:stop=-1,trim={}end_frame={},setpts=PTS-STARTPTS",
        setpts(cut.speed, off),
        stretch(picture),
        convert(picture),
        tonemap(picture),
        if cut.skip > 0 {
            format!("start_frame={}:", cut.skip)
        } else {
            String::new()
        },
        cut.end
    )
}

/// The frame of an overlay item its picture is decoded from: its start when a fade reaches
/// into the shown part (fades are on the full length) or seeking is not frame-exact (speed,
/// rate conversion), otherwise the first frame shown.
pub(crate) fn overlay_skip(o: &PlannedOverlay) -> i64 {
    skip_for(o, o.seekable)
}

/// The item frame of an overlay's first frame in the graph: `overlay_skip`, except for a
/// painted picture, which holds only the frames the fades need however its source is decoded.
pub(crate) fn graph_skip(o: &PlannedOverlay) -> i64 {
    skip_for(o, o.seekable || o.paint.is_some())
}

fn skip_for(o: &PlannedOverlay, seekable: bool) -> i64 {
    let mut skip = if o.fade_in_frames > o.head || !seekable {
        0
    } else {
        o.head
    };
    if o.fade_out_frames > 0 {
        skip = skip.min(o.total_frames - o.fade_out_frames).max(0);
    }
    skip
}

/// The input of an overlay's source from item frame `skip`, for `needed` frames, and how far
/// before that frame the seek lands.
pub(crate) fn overlay_input(
    plan: &RenderPlan,
    o: &PlannedOverlay,
    skip: i64,
    needed: i64,
) -> (Vec<OsString>, Time) {
    let mut args: Vec<OsString> = ["-protocol_whitelist", "file", "-ss"]
        .iter()
        .map(OsString::from)
        .collect();
    let (seek, off) = seek_point(
        o.src_in
            .saturating_add(o.speed.src(plan.fps.frames_to_time(skip))),
    );
    args.push(seek.decimal_secs().into());
    args.push("-t".into());
    args.push(
        o.speed
            .src(plan.fps.frames_to_time(needed))
            .saturating_add(off)
            .saturating_add(Time::from_millis(500))
            .decimal_secs()
            .into(),
    );
    args.push("-i".into());
    args.push(Backend::input(Path::new(&o.path)));
    (args, off)
}

/// The input of a painted picture (an intermediate file).
fn painted_input(file: &Path) -> Vec<OsString> {
    vec![
        "-protocol_whitelist".into(),
        "file".into(),
        "-i".into(),
        Backend::input(file),
    ]
}

/// What a picture run reads besides the plan: one image per title, the baked looks, and the
/// painted pictures.
#[derive(Clone, Copy)]
struct Pictures<'a> {
    titles: &'a [TitleImage],
    looks: &'a LookFiles,
    painted: &'a PaintedFiles,
}

/// Inputs and filter graph of a plan: the picture when `video`, the sound when `sound` (a
/// picture run builds no sound at all: with its sound sent to a null output, FFmpeg 9 hung
/// in about one run in twelve under load); `master` applies the plan's master stage when it
/// has one; `titles` holds one image per plan title (video only). The graph ends in `[vout]`
/// (with video) and `[aout]` (with sound).
fn build(
    plan: &RenderPlan,
    video: bool,
    sound: bool,
    master: bool,
    (w, h): (u32, u32),
    pictures: Pictures,
) -> Result<(Vec<OsString>, Vec<String>), MediaError> {
    let Pictures { titles, looks, .. } = pictures;
    if video && titles.len() != plan.titles.len() {
        return Err(MediaError::Unsupported(format!(
            "{} title images for {} titles",
            titles.len(),
            plan.titles.len()
        )));
    }
    if plan.segments.is_empty() {
        return Err(MediaError::Unsupported("nothing to render".into()));
    }
    let overlays = if video { plan.overlays.len() } else { 0 };
    let inputs = plan.inputs();
    if inputs > MAX_RENDER_INPUTS {
        return Err(MediaError::Unsupported(format!(
            "{inputs} inputs (segments, audio layers, overlays, titles) exceed {MAX_RENDER_INPUTS} per FFmpeg run; render in parts (plan::parts)"
        )));
    }
    let fps = plan.fps.ratio();
    let sr = plan.sample_rate;
    let mut args: Vec<OsString> = Vec::new();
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
                picture,
                ..
            } => {
                let painted = match (&seg.paint, video) {
                    (Some(_), true) => {
                        Some(pictures.painted.get(&At::Segment(i)).ok_or_else(|| {
                            MediaError::Unsupported(format!(
                                "the painted picture of segment {i} was not made"
                            ))
                        })?)
                    }
                    _ => None,
                };
                // Without video, a source without audio needs no input at all; a painted
                // picture replaces the source's, which then serves the sound only.
                let need = match painted {
                    None => video || *has_audio,
                    Some(_) => sound && *has_audio,
                };
                let (k, off) = if need {
                    let (a, off) = segment_input(plan, Cut::of(seg), *src_in, path);
                    args.extend(a);
                    input += 1;
                    (input - 1, off)
                } else {
                    (usize::MAX, seek_point(*src_in).1)
                };
                let look = if video {
                    look_filter(seg.look.as_ref(), looks, false)?
                } else {
                    String::new()
                };
                let v = match painted {
                    Some(file) => {
                        args.extend(painted_input(file));
                        input += 1;
                        painted::segment_chain(input - 1, plan, seg, &look)
                    }
                    None => segment_picture(k, plan, Cut::of(seg), picture, off, (w, h), &look),
                };
                let a = if *has_audio {
                    let (ss, end) = (seg.skip_samples, seg.skip_samples + s);
                    format!(
                        "[{k}:a:0]asetpts=PTS-STARTPTS,aresample={sr},aformat=sample_fmts=fltp:channel_layouts=stereo{}{},apad=whole_len={end},atrim={}end_sample={end},asetpts=PTS-STARTPTS",
                        lead_trim(off, sr),
                        atempo(seg.speed),
                        if ss > 0 {
                            format!("start_sample={ss}:")
                        } else {
                            String::new()
                        }
                    )
                } else {
                    format!("anullsrc=r={sr}:cl=stereo,atrim=end_sample={s},asetpts=PTS-STARTPTS")
                };
                (v, a)
            }
            SegmentSource::Gap => (
                format!(
                    "color=c=black:s={w}x{h}:r={fps},format=yuv420p,{SDR709},setsar=1,trim=end_frame={n},setpts=PTS-STARTPTS"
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
        } else if !seg.volume_keys.is_empty() {
            a.push_str(&volume_keys(&seg.volume_keys, seg.key_offset.as_secs_f64()));
        } else if seg.gain_db != 0.0 {
            a.push_str(&format!(",volume={:.3}dB", seg.gain_db));
        }
        if video {
            graph.push(format!("{v}[v{i}]"));
            concat_in.push_str(&format!("[v{i}]"));
        }
        if sound {
            graph.push(format!("{a}[a{i}]"));
            concat_in.push_str(&format!("[a{i}]"));
        }
    }
    let master = plan.master.filter(|_| master && sound);
    // Label of the mix before the master stage.
    let premaster = if master.is_some() { "apre" } else { "aout" };
    let concat_audio = if plan.audio_layers.is_empty() {
        premaster
    } else {
        "abed"
    };
    // With overlays or titles, the joined picture is `[vbase]` and the overlays produce `[vout]`.
    let frame_look = video && plan.look.is_some();
    let vlabel = if video && (overlays > 0 || !plan.titles.is_empty() || frame_look) {
        "vbase"
    } else {
        "vout"
    };
    let vout = if video {
        format!("[{vlabel}]")
    } else {
        String::new()
    };
    let dissolves = plan.segments.iter().any(|s| s.dissolve_in > 0);
    let roll = plan.pre_roll > 0 || plan.post_roll > 0;
    if !dissolves && !roll {
        graph.push(format!(
            "{concat_in}concat=n={}:v={}:a={}{vout}{}",
            plan.segments.len(),
            u8::from(video),
            u8::from(sound),
            if sound {
                format!("[{concat_audio}]")
            } else {
                String::new()
            }
        ));
    } else {
        let (v, a) = join_dissolves(plan, &mut graph, video, sound);
        if roll {
            let end = plan.pre_roll + plan.total_frames;
            let aend = plan.pre_roll_samples + plan.total_samples;
            if video {
                graph.push(format!(
                    "[{v}]trim=start_frame={}:end_frame={end},setpts=PTS-STARTPTS[{vlabel}]",
                    plan.pre_roll
                ));
            }
            if sound {
                graph.push(format!(
                    "[{a}]apad=whole_len={aend},atrim=start_sample={}:end_sample={aend},asetpts=PTS-STARTPTS[{concat_audio}]",
                    plan.pre_roll_samples
                ));
            }
        } else {
            if video {
                graph.push(format!("[{v}]null[{vlabel}]"));
            }
            if sound {
                graph.push(format!("[{a}]anull[{concat_audio}]"));
            }
        }
    }
    if sound && !plan.audio_layers.is_empty() {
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
                layer
                    .speed
                    .src(Time::from_samples(needed, sr))
                    .saturating_add(Time::from_millis(500))
                    .decimal_secs()
                    .into(),
            );
            args.push("-i".into());
            args.push(Backend::input(Path::new(&layer.path)));
            let k = input;
            input += 1;
            let mut a = format!(
                "[{k}:a:0]asetpts=PTS-STARTPTS,aresample={sr},aformat=sample_fmts=fltp:channel_layouts=stereo{},apad=whole_len={needed},atrim=end_sample={needed}",
                atempo(layer.speed)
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
            if !layer.volume_keys.is_empty() {
                // Decoded from the item start, so `t` is item-local here.
                a.push_str(&volume_keys(&layer.volume_keys, 0.0));
            } else if layer.gain_db != 0.0 {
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
            // Every mix input lasts the whole plan: on FFmpeg 6.1, amix ended the mix early
            // when a layer ended before the V1 sound (with time-stretched V1 sound, and with
            // `duration=first`).
            a.push_str(&format!(",apad=whole_len={}", plan.total_samples));
            graph.push(format!("{a}[m{j}]"));
            mix_in.push_str(&format!("[m{j}]"));
        }
        // Layers never extend past the plan, so `atrim` pins the exact sample count.
        graph.push(format!(
            "{mix_in}amix=inputs={}:normalize=0:duration=longest,atrim=end_sample={}[{premaster}]",
            plan.audio_layers.len() + 1,
            plan.total_samples
        ));
    }
    let mut base = "vbase".to_string();
    // `overlay` pairs pictures by timestamp. `concat` puts out microseconds and an offset in
    // seconds is rounded too, so at 60000/1001 fps an item came a frame late or left a frame
    // early and the picture below flashed at the cut. Every input is therefore put on the
    // timeline's clock, where frame k is k.
    if video && !(plan.overlays.is_empty() && plan.titles.is_empty()) {
        graph.push(format!("[vbase]{}[vclock]", painted::clock(plan)));
        base = "vclock".to_string();
    }
    for (j, o) in plan.overlays.iter().enumerate().filter(|_| video) {
        let Some(r) = o.transform.rect(o.src_size, (w, h)) else {
            return Err(MediaError::Unsupported(format!(
                "overlay '{}' has an empty picture",
                o.clip
            )));
        };
        let painted = match &o.paint {
            Some(_) => Some(pictures.painted.get(&At::Overlay(j)).ok_or_else(|| {
                MediaError::Unsupported(format!(
                    "the painted picture of overlay '{}' was not made",
                    o.clip
                ))
            })?),
            None => None,
        };
        let skip = graph_skip(o);
        let needed = o.head - skip + o.frames;
        let off = match painted {
            Some(file) => {
                args.extend(painted_input(file));
                Time::ZERO
            }
            None => {
                let (a, off) = overlay_input(plan, o, skip, needed);
                args.extend(a);
                off
            }
        };
        let k = input;
        input += 1;
        let (cx, cy, cw, ch) = r.crop;
        // Keyframes: in this chain `t` counts from the first decoded frame (item frame `skip`);
        // in `overlay`, `t` is output time.
        let decoded = local_t("t", plan.fps.frames_to_time(skip).as_secs_f64());
        let scale = if o.keys.scale.is_empty() {
            format!("scale={}:{}", r.w, r.h)
        } else {
            let fit = (w as f64 / cw as f64).min(h as f64 / ch as f64);
            let s = piecewise(&key_points(&o.keys.scale), &decoded);
            format!(
                "scale=w='max(2,2*round({cw}*{}*({s})/2))':h='max(2,2*round({ch}*{}*({s})/2))':eval=frame",
                num(fit),
                num(fit)
            )
        };
        // Opacity keys: `lut` has no time variable, so geq scales the alpha plane per frame.
        // geq keeps the frame size it started with, so with animated scale it runs before
        // `scale` (on the constant-size crop).
        let opacity = (!o.keys.opacity.is_empty()).then(|| {
            format!(
                "geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='alpha(X,Y)*({})'",
                piecewise(
                    &key_points(&o.keys.opacity),
                    &local_t("T", plan.fps.frames_to_time(skip).as_secs_f64())
                )
            )
        });
        let early = match &opacity {
            Some(g) if !o.keys.scale.is_empty() => format!("format=yuva420p,{g},"),
            _ => String::new(),
        };
        let mut c = match painted {
            None => format!(
                "[{k}:v:0]{},fps={fps}:start_time=0,{}crop={cw}:{ch}:{cx}:{cy},{early}{scale}:flags=bicubic{},{}{}setsar=1,format=yuva420p,{SDR709},tpad=stop_mode=clone:stop=-1,trim=end_frame={needed}",
                setpts(o.speed, off),
                stretch(&o.picture),
                convert(&o.picture),
                tonemap(&o.picture),
                look_filter(o.look.as_ref(), looks, true)?,
            ),
            // The painted picture has the frame's size and is converted; only a drawing
            // without effects keeps its crop (in the picture's pixels) and look here.
            Some(_) => {
                let crop = match o.transform.rect((w, h), (w, h)) {
                    Some(q) if o.transform.crop != [0.0; 4] => {
                        let (x, y, cw, ch) = q.crop;
                        format!("crop={cw}:{ch}:{x}:{y},")
                    }
                    _ => String::new(),
                };
                format!(
                    "[{k}:v:0]{},fps={fps}:start_time=0,{crop}{early}{scale}:flags=bicubic,{}setsar=1,format=yuva420p,{SDR709},trim=end_frame={needed}",
                    painted::clock(plan),
                    look_filter(o.look.as_ref(), looks, true)?,
                )
            }
        };
        if o.fade_in_frames > 0 && skip == 0 {
            c.push_str(&format!(",fade=t=in:s=0:n={}:alpha=1", o.fade_in_frames));
        }
        let fade_out_at = o.total_frames - o.fade_out_frames - skip;
        if o.fade_out_frames > 0 && fade_out_at < needed {
            c.push_str(&format!(
                ",fade=t=out:s={fade_out_at}:n={}:alpha=1",
                o.fade_out_frames
            ));
        }
        if let Some(g) = opacity.as_ref().filter(|_| early.is_empty()) {
            c.push_str(&format!(",{g}"));
        } else if opacity.is_none() && o.transform.opacity < 1.0 {
            c.push_str(&format!(",lut=a=val*{:.4}", o.transform.opacity.max(0.0)));
        }
        if o.head > skip {
            c.push_str(&format!(",trim=start_frame={}", o.head - skip));
        }
        c.push_str(&format!(",{}+{}[o{j}]", painted::clock(plan), o.offset));
        graph.push(c);
        let next = if j + 1 == plan.overlays.len() && plan.titles.is_empty() && !frame_look {
            "vout".to_string()
        } else {
            format!("vo{j}")
        };
        let pos = if o.keys.pos.is_empty() && o.keys.scale.is_empty() {
            format!("x={}:y={}", r.x, r.y)
        } else {
            // Item-local time from output time; the centre moves, the size may change.
            let at = local_t(
                "t",
                plan.fps.frames_to_time(o.head).as_secs_f64()
                    - plan.fps.frames_to_time(o.offset).as_secs_f64(),
            );
            let (xs, ys) = if o.keys.pos.is_empty() {
                (num(o.transform.x), num(o.transform.y))
            } else {
                let xs: Vec<Key> = o.keys.pos.iter().map(PosKey::x).collect();
                let ys: Vec<Key> = o.keys.pos.iter().map(PosKey::y).collect();
                (
                    piecewise(&key_points(&xs), &at),
                    piecewise(&key_points(&ys), &at),
                )
            };
            format!("x='2*round((({xs})*W-w/2)/2)':y='2*round((({ys})*H-h/2)/2)':eval=frame")
        };
        graph.push(format!(
            "[{base}][o{j}]overlay={pos}:eof_action=pass:format=auto[{next}]"
        ));
        base = next;
    }
    if frame_look {
        // The whole frame's look: after the overlays, before the titles.
        let next = if plan.titles.is_empty() {
            "vout"
        } else {
            "vlook"
        };
        graph.push(format!(
            "[{base}]{}format=yuv420p,{SDR709}[{next}]",
            look_filter(plan.look.as_ref(), looks, false)?
        ));
        base = next.to_string();
    }
    if video && !plan.titles.is_empty() {
        for (j, (t, img)) in plan.titles.iter().zip(titles).enumerate() {
            // The image loops for the title's full length; fades are on that length, then the
            // head (a range starting inside the title) is cut and the rest shifted to its
            // output frame.
            args.extend(["-framerate"].iter().map(OsString::from));
            args.push(fps.clone().into());
            args.extend(["-loop", "1", "-t"].iter().map(OsString::from));
            args.push(
                plan.fps
                    .frames_to_time(t.total_frames)
                    .saturating_add(Time::from_millis(500))
                    .decimal_secs()
                    .into(),
            );
            args.push("-i".into());
            args.push(Backend::input(&img.path));
            let k = input;
            input += 1;
            let mut c = format!("[{k}:v:0]trim=end_frame={},format=rgba", t.total_frames);
            if t.fade_in_frames > 0 {
                c.push_str(&format!(",fade=t=in:s=0:n={}:alpha=1", t.fade_in_frames));
            }
            if t.fade_out_frames > 0 {
                c.push_str(&format!(
                    ",fade=t=out:s={}:n={}:alpha=1",
                    t.total_frames - t.fade_out_frames,
                    t.fade_out_frames
                ));
            }
            if t.head > 0 {
                c.push_str(&format!(",trim=start_frame={}", t.head));
            }
            // Converted to YUV with the BT.709 matrix here: left to `overlay`, the RGBA input
            // made it blend the whole picture in RGB, converting V1 with a matrix chosen by
            // the FFmpeg version.
            c.push_str(&format!(
                ",scale=out_color_matrix=bt709:out_range=tv,format=yuva420p,{SDR709},{}+{}[t{j}]",
                painted::clock(plan),
                t.offset
            ));
            graph.push(c);
            let next = if j + 1 == plan.titles.len() {
                "vout".to_string()
            } else {
                format!("vt{j}")
            };
            graph.push(format!(
                "[{base}][t{j}]overlay=x={}:y={}:eof_action=pass:format=auto[{next}]",
                img.x, img.y
            ));
            base = next;
        }
    }
    if let Some(m) = master {
        // One gain, then a sample-peak limiter with its lookahead delay compensated
        // (`latency=1`) and auto-level off; apad/atrim pin the exact length.
        let t = plan.total_samples;
        graph.push(format!(
            "[apre]volume={:.3}dB,alimiter=limit={:.6}:level=0:latency=1,apad=whole_len={t},atrim=end_sample={t}[aout]",
            m.gain_db,
            10f64.powf(m.limit_db / 20.0).clamp(0.0625, 1.0)
        ));
    }
    Ok((args, graph))
}

/// The whole render as one FFmpeg run (picture and sound together), for inspecting the graph
/// in tests. Renders run the picture and the sound separately (`render_parts`).
#[cfg(test)]
pub fn compile(
    plan: &RenderPlan,
    profile: Profile,
    encoder: &str,
    out: &Path,
    titles: &[TitleImage],
) -> Result<Vec<OsString>, MediaError> {
    let fps = plan.fps.ratio();
    let sr = plan.sample_rate;
    let mut args = graph_args(
        plan,
        true,
        profile,
        titles,
        &LookFiles::new(),
        &PaintedFiles::new(),
    )?;
    args.extend(
        ["-map", "[vtag]", "-map", "[aout]"]
            .iter()
            .map(OsString::from),
    );
    args.extend(video_args(encoder, profile, &fps));
    args.extend(aac_args(profile, sr));
    args.extend(
        ["-movflags", "+faststart", "-f", "mp4"]
            .iter()
            .map(OsString::from),
    );
    args.push(out.as_os_str().to_os_string());
    Ok(args)
}

/// The common head of a render command: inputs and the filter graph, picture labelled
/// `[vtag]` (SDR BT.709), sound `[aout]` when `sound`.
fn graph_args(
    plan: &RenderPlan,
    sound: bool,
    profile: Profile,
    titles: &[TitleImage],
    looks: &LookFiles,
    painted: &PaintedFiles,
) -> Result<Vec<OsString>, MediaError> {
    let (inputs, mut graph) = build(
        plan,
        true,
        sound,
        true,
        output_size(plan, profile),
        Pictures {
            titles,
            looks,
            painted,
        },
    )?;
    // The frames carry their colour properties into the encoder: SDR BT.709, limited range.
    graph.push(format!("[vout]{SDR709}[vtag]"));
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .iter()
        .map(OsString::from)
        .collect();
    args.extend(inputs);
    args.push("-filter_complex".into());
    args.push(graph.join(";").into());
    Ok(args)
}

/// Picture encoding: the encoder, SDR BT.709 tags, constant frame rate.
fn video_args(encoder: &str, profile: Profile, fps: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = encoder_args(encoder, profile)
        .into_iter()
        .map(OsString::from)
        .collect();
    args.extend(
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-r",
            fps,
        ]
        .iter()
        .map(OsString::from),
    );
    args
}

/// Sound encoding: stereo AAC at the plan's rate.
fn aac_args(profile: Profile, sr: u32) -> Vec<OsString> {
    let abr = if profile == Profile::Preview {
        "96k"
    } else {
        "192k"
    };
    let mut args: Vec<OsString> = ["-c:a", "aac", "-b:a", abr, "-ac", "2", "-ar"]
        .iter()
        .map(OsString::from)
        .collect();
    args.push(sr.to_string().into());
    args
}

/// The picture of one part of a render in parts, encoded as the final file's, to `video`
/// (a picture-only graph: `compile_part_sound` writes the sound).
pub fn compile_part_picture(
    plan: &RenderPlan,
    profile: Profile,
    encoder: &str,
    video: &Path,
    titles: &[TitleImage],
    looks: &LookFiles,
) -> Result<Vec<OsString>, MediaError> {
    compile_part_picture_painted(
        plan,
        profile,
        encoder,
        video,
        titles,
        looks,
        &PaintedFiles::new(),
    )
}

/// `compile_part_picture` for a plan with painted pictures, read from `painted` (made by
/// `render_parts_painted`).
pub fn compile_part_picture_painted(
    plan: &RenderPlan,
    profile: Profile,
    encoder: &str,
    video: &Path,
    titles: &[TitleImage],
    looks: &LookFiles,
    painted: &PaintedFiles,
) -> Result<Vec<OsString>, MediaError> {
    let fps = plan.fps.ratio();
    let mut args = graph_args(plan, false, profile, titles, looks, painted)?;
    args.extend(["-map", "[vtag]"].iter().map(OsString::from));
    args.extend(video_args(encoder, profile, &fps));
    args.extend(["-an", "-f", "mp4"].iter().map(OsString::from));
    args.push(video.as_os_str().to_os_string());
    Ok(args)
}

/// The sound of one part of a render in parts, master stage included, as stereo f32 PCM in
/// a WAV file. Its own run without video: in one run with the picture, FFmpeg 6.1 ended the
/// sound of a part early after a dissolve (the picture was right).
pub fn compile_part_sound(plan: &RenderPlan, audio: &Path) -> Result<Vec<OsString>, MediaError> {
    let (inputs, graph) = build(
        plan,
        false,
        true,
        true,
        (plan.width, plan.height),
        Pictures {
            titles: &[],
            looks: &LookFiles::new(),
            painted: &PaintedFiles::new(),
        },
    )?;
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .iter()
        .map(OsString::from)
        .collect();
    args.extend(inputs);
    args.push("-filter_complex".into());
    args.push(graph.join(";").into());
    args.extend(
        ["-map", "[aout]", "-c:a", "pcm_f32le", "-ac", "2", "-ar"]
            .iter()
            .map(OsString::from),
    );
    args.push(plan.sample_rate.to_string().into());
    args.extend(["-f", "wav"].iter().map(OsString::from));
    args.push(audio.as_os_str().to_os_string());
    Ok(args)
}

/// Arguments that write the plan's sound mix, before the master stage, as interleaved stereo
/// f32 PCM to stdout. Video is not decoded.
pub fn compile_mix(plan: &RenderPlan) -> Result<Vec<OsString>, MediaError> {
    let (inputs, graph) = build(
        plan,
        false,
        true,
        false,
        (plan.width, plan.height),
        Pictures {
            titles: &[],
            looks: &LookFiles::new(),
            painted: &PaintedFiles::new(),
        },
    )?;
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error"]
        .iter()
        .map(OsString::from)
        .collect();
    args.extend(inputs);
    args.push("-filter_complex".into());
    args.push(graph.join(";").into());
    args.extend(
        [
            "-map",
            "[aout]",
            "-c:a",
            "pcm_f32le",
            "-f",
            "f32le",
            "-ac",
            "2",
            "-ar",
        ]
        .iter()
        .map(OsString::from),
    );
    args.push(plan.sample_rate.to_string().into());
    args.push("pipe:1".into());
    Ok(args)
}

/// Measure the plan's sound mix (before the master stage): decode it to PCM with FFmpeg and
/// analyse it in Rust (sample peak, BS.1770 integrated loudness).
/// Measure the sound mix of consecutive plans (the parts of a timeline, or one plan) as one
/// signal: each part's PCM is streamed into the same analyzer, in order.
pub fn measure_mix(
    backend: &Backend,
    parts: &[RenderPlan],
    cancel: &CancelToken,
) -> Result<AudioAnalysis, MediaError> {
    let Some(first) = parts.first() else {
        return Err(MediaError::Unsupported("nothing to measure".into()));
    };
    let mut an = AudioAnalyzer::new(first.sample_rate, 2, AudioParams::default());
    let mut samples: Vec<f32> = Vec::with_capacity(8192);
    for plan in parts {
        let args = compile_mix(plan)?;
        let fin = process::run_stream(
            &backend.ffmpeg,
            &args,
            Limits {
                timeout: render_timeout(plan, Profile::Preview),
                max_stdout: usize::MAX,
            },
            cancel,
            4096 * 8,
            |_| None,
            &mut |buf| {
                samples.clear();
                samples.extend(
                    buf.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                );
                an.push(&samples);
                true
            },
        )?;
        process::check(&fin, "mix measurement")?;
    }
    Ok(an.finish())
}

/// Join the segment streams `[v{i}][a{i}]` (`[a{i}]` only without video): runs separated by
/// hard cuts are concatenated, runs are joined by `xfade` (picture) and `acrossfade` (sound)
/// over each dissolve. Returns the labels of the joined picture and sound.
fn join_dissolves(
    plan: &RenderPlan,
    graph: &mut Vec<String>,
    video: bool,
    sound: bool,
) -> (String, String) {
    let fps = plan.fps;
    // xfade needs equal time bases; concat outputs microseconds, segments 1/fps.
    let tb = format!("{}/{}", fps.den, fps.num);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, seg) in plan.segments.iter().enumerate() {
        match runs.last_mut() {
            Some(r) if seg.dissolve_in == 0 => r.1 = i + 1,
            _ => runs.push((i, i + 1)),
        }
    }
    let mut acc: Option<(String, String, i64)> = None;
    for (r, &(lo, hi)) in runs.iter().enumerate() {
        let frames: i64 = plan.segments[lo..hi].iter().map(|s| s.frames).sum();
        let (v, a) = if hi - lo == 1 {
            (format!("v{lo}"), format!("a{lo}"))
        } else {
            let ins: String = (lo..hi)
                .map(|i| match (video, sound) {
                    (true, true) => format!("[v{i}][a{i}]"),
                    (true, false) => format!("[v{i}]"),
                    _ => format!("[a{i}]"),
                })
                .collect();
            match (video, sound) {
                (true, true) => {
                    graph.push(format!("{ins}concat=n={}:v=1:a=1[rc{r}][ra{r}]", hi - lo));
                    graph.push(format!("[rc{r}]settb=expr={tb}[rv{r}]"));
                }
                (true, false) => {
                    graph.push(format!("{ins}concat=n={}:v=1:a=0[rc{r}]", hi - lo));
                    graph.push(format!("[rc{r}]settb=expr={tb}[rv{r}]"));
                }
                _ => graph.push(format!("{ins}concat=n={}:v=0:a=1[ra{r}]", hi - lo)),
            }
            (format!("rv{r}"), format!("ra{r}"))
        };
        acc = Some(match acc {
            None => (v, a, frames),
            Some((av, aa, af)) => {
                let seg = &plan.segments[lo];
                let d = seg.dissolve_in;
                if let (true, Some(c)) = (video, seg.transition.dip()) {
                    // Half the overlap each: the end of the outgoing run fades to the colour,
                    // the incoming run (its first half dropped) fades in from it.
                    let (d1, d2) = (d / 2, d - d / 2);
                    graph.push(format!(
                        "[{av}]trim=end_frame={},fade=t=out:start_frame={}:nb_frames={d1}:color={c}[da{r}]",
                        af - d2,
                        af - d
                    ));
                    graph.push(format!(
                        "[{v}]trim=start_frame={d1},setpts=PTS-STARTPTS,fade=t=in:start_frame=0:nb_frames={d2}:color={c}[db{r}]"
                    ));
                    graph.push(format!(
                        "[da{r}][db{r}]concat=n=2:v=1:a=0,settb=expr={tb}[xv{r}]"
                    ));
                } else if video {
                    graph.push(format!(
                        "[{av}][{v}]xfade=transition={}:duration={}:offset={}[xv{r}]",
                        seg.transition.xfade(),
                        fps.frames_to_time(d).decimal_secs(),
                        fps.frames_to_time(af - d).decimal_secs()
                    ));
                }
                if sound {
                    graph.push(format!(
                        "[{aa}][{a}]acrossfade=ns={}:c1=tri:c2=tri[xa{r}]",
                        seg.dissolve_in_samples
                    ));
                }
                (format!("xv{r}"), format!("xa{r}"), af + frames - d)
            }
        });
    }
    match acc {
        Some((v, a, _)) => (v, a),
        None => ("v0".into(), "a0".into()),
    }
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

/// What every render needs from the FFmpeg build; returns the video encoder.
fn preflight(backend: &Backend, plans: &[RenderPlan]) -> Result<String, MediaError> {
    let encoder = backend.caps.video_encoder.clone().ok_or_else(|| {
        MediaError::Unsupported("no usable video encoder in this FFmpeg build".into())
    })?;
    if !backend.caps.missing_filters.is_empty() {
        return Err(MediaError::Unsupported(format!(
            "FFmpeg lacks required filters: {}",
            backend.caps.missing_filters.join(", ")
        )));
    }
    let hdr = plans.iter().any(|plan| {
        plan.segments.iter().any(
            |s| matches!(&s.source, SegmentSource::Media { picture, .. } if picture.hdr.is_some()),
        ) || plan.overlays.iter().any(|o| o.picture.hdr.is_some())
    });
    if hdr && !backend.caps.tonemap {
        return Err(MediaError::Unsupported(
            "HDR sources need FFmpeg's zscale (libzimg) and tonemap filters, which this build lacks".into(),
        ));
    }
    Ok(encoder)
}

/// A line of an FFmpeg concat list.
fn concat_line(file: &Path) -> String {
    format!("file '{}'\n", file.to_string_lossy().replace('\'', "'\\''"))
}

/// Rendered part pictures and sounds kept between renders (previews), keyed by their FFmpeg
/// arguments: the same arguments, the same FFmpeg build and the same input files give the same
/// output, so a part whose plan did not change is joined from the cache instead of rendered.
#[derive(Debug, Clone)]
pub struct PartCache {
    pub dir: PathBuf,
    /// Size above which the least recently used entries are removed.
    pub cap_bytes: u64,
}

impl PartCache {
    pub fn new(dir: PathBuf, cap_bytes: u64) -> PartCache {
        PartCache { dir, cap_bytes }
    }

    /// The key of a run: its arguments with the output path left out, files written for this
    /// render (title images, baked looks, under `temp`) replaced by their content, files in
    /// `named` by the name given (painted pictures, by their own keys), and other input files
    /// identified by size and modification time as well as path.
    pub(crate) fn key(
        &self,
        backend: &Backend,
        args: &[OsString],
        out: &Path,
        temp: &[&Path],
        named: &[(String, String)],
    ) -> String {
        let mut swaps: Vec<(String, String)> = named.to_vec();
        for dir in temp {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for e in entries.flatten() {
                if let Ok(bytes) = std::fs::read(e.path()) {
                    swaps.push((
                        e.path().display().to_string(),
                        format!("#{:016x}", cinecut_model::project::fnv1a64(&bytes)),
                    ));
                }
            }
        }
        let out = out.display().to_string();
        let mut data = format!("cinecut-part-1\n{}\n", backend.caps.version);
        for a in args {
            let mut a = a.to_string_lossy().into_owned();
            if a == out {
                a = "<out>".into();
            }
            for (from, to) in &swaps {
                if a.contains(from.as_str()) {
                    a = a.replace(from.as_str(), to);
                }
            }
            if let Some(path) = a.strip_prefix("file:")
                && let Ok(m) = std::fs::metadata(path)
            {
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                a.push_str(&format!("|{}|{mtime}", m.len()));
            }
            data.push_str(&a);
            data.push('\n');
        }
        let h = |salt: &str| cinecut_model::project::fnv1a64(format!("{salt}{data}").as_bytes());
        format!("{:016x}{:016x}", h(""), h("second half "))
    }

    /// Whether `file` is in the cache; marks it as recently used.
    fn take(&self, file: &Path) -> bool {
        let Ok(f) = std::fs::File::options().append(true).open(file) else {
            return false;
        };
        let _ = f.set_modified(std::time::SystemTime::now());
        true
    }

    /// A temporary name in the cache for a run that will become `file`.
    fn pending(&self, file: &Path) -> PathBuf {
        let _ = std::fs::create_dir_all(&self.dir);
        static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut name = file.as_os_str().to_os_string();
        name.push(format!(".pending-{}-{n}", std::process::id()));
        PathBuf::from(name)
    }

    /// Remove the least recently used entries above the cap, and pending files older than an
    /// hour (left by runs that were killed).
    fn trim(&self) {
        self.trim_keeping(&[]);
    }

    /// `trim`, never removing the files in `keep` (what a render still needs).
    fn trim_keeping(&self, keep: &[PathBuf]) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let now = std::time::SystemTime::now();
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
        for e in entries.flatten() {
            let Ok(m) = e.metadata() else { continue };
            let t = m.modified().unwrap_or(now);
            let path = e.path();
            if path.to_string_lossy().contains(".pending-") {
                if now.duration_since(t).is_ok_and(|d| d.as_secs() > 3600) {
                    let _ = std::fs::remove_file(&path);
                }
                continue;
            }
            files.push((t, m.len(), path));
        }
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        files.sort();
        for (_, len, path) in files {
            if total <= self.cap_bytes {
                break;
            }
            if !keep.contains(&path) && std::fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
    }
}

/// Parts shorter than this may be encoded with less reordering delay than longer ones: x264
/// sets its delay when the frame after its B-frame delay arrives, so a part of up to 2 frames
/// has none. Every part of at least this many frames has the full delay of the encoder's
/// settings, which are the same for all parts of a render.
const SHORT_PART: i64 = 8;

/// The parts (by their lengths in frames) whose decode delays the join reads: none when no
/// part is shorter than `SHORT_PART`, since all then share one delay; else the short ones and
/// the first longer one, which stands for all longer ones.
fn delay_probes(lengths: &[i64]) -> Vec<usize> {
    if lengths.iter().all(|&n| n >= SHORT_PART) {
        return Vec::new();
    }
    let long = lengths.iter().position(|&n| n >= SHORT_PART);
    (0..lengths.len())
        .filter(|&k| lengths[k] < SHORT_PART || Some(k) == long)
        .collect()
}

/// The largest decode delay of the part pictures `files`, in frames (how far a part's first
/// decode time lies before its first display time), when they do not all have the same.
fn uneven_delay(
    backend: &Backend,
    files: &[PathBuf],
    fps: cinecut_model::time::Rate,
    cancel: &CancelToken,
) -> Result<Option<i64>, MediaError> {
    if files.len() < 2 {
        return Ok(None);
    }
    let mut delays = Vec::new();
    for f in files {
        let mut args: Vec<OsString> = [
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-read_intervals",
            "%+#1",
            "-show_entries",
            "packet=pts,dts:stream=time_base",
            "-of",
            "json",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        args.push(Backend::input(f));
        let (out, fin) = process::run(&backend.ffprobe, &args, Limits::secs(30), cancel)?;
        process::check(&fin, "reading the decode times of a part")?;
        let v: serde_json::Value =
            serde_json::from_slice(&out).map_err(|e| MediaError::Parse(e.to_string()))?;
        let tb = v["streams"][0]["time_base"].as_str().unwrap_or("");
        let (tn, td) = tb
            .split_once('/')
            .and_then(|(n, d)| Some((n.parse::<i128>().ok()?, d.parse::<i128>().ok()?)))
            .filter(|&(n, d)| n > 0 && d > 0)
            .ok_or_else(|| MediaError::Parse(format!("time base '{tb}' of a part")))?;
        let packet = &v["packets"][0];
        let (pts, dts) = (packet["pts"].as_i64(), packet["dts"].as_i64());
        let ahead = i128::from(pts.unwrap_or(0) - dts.unwrap_or(0)).max(0);
        // In frames, to the nearest.
        let (num, den) = (ahead * tn * i128::from(fps.num), td * i128::from(fps.den));
        delays.push(((2 * num + den) / (2 * den)) as i64);
    }
    let max = delays.iter().copied().max().unwrap_or(0);
    Ok(delays.iter().any(|&d| d != max).then_some(max))
}

/// Make painted picture `at` (part, job) of `painting` into `file`, or take it from the cache;
/// true when it was written. With a cache it is written under a pending name and renamed when
/// complete; a failed run leaves nothing behind. A picture taken from the cache passes on the
/// frames of a decoder that waits for it (`Painting::pass`).
#[allow(
    clippy::too_many_arguments,
    reason = "a painted picture, where it goes, and who needs it"
)]
fn make_painted(
    backend: &Backend,
    painting: &mut painted::Painting,
    at: (usize, usize),
    file: &Path,
    cache: Option<&PartCache>,
    painters: &dyn Painters,
    cancel: &CancelToken,
    needs: &dyn Fn((usize, usize)) -> bool,
) -> Result<bool, MediaError> {
    let Some(c) = cache else {
        return painting
            .make(at, backend, file, painters, cancel, needs)
            .map(|()| true)
            .inspect_err(|_| {
                let _ = std::fs::remove_file(file);
            });
    };
    if c.take(file) {
        painting.pass(at, cancel, needs)?;
        return Ok(false);
    }
    let tmp = c.pending(file);
    match painting.make(at, backend, &tmp, painters, cancel, needs) {
        Ok(()) => std::fs::rename(&tmp, file).map(|()| true).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            MediaError::Io(e.to_string())
        }),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Render `whole` in `parts` (plans of consecutive ranges that cover it, from
/// `plan::parts`; one part for an ordinary render), join them and verify the result against
/// `whole`, then move it into place. Picture and sound run separately: the picture of each part
/// is encoded with the final settings (joined without re-encoding; every part starts on a key
/// frame), its mix is written as f32 PCM by a graph without video (joined sample-exactly and
/// encoded to AAC once, so no codec priming lands at a join). In one run with the picture,
/// FFmpeg 6.1 lost the end of the sound after a dissolve and padded it with silence; the
/// sound-only graph is also what the loudness measurement runs. On any failure the
/// destination is left untouched.
pub fn render_parts(
    backend: &Backend,
    whole: &RenderPlan,
    parts: &[RenderPlan],
    profile: Profile,
    out: &Path,
    cache: Option<&PartCache>,
    cancel: &CancelToken,
) -> Result<RenderReport, MediaError> {
    render_parts_painted(
        backend,
        whole,
        parts,
        profile,
        out,
        cache,
        &NoPainters,
        cancel,
    )
}

/// `render_parts` for plans with painted pictures (drawn sources, effects), which `painters`
/// draw. Before a part's picture run, each painted picture it reads is made (`painted`) into
/// a lossless intermediate file, which the part deletes when it is done; with a cache they are
/// kept there under keys of what decides their pixels, and a part taken from the cache needs
/// none of them. Plans without paints render as with `render_parts`.
#[allow(clippy::too_many_arguments, reason = "render_parts plus the painters")]
pub fn render_parts_painted(
    backend: &Backend,
    whole: &RenderPlan,
    parts: &[RenderPlan],
    profile: Profile,
    out: &Path,
    cache: Option<&PartCache>,
    painters: &dyn Painters,
    cancel: &CancelToken,
) -> Result<RenderReport, MediaError> {
    let encoder = preflight(backend, parts)?;
    let dir = crate::tmp::TempDir::beside(out, "parts")?;
    // Baked looks live in the system's temporary directory: their paths go into the filter
    // graph, so they must not depend on where the output goes.
    let look_dir = crate::tmp::TempDir::new("looks")?;
    let looks = bake_looks(parts, look_dir.path())?;
    let size = output_size(whole, profile);
    let t0 = Instant::now();
    let (mut pictures, mut sounds) = (String::new(), String::new());
    let mut reused = (0, 0);
    // With a cache: this render's finished part files, which the join still needs. The cache
    // is trimmed after every part and painted picture that wrote into it (a hit adds nothing),
    // so that a long preview holds at most its cap, these files and the painted pictures of
    // one part.
    let mut finished: Vec<PathBuf> = Vec::new();
    // Each part's picture and its length in frames, for the join.
    let mut picture_files: Vec<(PathBuf, i64)> = Vec::new();
    let mut painting = painted::Painting::new(parts, size, &looks)?;
    // A part's runs, picture then sound: their arguments, the files they write and, with a cache,
    // where the same run left its result; and where each of its painted pictures goes.
    type Runs = Vec<(Vec<OsString>, PathBuf, Option<PathBuf>)>;
    let prepare = |i: usize, jobs: &[painted::Job]| -> Result<(Vec<PathBuf>, Runs), MediaError> {
        let part = &parts[i];
        let titles_dir = dir.path().join(format!("titles{i}"));
        std::fs::create_dir_all(&titles_dir).map_err(|e| MediaError::Io(e.to_string()))?;
        let titles = title_images(part, size, &titles_dir)?;
        let video = dir.path().join(format!("part{i}.mp4"));
        let audio = dir.path().join(format!("part{i}.wav"));
        // Painted pictures: where each is (or will be), and the names the part's key uses for
        // them instead of their files.
        let mut files = PaintedFiles::new();
        let mut named = Vec::new();
        let mut made = Vec::new();
        for (n, job) in jobs.iter().enumerate() {
            let (file, key) = match cache {
                Some(c) => {
                    let key = painted::key(c, backend, job, painters, &[look_dir.path()]);
                    (c.dir.join(format!("{key}.mkv")), Some(key))
                }
                None => (dir.path().join(format!("paint{i}-{n}.mkv")), None),
            };
            if let Some(k) = &key {
                named.push((file.display().to_string(), format!("#paint-{k}")));
            }
            files.insert(job.at, file.clone());
            made.push(file);
        }
        let runs = [
            (
                compile_part_picture_painted(
                    part, profile, &encoder, &video, &titles, &looks, &files,
                )?,
                video,
            ),
            (compile_part_sound(part, &audio)?, audio),
        ];
        // With a cache, a run writes into it under a key of its arguments, unless an identical
        // run already did.
        let runs = (runs.into_iter().enumerate())
            .map(|(n, (args, file))| {
                let hit = cache.map(|c| {
                    let ext = if n == 0 { "mp4" } else { "wav" };
                    let temp = [titles_dir.as_path(), look_dir.path()];
                    let key = c.key(backend, &args, &file, &temp, &named);
                    c.dir.join(format!("{key}.{ext}"))
                });
                (args, file, hit)
            })
            .collect();
        Ok((made, runs))
    };
    // A decoder that goes on from part to part asks whether later parts read its frames, so with
    // a cache such a render prepares every part first; otherwise each part when it runs.
    let ahead = cache.is_some() && painting.goes_on();
    let mut prepared = Vec::new();
    if ahead {
        for i in 0..parts.len() {
            prepared.push(Some(prepare(i, &painting.jobs[i])?));
        }
    }
    // A job needs frames unless its part's picture or its own painted picture is cached.
    let hits: Vec<Option<PathBuf>> = (prepared.iter().flatten())
        .map(|(_, runs)| runs[0].2.clone())
        .collect();
    let painted_files: Vec<Vec<PathBuf>> = (prepared.iter().flatten())
        .map(|(made, _)| made.clone())
        .collect();
    let needs = |(p, j): (usize, usize)| {
        !ahead || !(painted_files[p][j].exists() || hits[p].as_ref().is_some_and(|h| h.exists()))
    };
    for (i, part) in parts.iter().enumerate() {
        let (made, runs) = match prepared.get_mut(i).and_then(Option::take) {
            Some(p) => p,
            None => prepare(i, &painting.jobs[i])?,
        };
        let mut wrote = false;
        for (n, (mut args, file, hit)) in runs.into_iter().enumerate() {
            let target = match (cache, hit) {
                (Some(c), Some(hit)) => {
                    if c.take(&hit) {
                        if n == 0 {
                            reused.0 += 1;
                            for j in 0..made.len() {
                                painting.pass((i, j), cancel, &needs)?;
                            }
                        } else {
                            reused.1 += 1;
                        }
                        finished.push(hit.clone());
                        let line = concat_line(&hit);
                        if n == 0 {
                            pictures.push_str(&line);
                            picture_files.push((hit.clone(), part.total_frames));
                        } else {
                            sounds.push_str(&line);
                        }
                        continue;
                    }
                    Some((c.pending(&hit), hit))
                }
                _ => None,
            };
            if n == 0 {
                for (j, file) in made.iter().enumerate() {
                    let new = make_painted(
                        backend,
                        &mut painting,
                        (i, j),
                        file,
                        cache,
                        painters,
                        cancel,
                        &needs,
                    )?;
                    if let (true, Some(c)) = (new, cache) {
                        wrote = true;
                        let mut keep = finished.clone();
                        keep.extend(made.iter().cloned());
                        c.trim_keeping(&keep);
                    }
                }
            }
            if let (Some((tmp, _)), Some(last)) = (&target, args.last_mut()) {
                *last = tmp.as_os_str().to_os_string();
            }
            let into = target.as_ref().map_or(&file, |(tmp, _)| tmp);
            let ran = process::run(
                &backend.ffmpeg,
                &args,
                Limits {
                    timeout: render_timeout(part, profile),
                    max_stdout: 1 << 20,
                },
                cancel,
            )
            .and_then(|(_, fin)| {
                let what = format!("render of part {} of {}", i + 1, parts.len());
                process::writing(process::check(&fin, &what), into)
            });
            // Without a cache a part's painted pictures go as soon as it is done.
            if n == 0 && cache.is_none() {
                for file in &made {
                    let _ = std::fs::remove_file(file);
                }
            }
            let written = match (ran, target) {
                (Ok(()), Some((tmp, hit))) => {
                    std::fs::rename(&tmp, &hit).map_err(|e| MediaError::Io(e.to_string()))?;
                    wrote = true;
                    hit
                }
                (Ok(()), None) => file,
                (Err(e), target) => {
                    if let Some((tmp, _)) = target {
                        let _ = std::fs::remove_file(tmp);
                    }
                    return Err(e);
                }
            };
            let line = concat_line(&written);
            if n == 0 {
                pictures.push_str(&line);
                picture_files.push((written.clone(), part.total_frames));
            } else {
                sounds.push_str(&line);
            }
            finished.push(written);
        }
        painting.done_with(i);
        // The painted pictures of a finished part may go now, when the cap asks for it.
        if let (true, Some(c)) = (wrote, cache) {
            c.trim_keeping(&finished);
        }
    }
    drop(painting);
    let (vlist, alist) = (
        dir.path().join("pictures.txt"),
        dir.path().join("sounds.txt"),
    );
    std::fs::write(&vlist, pictures).map_err(|e| MediaError::Io(e.to_string()))?;
    std::fs::write(&alist, sounds).map_err(|e| MediaError::Io(e.to_string()))?;
    let tmp = temp_sibling(out);
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .iter()
        .map(OsString::from)
        .collect();
    for list in [&vlist, &alist] {
        args.extend(
            ["-f", "concat", "-safe", "0", "-i"]
                .iter()
                .map(OsString::from),
        );
        args.push(Backend::input(list));
    }
    args.extend(
        ["-map", "0:v:0", "-map", "1:a:0", "-c:v", "copy"]
            .iter()
            .map(OsString::from),
    );
    // Parts encoded with different decode delays (B-frames in a long part, none in a part of a
    // frame or two) leave a jump in the decode times where they meet, which the file counts as
    // a longer frame. Then the joined picture gets decode times one frame apart, as early as
    // the largest delay asks (never after a frame is shown); otherwise they stay as they are.
    let lengths: Vec<i64> = picture_files.iter().map(|(_, n)| *n).collect();
    let probed: Vec<PathBuf> = delay_probes(&lengths)
        .into_iter()
        .map(|k| picture_files[k].0.clone())
        .collect();
    if let Some(d) = uneven_delay(backend, &probed, whole.fps, cancel)? {
        args.push("-bsf:v".into());
        args.push(
            format!(
                "setts=pts=PTS:dts=(N-{d})*{}/({}*TB)",
                whole.fps.den, whole.fps.num
            )
            .into(),
        );
    }
    args.extend(aac_args(profile, whole.sample_rate));
    args.extend(
        ["-movflags", "+faststart", "-f", "mp4"]
            .iter()
            .map(OsString::from),
    );
    args.push(tmp.as_os_str().to_os_string());
    let joined = process::run(
        &backend.ffmpeg,
        &args,
        Limits {
            timeout: render_timeout(whole, Profile::Preview),
            max_stdout: 1 << 20,
        },
        cancel,
    )
    .and_then(|(_, fin)| process::writing(process::check(&fin, "joining the parts"), &tmp));
    // Only now: the join reads this render's parts (and painted pictures) from the cache.
    if let Some(c) = cache {
        c.trim();
    }
    if let Err(e) = joined {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    match verify(backend, whole, profile, &tmp, &encoder, elapsed_ms, cancel) {
        Ok(mut r) => {
            if let Err(e) = std::fs::rename(&tmp, out) {
                let _ = std::fs::remove_file(&tmp);
                return Err(MediaError::Io(format!(
                    "cannot move render into place: {e}"
                )));
            }
            r.path = out.display().to_string();
            r.parts = parts.len();
            r.reused = reused;
            Ok(r)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Render `plan` to `out` (MP4), verify it, and move it into place (`render_parts` with one
/// part). On any failure the destination is left untouched.
pub fn render(
    backend: &Backend,
    plan: &RenderPlan,
    profile: Profile,
    out: &Path,
    cancel: &CancelToken,
) -> Result<RenderReport, MediaError> {
    render_parts(
        backend,
        plan,
        std::slice::from_ref(plan),
        profile,
        out,
        None,
        cancel,
    )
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
    if let Some(d) = vdur
        && d.saturating_sub(expected_duration).0.abs() > tol.0
    {
        problems.push(format!(
            "video duration {} != expected {}",
            d, expected_duration
        ));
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
        loudness: None,
        peak_db: None,
        gain_db: None,
        parts: 1,
        reused: (0, 0),
        proxies: 0,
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

    /// The graph without the final BT.709 tagging stage every render ends with.
    fn untag(g: &str) -> String {
        let tag = ";[vout]setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv[vtag]";
        assert!(g.ends_with(tag) || !g.contains("[vout]"), "{g}");
        g.trim_end_matches(tag).to_string()
    }
    use cinecut_model::plan::Segment;
    use cinecut_model::time::Rate;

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
            pre_roll: 0,
            post_roll: 0,
            pre_roll_samples: 0,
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
                        picture: Default::default(),
                    },
                    clip: Some("c".into()),
                    fade_in_frames: 15,
                    fade_out_frames: 0,
                    gain_db: -6.0,
                    mute: false,
                    dissolve_in: 0,
                    dissolve_in_samples: 0,
                    transition: cinecut_model::project::TransitionKind::Dissolve,
                    speed: Speed::ONE,
                    skip: 0,
                    skip_samples: 0,
                    volume_keys: Vec::new(),
                    key_offset: Time::ZERO,
                    look: None,
                    clip_frame: 0,
                    paint: None,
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
                    dissolve_in: 0,
                    dissolve_in_samples: 0,
                    transition: cinecut_model::project::TransitionKind::Dissolve,
                    speed: Speed::ONE,
                    skip: 0,
                    skip_samples: 0,
                    volume_keys: Vec::new(),
                    key_offset: Time::ZERO,
                    look: None,
                    clip_frame: 0,
                    paint: None,
                },
            ],
            audio_layers: Vec::new(),
            overlays: Vec::new(),
            titles: Vec::new(),
            master: None,
            look: None,
            content_id: "x".into(),
        }
    }

    #[test]
    fn compiles_exact_counts_and_safe_inputs() {
        let args = compile(
            &plan(),
            Profile::Final,
            "libx264",
            Path::new("/out/x.mp4"),
            &[],
        )
        .unwrap();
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
        assert_eq!(
            joined[i - 3],
            "1.000000000",
            "seeked 0.5 s before the in point"
        );
        let g = &untag(&joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1]);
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
        use cinecut_model::plan::AudioLayer;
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
                speed: Speed::ONE,
                volume_keys: Vec::new(),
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
                speed: Speed::ONE,
                volume_keys: Vec::new(),
            },
        ];
        let args = compile(&p, Profile::Final, "libx264", Path::new("/out/x.mp4"), &[]).unwrap();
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
        let g = &untag(&joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1]);
        assert!(g.contains("concat=n=2:v=1:a=1[vout][abed]"), "{g}");
        // bed: fade-out lies beyond the rendered part, so only the fade-in is applied.
        assert!(
            g.contains("[1:a:0]asetpts=PTS-STARTPTS,aresample=48000"),
            "{g}"
        );
        assert!(g.contains("apad=whole_len=72000,atrim=end_sample=72000,afade=t=in:start_sample=0:nb_samples=48000,volume=-18.000dB,adelay=delays=72000S:all=1,apad=whole_len=144000[m0]"), "{g}");
        // sting: decoded from the item start, faded on the full item, head cut afterwards.
        assert!(g.contains("atrim=end_sample=72000,afade=t=out:start_sample=48000:nb_samples=48000,atrim=start_sample=24000,asetpts=PTS-STARTPTS,apad=whole_len=144000[m1]"), "{g}");
        assert!(
            g.ends_with(
                "[abed][m0][m1]amix=inputs=3:normalize=0:duration=longest,atrim=end_sample=144000[aout]"
            ),
            "{g}"
        );
    }

    #[test]
    fn dissolves_join_runs_with_xfade_and_trim_rolls() {
        let mut p = plan();
        // seg0 (60f) dissolves into seg1 (30f, a gap here for brevity), then a hard cut to a
        // copy of seg0: runs [0] and [1, 2].
        let mut third = p.segments[0].clone();
        third.timeline_start = 75;
        p.segments.push(third);
        p.segments[1].dissolve_in = 15;
        p.segments[1].dissolve_in_samples = 24_000;
        p.total_frames = 135;
        p.total_samples = 216_000;
        let g = |p: &RenderPlan| {
            let args = compile(p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap();
            let joined: Vec<String> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            untag(&joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1])
        };
        let graph = g(&p);
        assert!(
            graph.contains("[v1][a1][v2][a2]concat=n=2:v=1:a=1[rc1][ra1]"),
            "{graph}"
        );
        assert!(graph.contains("[rc1]settb=expr=1/30[rv1]"), "{graph}");
        assert!(
            graph.contains(
                "[v0][rv1]xfade=transition=fade:duration=0.500000000:offset=1.500000000[xv1]"
            ),
            "{graph}"
        );
        assert!(
            graph.contains("[a0][ra1]acrossfade=ns=24000:c1=tri:c2=tri[xa1]"),
            "{graph}"
        );
        assert!(
            graph.ends_with("[xv1]null[vout];[xa1]anull[aout]"),
            "{graph}"
        );

        // Pre/post-roll (a range boundary inside a dissolve) is trimmed after joining.
        p.pre_roll = 5;
        p.post_roll = 3;
        p.pre_roll_samples = 8_000;
        p.total_frames = 127;
        p.total_samples = 203_200;
        let graph = g(&p);
        assert!(
            graph.ends_with("[xv1]trim=start_frame=5:end_frame=132,setpts=PTS-STARTPTS[vout];[xa1]apad=whole_len=211200,atrim=start_sample=8000:end_sample=211200,asetpts=PTS-STARTPTS[aout]"),
            "{graph}"
        );
    }

    fn graph_of(args: &[OsString]) -> String {
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        untag(&joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1])
    }

    #[test]
    fn master_gain_and_limiter_end_the_mix() {
        let mut p = plan();
        p.master = Some(cinecut_model::plan::Master {
            gain_db: 7.5,
            limit_db: -1.0,
        });
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap());
        assert!(g.contains("concat=n=2:v=1:a=1[vout][apre]"), "{g}");
        assert!(
            g.ends_with("[apre]volume=7.500dB,alimiter=limit=0.891251:level=0:latency=1,apad=whole_len=144000,atrim=end_sample=144000[aout]"),
            "{g}"
        );
    }

    #[test]
    fn mix_measurement_builds_sound_only() {
        let mut p = plan();
        p.master = Some(cinecut_model::plan::Master {
            gain_db: 7.5,
            limit_db: -1.0,
        });
        let args = compile_mix(&p).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let g = graph_of(&args);
        assert!(!g.contains(":v:0") && !g.contains("color="), "{g}");
        assert!(
            g.ends_with("[a0][a1]concat=n=2:v=0:a=1[aout]"),
            "measured before the master: {g}"
        );
        assert!(joined.ends_with(&["-ar".into(), "48000".into(), "pipe:1".into()]));
        assert!(joined.contains(&"pcm_f32le".to_string()));
        // A segment without audio needs no input when only the sound is built.
        if let SegmentSource::Media { has_audio, .. } = &mut p.segments[0].source {
            *has_audio = false;
        }
        let args = compile_mix(&p).unwrap();
        assert!(!args.iter().any(|a| a == "-i"));
        assert!(graph_of(&args).starts_with("anullsrc=r=48000"));
    }

    #[test]
    fn titles_overlay_the_joined_picture() {
        use cinecut_model::plan::PlannedTitle;
        use cinecut_model::project::TitlePos;
        use cinecut_model::text::TextStyle;
        let mut p = plan();
        let t = |offset, head, frames| PlannedTitle {
            id: "t".into(),
            text: "Hi".into(),
            pos: TitlePos::Bottom,
            style: TextStyle::new(0.07, [255; 4], None),
            total_frames: 30,
            head,
            frames,
            offset,
            fade_in_frames: 6,
            fade_out_frames: 0,
        };
        p.titles = vec![t(15, 0, 30), t(0, 5, 25)];
        let imgs = vec![
            TitleImage {
                path: PathBuf::from("/tmp/a.png"),
                x: 10,
                y: 20,
            },
            TitleImage {
                path: PathBuf::from("/tmp/b.png"),
                x: 30,
                y: 40,
            },
        ];
        let args = compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &imgs).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            joined
                .windows(2)
                .any(|w| w[0] == "-i" && w[1] == "file:/tmp/b.png")
        );
        let g = graph_of(&args);
        assert!(g.contains("concat=n=2:v=1:a=1[vbase][aout]"), "{g}");
        assert!(g.contains(&format!("[1:v:0]trim=end_frame=30,format=rgba,fade=t=in:s=0:n=6:alpha=1,scale=out_color_matrix=bt709:out_range=tv,format=yuva420p,{SDR709},settb=expr=1/30,setpts=N+15[t0]")), "{g}");
        assert!(
            g.contains(&format!("trim=start_frame=5,scale=out_color_matrix=bt709:out_range=tv,format=yuva420p,{SDR709},settb=expr=1/30,setpts=N+0[t1]")),
            "head cut: {g}"
        );
        assert!(
            g.contains("[vclock][t0]overlay=x=10:y=20:eof_action=pass:format=auto[vt0];"),
            "{g}"
        );
        assert!(
            g.contains("[vt0][t1]overlay=x=30:y=40:eof_action=pass:format=auto[vout]"),
            "{g}"
        );
        assert!(
            compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).is_err(),
            "one image per title"
        );
    }

    #[test]
    fn overlays_are_cropped_scaled_faded_and_drawn_before_titles() {
        use cinecut_model::plan::{PlannedOverlay, PlannedTitle};
        use cinecut_model::project::{TitlePos, Transform};
        use cinecut_model::text::TextStyle;
        let mut p = plan();
        let o = |head, frames, offset, fade_in, fade_out| PlannedOverlay {
            track: "V2".into(),
            clip: "pip".into(),
            path: "/m/b.mp4".into(),
            src_in: Time::from_secs(2),
            src_size: (1920, 1080),
            transform: Transform {
                scale: 0.5,
                x: 0.75,
                y: 0.25,
                opacity: 0.5,
                crop: [0.0, 0.0, 0.0, 0.5],
            },
            total_frames: 30,
            head,
            frames,
            offset,
            fade_in_frames: fade_in,
            fade_out_frames: fade_out,
            speed: Speed::ONE,
            seekable: true,
            picture: Default::default(),
            keys: Default::default(),
            look: None,
            paint: None,
        };
        // Shown from its start, with a fade-in; and from frame 20 of 30 (fade-out at 24).
        p.overlays = vec![o(0, 30, 15, 6, 0), o(20, 10, 0, 6, 6)];
        let args = compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let inputs: Vec<(&str, &str)> = joined
            .windows(4)
            .filter(|w| w[0] == "-ss" && w[2] == "-t")
            .map(|w| (w[1].as_str(), w[3].as_str()))
            .collect();
        assert_eq!(
            &inputs[1..],
            &[
                ("1.500000000", "2.000000000"),
                ("2.166666667", "1.333333333")
            ],
            "first from its start; second from frame 20 (no fade reaches the shown part)"
        );
        let g = graph_of(&args);
        assert!(g.contains("concat=n=2:v=1:a=1[vbase][aout]"), "{g}");
        // 1920x540 after the crop, fitted into 1280x720 (1280x360) and halved: 640x180.
        assert!(g.contains(&format!("[1:v:0]setpts=PTS-0.500000000/TB,fps=30/1:start_time=0,crop=1920:540:0:0,scale=640:180:flags=bicubic,setsar=1,format=yuva420p,{SDR709},tpad=stop_mode=clone:stop=-1,trim=end_frame=30,fade=t=in:s=0:n=6:alpha=1,lut=a=val*0.5000,settb=expr=1/30,setpts=N+15[o0]")), "{g}");
        // Seeked to frame 20: the fade-out (frames 24..30) starts at decoded frame 4.
        assert!(g.contains("trim=end_frame=10,fade=t=out:s=4:n=6:alpha=1,lut=a=val*0.5000,settb=expr=1/30,setpts=N+0[o1]"), "{g}");
        assert!(
            g.contains("[vclock][o0]overlay=x=640:y=90:eof_action=pass:format=auto[vo0]"),
            "{g}"
        );
        assert!(
            g.ends_with("[vo0][o1]overlay=x=640:y=90:eof_action=pass:format=auto[vout]"),
            "{g}"
        );

        // A range inside the fade-in decodes from the item start and cuts the head after it.
        p.overlays = vec![o(3, 27, 0, 6, 0)];
        p.titles = vec![PlannedTitle {
            id: "t".into(),
            text: "Hi".into(),
            pos: TitlePos::Bottom,
            style: TextStyle::new(0.07, [255; 4], None),
            total_frames: 30,
            head: 0,
            frames: 30,
            offset: 0,
            fade_in_frames: 0,
            fade_out_frames: 0,
        }];
        let img = TitleImage {
            path: PathBuf::from("/tmp/t.png"),
            x: 1,
            y: 2,
        };
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[img]).unwrap());
        assert!(g.contains("trim=end_frame=30,fade=t=in:s=0:n=6:alpha=1,lut=a=val*0.5000,trim=start_frame=3,settb"), "{g}");
        assert!(
            g.contains("[vclock][o0]overlay=x=640:y=90:eof_action=pass:format=auto[vo0]"),
            "{g}"
        );
        assert!(
            g.contains("[vo0][t0]overlay=x=1:y=2"),
            "titles draw over overlays: {g}"
        );
        // The sound-only graph has no overlay inputs.
        assert!(!graph_of(&compile_mix(&p).unwrap()).contains("[o0]"));
    }

    #[test]
    fn speed_scales_timestamps_and_stretches_sound() {
        assert_eq!(atempo(Speed::ONE), "");
        assert_eq!(atempo(Speed::new(3, 2).unwrap()), ",atempo=1.500000");
        assert_eq!(
            atempo(Speed::new(5, 1).unwrap()),
            ",atempo=2,atempo=2,atempo=1.250000"
        );
        assert_eq!(
            atempo(Speed::new(1, 5).unwrap()),
            ",atempo=0.5,atempo=0.5,atempo=0.800000"
        );
        assert_eq!(
            setpts(Speed::new(2, 1).unwrap(), Time::from_millis(500)),
            "setpts=(PTS-0.500000000/TB)*1/2"
        );
        let mut p = plan();
        p.segments[0].speed = Speed::new(2, 1).unwrap();
        // A range inside a sped clip: decoded from the clip start, 10 frames dropped.
        p.segments[0].skip = 10;
        p.segments[0].skip_samples = 16_000;
        let args = compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let t = joined.iter().position(|a| a == "-t").unwrap();
        assert_eq!(
            joined[t + 1],
            "5.666666667",
            "(10 + 60) frames at 2x + 0.5 s lead + 0.5 s"
        );
        let g = graph_of(&args);
        assert!(
            g.contains("[0:v:0]setpts=(PTS-0.500000000/TB)*1/2,fps=30/1:start_time=0"),
            "{g}"
        );
        assert!(
            g.contains(
                "tpad=stop_mode=clone:stop=-1,trim=start_frame=10:end_frame=70,setpts=PTS-STARTPTS"
            ),
            "{g}"
        );
        assert!(g.contains("channel_layouts=stereo,atrim=start_sample=24000,asetpts=PTS-STARTPTS,atempo=2.000000,apad=whole_len=112000,atrim=start_sample=16000:end_sample=112000,asetpts"), "{g}");
        // Without a skip the graph is the plain one.
        p.segments[0].speed = Speed::ONE;
        p.segments[0].skip = 0;
        p.segments[0].skip_samples = 0;
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap());
        assert!(
            g.contains("trim=end_frame=60,setpts") && !g.contains("atempo"),
            "{g}"
        );
    }

    #[test]
    fn keyframes_become_piecewise_linear_expressions() {
        use cinecut_model::project::{Key, Keys, PosKey};
        let k = |at: i64, v: f64| Key::new(Time::from_millis(at), v);
        assert_eq!(piecewise(&key_points(&[k(500, 0.4)]), "t"), "0.400000");
        assert_eq!(
            piecewise(&key_points(&[k(0, -20.0), k(2000, 0.0)]), "t"),
            "if(lt(t,0.000000),-20.000000,if(lt(t,2.000000),-20.000000+(20.000000)*(t-0.000000)/2.000000,0.000000))"
        );
        // Volume keys replace the gain on a segment, in clip-local time.
        let mut p = plan();
        p.segments[0].volume_keys = vec![k(0, -20.0), k(2000, 0.0)];
        p.segments[0].key_offset = Time::from_millis(500);
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap());
        assert!(g.contains(",asetnsamples=n=256:p=0,volume=volume='pow(10,(if(lt((t+0.500000),0.000000),-20.000000,"), "{g}");
        assert!(!g.contains("volume=-6.000dB"), "keys replace the gain: {g}");
        // Animated scale, position and opacity on an overlay shown from item frame 10.
        use cinecut_model::plan::PlannedOverlay;
        use cinecut_model::project::Transform;
        p.overlays = vec![PlannedOverlay {
            track: "V2".into(),
            clip: "pip".into(),
            path: "/m/b.mp4".into(),
            src_in: Time::ZERO,
            src_size: (1280, 720),
            transform: Transform::default(),
            total_frames: 60,
            head: 10,
            frames: 20,
            offset: 5,
            fade_in_frames: 0,
            fade_out_frames: 0,
            speed: Speed::ONE,
            seekable: true,
            picture: Default::default(),
            look: None,
            paint: None,
            keys: Keys {
                volume: Vec::new(),
                scale: vec![k(0, 0.2), k(1000, 0.6)],
                pos: vec![
                    PosKey {
                        at: Time::ZERO,
                        x: 0.25,
                        y: 0.5,
                        curve: Default::default(),
                    },
                    PosKey {
                        at: Time::from_secs(1),
                        x: 0.75,
                        y: 0.5,
                        curve: Default::default(),
                    },
                ],
                opacity: vec![k(0, 0.2), k(1000, 1.0)],
            },
        }];
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap());
        // Seeked to frame 10 (no fades): decoded-local t + 1/3 s is item time.
        assert!(g.contains("crop=1280:720:0:0,format=yuva420p,geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='alpha(X,Y)*(if(lt((T+0.333333),0.000000),0.200000,"), "geq before the animated scale: {g}");
        assert!(
            g.contains(
                "scale=w='max(2,2*round(1280*1.000000*(if(lt((t+0.333333),0.000000),0.200000,"
            ),
            "{g}"
        );
        assert!(g.contains(":eval=frame:flags=bicubic,setsar=1"), "{g}");
        // In overlay, t is output time: item time = t + (10 - 5) frames.
        assert!(
            g.contains("overlay=x='2*round(((if(lt((t+0.166667),0.000000),0.250000,"),
            "{g}"
        );
        assert!(
            g.contains("*W-w/2)/2)':y='2*round(((if(lt((t+0.166667),0.000000),0.500000,"),
            "{g}"
        );
        assert!(g.contains(":eval=frame:eof_action=pass"), "{g}");
    }

    #[test]
    fn preview_is_small() {
        let p = plan();
        assert_eq!(output_size(&p, Profile::Preview), (640, 360));
        let args = compile(&p, Profile::Preview, "libx264", Path::new("p.mp4"), &[]).unwrap();
        assert!(args.iter().any(|a| a == "ultrafast"));
    }

    #[test]
    fn the_join_reads_decode_delays_only_beside_short_parts() {
        // No short part: no probe at all, however many parts.
        assert!(delay_probes(&[]).is_empty());
        assert!(delay_probes(&[30]).is_empty());
        assert!(delay_probes(&[SHORT_PART; 60]).is_empty());
        // The short ones and the first longer one.
        assert_eq!(delay_probes(&[58, 2]), [0, 1]);
        assert_eq!(delay_probes(&[1, 59]), [0, 1]);
        assert_eq!(delay_probes(&[30, 30, 2, 30, 1]), [0, 2, 4]);
        assert_eq!(delay_probes(&[SHORT_PART - 1, SHORT_PART]), [0, 1]);
        // Only short parts: all of them.
        assert_eq!(delay_probes(&[1, 1, 1]), [0, 1, 2]);
    }
}
