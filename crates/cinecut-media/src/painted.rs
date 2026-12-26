//! Painted pictures: what a render computes before its picture run when the plan has a `Paint`
//! (a drawn source, effects on a clip, or both).
//!
//! Media moves frames; it does not know what an effect is. For each painted segment or overlay
//! of a part it decodes the clip's own picture (footage) with the filters the render uses for
//! that clip without effects, hands the frames to a [`Painter`] on several threads, and encodes
//! the result losslessly to an intermediate file (FFV1 level 3, every frame a key frame, in
//! Matroska), which the render's graph reads instead of the source (`render::build`). Pixels
//! cross the border as planar 8-bit Y'CbCr 4:2:0, BT.709 limited range, chroma sited left, as
//! FFmpeg writes and reads them: yuv420p on V1 (opaque), yuva420p with straight alpha on
//! overlays. Media never converts colours and never sees RGB (D46).
//!
//! An intermediate holds exactly the frames the graph reads, at the render's frame size, at the
//! timeline rate: on V1 the segment's frames, on an overlay its frames from the first one its
//! fades need (`render::graph_skip`), so fades and keys work on them as on a source. Footage that
//! cannot be seeked to a frame is decoded from the item's start, but only those frames are kept.
//!
//! Effects are computed on a picture of the project's frame, whatever an overlay's scale: its
//! source is cropped, fitted to the frame and padded with transparency, and the graph then
//! scales the painted frame to the overlay's size and places it. Under an effect that changes
//! nothing, an overlay of the frame's size is therefore bit-exact, and a smaller one whose source
//! has the frame's size and BT.709 colours is scaled once, as without effects (within 2 in luma
//! and 8 in chroma). Any other source is resampled twice, once to the frame and once to the
//! overlay: the same place, different rounding. An overlay with effects and a scale above 1
//! enlarges the frame-sized picture, not the source.

use crate::backend::Backend;
use crate::error::MediaError;
use crate::process::{self, CancelToken, Frames, Limits};
use crate::render::{self, LookFiles, PartCache, Profile, SDR709};
use cinecut_model::plan::{Paint, PlannedOverlay, RenderPlan, Segment, SegmentSource};
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// A rectangle of pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// The clip's own picture for one frame, as the render's graph has it before its effects.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    /// The render's frame size.
    pub w: u32,
    pub h: u32,
    /// yuv420p, or yuva420p (straight alpha) when `alpha`.
    pub yuv: &'a [u8],
    pub alpha: bool,
    /// Where the source's picture lies; outside it are bars (black on V1, transparent on
    /// overlays).
    pub inside: Rect,
}

/// Draws the frames of one `Paint` at one size. Called from several threads at once, in any
/// order.
pub trait Painter: Send + Sync {
    /// Clip frame `n` into `out`: yuv420p on V1, yuva420p with straight alpha on overlays. The
    /// old content of `out` is undefined.
    fn paint(&self, n: i64, picture: Option<Picture>, out: &mut [u8]) -> Result<(), String>;
}

/// Makes painters; the engine implements it over cinecut-effects.
pub trait Painters: Sync {
    /// A painter of `paint` at `size` (the render's frame size), with alpha on overlays.
    fn painter(
        &self,
        paint: &Paint,
        size: (u32, u32),
        alpha: bool,
    ) -> Result<Box<dyn Painter + '_>, String>;
    /// Everything that decides the painted pixels of `paint` besides size and frames:
    /// `Paint::key`, the painters' version and the files as they are on disk now. Media builds
    /// its cache keys from it.
    fn key(&self, paint: &Paint) -> String;
}

/// For callers that render plans without paints: refuses to paint.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPainters;

impl Painters for NoPainters {
    fn painter(&self, _: &Paint, _: (u32, u32), _: bool) -> Result<Box<dyn Painter + '_>, String> {
        Err("this render cannot paint drawings or effects".into())
    }

    fn key(&self, paint: &Paint) -> String {
        format!("none-{}", paint.key())
    }
}

/// Bytes of one frame of planes: yuv420p, or yuva420p with `alpha`.
pub fn frame_len((w, h): (u32, u32), alpha: bool) -> usize {
    let (w, h) = (w as usize, h as usize);
    w * h * (1 + usize::from(alpha)) + 2 * w.div_ceil(2) * h.div_ceil(2)
}

/// Above this, the painted pictures of one part need too much room at once: the part is to be
/// split (`plan::parts` cuts at any frame). See [`painted_bytes`].
pub const MAX_PAINTED_BYTES: u64 = 2 << 30;

/// About how many bytes the painted pictures of `plan` take on disk at once: half their raw
/// size (FFV1 keeps camera footage at about a quarter of it and drawings at far less).
pub fn painted_bytes(plan: &RenderPlan, profile: Profile) -> u64 {
    let size = render::output_size(plan, profile);
    let segs = plan
        .segments
        .iter()
        .filter(|s| s.paint.is_some())
        .map(|s| s.frames as u64 * frame_len(size, false) as u64);
    let overlays =
        plan.overlays.iter().filter(|o| o.paint.is_some()).map(|o| {
            (o.head - render::graph_skip(o) + o.frames) as u64 * frame_len(size, true) as u64
        });
    segs.chain(overlays).sum::<u64>() / 2
}

/// Which picture of a plan a painted file stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum At {
    Segment(usize),
    Overlay(usize),
}

/// The intermediate files of a part's painted pictures.
pub type PaintedFiles = std::collections::BTreeMap<At, std::path::PathBuf>;

/// One painted picture to make.
pub(crate) struct Job<'a> {
    pub at: At,
    pub paint: &'a Paint,
    /// Clip frame of the first frame, and how many.
    pub first: i64,
    pub count: i64,
    pub size: (u32, u32),
    pub alpha: bool,
    pub inside: Rect,
    /// FFmpeg arguments that write the clip's own picture as raw frames to stdout (footage);
    /// `None` for a drawn source.
    pub decode: Option<Vec<OsString>>,
    fps: String,
}

/// The painted pictures a plan's picture run needs, at the frame size `size`.
pub(crate) fn jobs<'a>(
    plan: &'a RenderPlan,
    size: (u32, u32),
    looks: &LookFiles,
) -> Result<Vec<Job<'a>>, MediaError> {
    let fps = plan.fps.ratio();
    let mut out = Vec::new();
    for (i, seg) in plan.segments.iter().enumerate() {
        let Some(paint) = seg.paint.as_deref() else {
            continue;
        };
        let footage = (!paint.inputs.is_empty()).then_some(&seg.source);
        let (decode, inside) = match footage {
            Some(SegmentSource::Media {
                path,
                src_in,
                picture,
                ..
            }) => {
                let source = picture
                    .stretch
                    .or(paint.inputs.first().map(|p| p.size))
                    .unwrap_or(size);
                let look = render::look_filter(paint.look.as_ref(), looks, false)?;
                let (mut args, off) = render::segment_input(plan, seg, *src_in, path);
                let chain = render::segment_picture(0, plan, seg, picture, off, size, &look);
                args.extend(["-filter_complex".into(), format!("{chain}[p]").into()]);
                (Some(raw_out(head(args), false)), fitted(source, size))
            }
            _ => (None, full(size)),
        };
        out.push(Job {
            at: At::Segment(i),
            paint,
            first: seg.clip_frame,
            count: seg.frames,
            size,
            alpha: false,
            inside,
            decode,
            fps: fps.clone(),
        });
    }
    for (j, o) in plan.overlays.iter().enumerate() {
        let Some(paint) = o.paint.as_deref() else {
            continue;
        };
        let skip = render::graph_skip(o);
        let count = o.head - skip + o.frames;
        let (decode, inside) = if paint.inputs.is_empty() {
            (None, full(size))
        } else {
            let r = paint.picture_rect(size).ok_or_else(|| {
                MediaError::Unsupported(format!("overlay '{}' has an empty picture", o.clip))
            })?;
            let look = render::look_filter(paint.look.as_ref(), looks, true)?;
            let args = overlay_decode(plan, o, skip, count, size, &r, &look);
            let inside = Rect {
                x: r.x.max(0) as u32,
                y: r.y.max(0) as u32,
                w: r.w,
                h: r.h,
            };
            (Some(raw_out(head(args), true)), inside)
        };
        out.push(Job {
            at: At::Overlay(j),
            paint,
            first: skip,
            count,
            size,
            alpha: true,
            inside,
            decode,
            fps: fps.clone(),
        });
    }
    Ok(out)
}

fn full((w, h): (u32, u32)) -> Rect {
    Rect { x: 0, y: 0, w, h }
}

/// Where the V1 graph puts a source of display size `src` in a `frame`: fitted inside
/// (`scale` with `force_original_aspect_ratio=decrease`, sizes rounded to nearest), centred by
/// `pad`, which keeps position and size on the chroma grid of 4:2:0 footage.
pub(crate) fn fitted((iw, ih): (u32, u32), (w, h): (u32, u32)) -> Rect {
    if iw == 0 || ih == 0 {
        return full((w, h));
    }
    let rescale = |a: u32, b: u32, c: u32| {
        ((u64::from(a) * u64::from(b) + u64::from(c) / 2) / u64::from(c)) as u32
    };
    let sw = rescale(h, iw, ih).min(w);
    let sh = rescale(w, ih, iw).min(h);
    Rect {
        x: ((w - sw) / 2) & !1,
        y: ((h - sh) / 2) & !1,
        w: sw & !1,
        h: sh & !1,
    }
}

/// The overlay's source as its picture before effects: cropped and fitted into the frame
/// (`r`, from `Paint::picture_rect`) with the filters the overlay graph uses without effects,
/// graded, and padded with transparency to the frame; item frames `skip..skip + count`, decoded
/// from where the source can be seeked to (`render::overlay_skip`).
fn overlay_decode(
    plan: &RenderPlan,
    o: &PlannedOverlay,
    skip: i64,
    count: i64,
    (w, h): (u32, u32),
    r: &cinecut_model::project::OverlayRect,
    look: &str,
) -> Vec<OsString> {
    let fps = plan.fps.ratio();
    let from = render::overlay_skip(o).min(skip);
    let (mut args, off) = render::overlay_input(plan, o, from, skip - from + count);
    let trim = if skip > from {
        format!(
            "trim=start_frame={}:end_frame={},setpts=PTS-STARTPTS",
            skip - from,
            skip - from + count
        )
    } else {
        format!("trim=end_frame={count}")
    };
    let (cx, cy, cw, ch) = r.crop;
    args.extend([
        "-filter_complex".into(),
        format!(
            "[0:v:0]{},fps={fps}:start_time=0,{}crop={cw}:{ch}:{cx}:{cy},scale={}:{}:flags=bicubic{},{}{look}setsar=1,format=yuva420p,{SDR709},pad={w}:{h}:{}:{}:color=black@0,tpad=stop_mode=clone:stop=-1,{trim}[p]",
            render::setpts(o.speed, off),
            render::stretch(&o.picture),
            r.w,
            r.h,
            render::convert(&o.picture),
            render::tonemap(&o.picture),
            r.x,
            r.y,
        )
        .into(),
    ]);
    args
}

fn head(inputs: Vec<OsString>) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error"]
        .iter()
        .map(OsString::from)
        .collect();
    args.extend(inputs);
    args
}

fn raw_out(mut args: Vec<OsString>, alpha: bool) -> Vec<OsString> {
    args.extend(
        [
            "-map",
            "[p]",
            "-f",
            "rawvideo",
            "-pix_fmt",
            pix_fmt(alpha),
            "pipe:1",
        ]
        .iter()
        .map(OsString::from),
    );
    args
}

fn pix_fmt(alpha: bool) -> &'static str {
    if alpha { "yuva420p" } else { "yuv420p" }
}

/// FFmpeg arguments that encode raw frames from stdin to `out`: FFV1 level 3, every frame a
/// key frame, slices for threads (measured for P12.1: 4 threads encode 1080p at 110 fps, and
/// 2160p wants more), BT.709 limited range, Matroska. The frames themselves are labelled
/// BT.709: asked for on the output only, FFmpeg 9 converts untagged frames (taken as BT.601).
/// Their chroma is labelled as sited left, where the painter puts it and where FFmpeg's decoders
/// put footage's: FFmpeg 9 resamples chroma by its siting where it converts (`xfade` works in
/// 4:4:4), so a painted picture must carry the same siting as the source it replaces.
fn encode_args(job: &Job, out: &Path) -> Vec<OsString> {
    let (w, h) = job.size;
    let big = u64::from(w) * u64::from(h) > 1920 * 1088;
    let (slices, threads) = if big { ("16", "8") } else { ("4", "4") };
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        pix_fmt(job.alpha),
        "-s",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(format!("{w}x{h}").into());
    args.push("-framerate".into());
    args.push(job.fps.clone().into());
    args.extend(
        [
            "-chroma_sample_location",
            "left",
            "-i",
            "pipe:0",
            "-vf",
            SDR709,
            "-c:v",
            "ffv1",
            "-level",
            "3",
            "-g",
            "1",
            "-slices",
            slices,
            "-slicecrc",
            "0",
            "-threads",
            threads,
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-f",
            "matroska",
        ]
        .iter()
        .map(OsString::from),
    );
    args.push(out.as_os_str().to_os_string());
    args
}

/// The cache key of a painted picture: what decides its pixels (the painters' key, which frames,
/// the size and rate), how media decodes and encodes it (FFmpeg's version, the arguments with
/// input files identified by size and time as in the part cache), never where it is written.
pub(crate) fn key(
    cache: &PartCache,
    backend: &Backend,
    job: &Job,
    painters: &dyn Painters,
    temp: &[&Path],
) -> String {
    let decode = job
        .decode
        .as_ref()
        .map(|a| cache.key(backend, a, Path::new("pipe:1"), temp, &[]))
        .unwrap_or_default();
    let encode = encode_args(job, Path::new("<out>"));
    let encode: Vec<String> = encode
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let data = format!(
        "cinecut-painted-1\n{}\n{} {} {}x{} {} {}\n{}\n{}\n{}",
        painters.key(job.paint),
        job.first,
        job.count,
        job.size.0,
        job.size.1,
        job.fps,
        job.alpha,
        backend.caps.version,
        decode,
        encode.join("\n")
    );
    let h = |salt: &str| cinecut_model::project::fnv1a64(format!("{salt}{data}").as_bytes());
    format!("{:016x}{:016x}", h(""), h("second half "))
}

/// Painting threads: the cores, at most 6, fewer when the buffers of large frames would need
/// more than about 256 MB.
fn threads(job: &Job) -> usize {
    let frame = frame_len(job.size, job.alpha).max(1);
    let fit = (256 << 20) / (2 * frame);
    fit.saturating_sub(2).clamp(1, 6)
}

/// Make the painted picture `job` into `out`. The painter's errors name the clip and its frame.
pub(crate) fn make(
    backend: &Backend,
    job: &Job,
    out: &Path,
    painters: &dyn Painters,
    cancel: &CancelToken,
) -> Result<(), MediaError> {
    let clip = job.paint.clip.clone();
    let failed = |frame: i64, message: String| MediaError::Painter {
        clip: clip.clone(),
        frame,
        message,
    };
    let painter = painters
        .painter(job.paint, job.size, job.alpha)
        .map_err(|e| failed(job.first, e))?;
    let (w, h) = job.size;
    let bytes = frame_len(job.size, job.alpha);
    let frames = Frames {
        count: u64::try_from(job.count).unwrap_or(0),
        bytes_in: bytes,
        bytes_out: bytes,
        threads: threads(job),
    };
    let limits = Limits {
        timeout: Duration::from_secs(60 + frames.count / 2),
        max_stdout: 0,
    };
    let first = job.first;
    let (alpha, inside) = (job.alpha, job.inside);
    let paint = |n: u64, input: Option<&[u8]>, out: &mut [u8]| {
        let picture = input.map(|yuv| Picture {
            w,
            h,
            yuv,
            alpha,
            inside,
        });
        painter.paint(first + n as i64, picture, out)
    };
    let encode = encode_args(job, out);
    let ran = match &job.decode {
        Some(decode) => process::run_piped(
            &backend.ffmpeg,
            decode,
            &encode,
            frames,
            limits,
            cancel,
            &paint,
        ),
        None => process::run_fed(&backend.ffmpeg, &encode, frames, limits, cancel, &paint),
    };
    match process::writing(ran, out) {
        Ok(_) => Ok(()),
        Err(MediaError::Painter { frame, message, .. }) => Err(failed(first + frame, message)),
        Err(e) => Err(e),
    }
}

/// Make the painted pictures of `plan`'s picture run at `profile` into `dir`, for
/// `render::compile_part_picture_painted`. `looks` holds the plan's baked looks
/// (`render::bake_looks`). A failed picture leaves no file.
pub fn make_pictures(
    backend: &Backend,
    plan: &RenderPlan,
    profile: Profile,
    looks: &LookFiles,
    dir: &Path,
    painters: &dyn Painters,
    cancel: &CancelToken,
) -> Result<PaintedFiles, MediaError> {
    let size = render::output_size(plan, profile);
    let mut files = PaintedFiles::new();
    for (n, job) in jobs(plan, size, looks)?.iter().enumerate() {
        let file = dir.join(format!("paint{n}.mkv"));
        make(backend, job, &file, painters, cancel).inspect_err(|_| {
            let _ = std::fs::remove_file(&file);
        })?;
        files.insert(job.at, file);
    }
    Ok(files)
}

/// The picture chain of a painted segment in the render's graph: the intermediate, read from
/// its first frame, on the timeline's clock, graded by `look` (the segment's: a drawn source
/// without effects keeps its look there).
pub(crate) fn segment_chain(k: usize, plan: &RenderPlan, seg: &Segment, look: &str) -> String {
    let fps = plan.fps.ratio();
    format!(
        "[{k}:v:0]{},fps={fps}:start_time=0,{look}setsar=1,format=yuv420p,{SDR709},trim=end_frame={},setpts=PTS-STARTPTS",
        clock(plan),
        seg.frames
    )
}

/// Timestamps of an intermediate on the timeline's clock: Matroska keeps milliseconds, so
/// frame k is put at k / fps exactly (every frame is a key frame, read in order).
pub(crate) fn clock(plan: &RenderPlan) -> String {
    format!("settb=expr={}/{},setpts=N", plan.fps.den, plan.fps.num)
}
