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
//! In a render in parts such footage is decoded once ([`Painting`]): the decoder of a part's
//! picture goes on to the next part's, which starts where it ended and is cut from the same graph
//! ([`link`]), and waits between them, blocked on its full pipe. A new decoder in every part would
//! decode all the parts before it again, about n²/2 parts for a clip across n.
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
use crate::process::{self, CancelToken, Decoder, Frames, Limits};
use crate::render::{self, LookFiles, PartCache, Profile, SDR709};
use cinecut_model::plan::{
    Paint, PlannedOverlay, RenderPlan, Segment, SegmentSource, SourcePicture,
};
use cinecut_model::project::OverlayRect;
use cinecut_model::time::Time;
use std::collections::BTreeMap;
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
    /// Frames `decode` drops before the first: footage that cannot be seeked to a frame is decoded
    /// from the clip's start.
    pub dropped: i64,
    /// For footage that cannot be seeked to a frame, the graph it is decoded through, from which
    /// any run of its frames can be cut ([`link`]).
    graph: Option<Graph<'a>>,
    fps: String,
}

/// The one graph through which footage that cannot be seeked to a frame is decoded: from the
/// clip's start (an overlay's: its item's), whichever of its frames a render keeps. A range or a
/// part keeps a run of them (`skip`, `trim`), so frame k is the same in every run that has it.
enum Graph<'a> {
    Segment {
        plan: &'a RenderPlan,
        seg: &'a Segment,
        src_in: Time,
        path: &'a str,
        picture: &'a SourcePicture,
        look: String,
    },
    Overlay {
        plan: &'a RenderPlan,
        o: &'a PlannedOverlay,
        r: OverlayRect,
        look: String,
    },
}

impl Graph<'_> {
    /// The decoder of its frames `first..end` (clip frames; an overlay's item frames).
    fn decode(&self, size: (u32, u32), first: i64, end: i64) -> Vec<OsString> {
        match self {
            Graph::Segment {
                plan,
                seg,
                src_in,
                path,
                picture,
                look,
            } => {
                let cut = render::Cut {
                    speed: seg.speed,
                    skip: first,
                    end,
                };
                segment_decode(plan, cut, *src_in, path, picture, size, look)
            }
            Graph::Overlay { plan, o, r, look } => raw_out(
                head(overlay_decode(plan, o, first, end - first, size, r, look)),
                true,
            ),
        }
    }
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
        let (decode, inside, graph) = match footage {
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
                let cut = render::Cut::of(seg);
                let decode = segment_decode(plan, cut, *src_in, path, picture, size, &look);
                // Decoded from the clip's start, `skip` being the segment's first clip frame.
                let unseekable = paint.inputs.first().is_some_and(|p| !p.seekable);
                let graph = unseekable.then(|| Graph::Segment {
                    plan,
                    seg,
                    src_in: *src_in,
                    path,
                    picture,
                    look,
                });
                (Some(decode), fitted(source, size), graph)
            }
            _ => (None, full(size), None),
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
            dropped: seg.skip,
            graph,
            fps: fps.clone(),
        });
    }
    for (j, o) in plan.overlays.iter().enumerate() {
        let Some(paint) = o.paint.as_deref() else {
            continue;
        };
        let skip = render::graph_skip(o);
        let count = o.head - skip + o.frames;
        let (decode, inside, graph) = if paint.inputs.is_empty() {
            (None, full(size), None)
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
            let graph = (!o.seekable).then_some(Graph::Overlay { plan, o, r, look });
            (Some(raw_out(head(args), true)), inside, graph)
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
            dropped: skip - render::overlay_skip(o).min(skip),
            graph,
            fps: fps.clone(),
        });
    }
    Ok(out)
}

/// A V1 clip's footage as its picture before effects, as raw frames: frames `cut` of the graph
/// the render uses for the clip without effects (speed, rate, fit, conversions, look).
fn segment_decode(
    plan: &RenderPlan,
    cut: render::Cut,
    src_in: Time,
    path: &str,
    picture: &SourcePicture,
    size: (u32, u32),
    look: &str,
) -> Vec<OsString> {
    let (mut args, off) = render::segment_input(plan, cut, src_in, path);
    let chain = render::segment_picture(0, plan, cut, picture, off, size, look);
    args.extend(["-filter_complex".into(), format!("{chain}[p]").into()]);
    raw_out(head(args), false)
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

/// A decoder of footage that cannot be seeked to a frame, at the first frame of a job of a render
/// in parts, which goes on from part to part ([`Painting`]).
pub(crate) struct Reading {
    pub decoder: Decoder,
    /// Where its frames end: at the end of the last job of the clip it goes on to.
    pub end: i64,
    /// Frames it decodes and drops before this job's: all before them when it starts here,
    /// none when it comes from the part before.
    pub dropped: i64,
}

/// Make the painted picture `job` into `out`, its footage read by `reading` (a decoder that goes
/// on from part to part) or else by a decoder of its own. Returns `reading`'s decoder when its
/// frames go on beyond this job's. Errors name the clip, a painter's its frame too.
pub(crate) fn make(
    backend: &Backend,
    job: &Job,
    out: &Path,
    painters: &dyn Painters,
    cancel: &CancelToken,
    reading: Option<Reading>,
) -> Result<Option<Decoder>, MediaError> {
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
    // The deadline counts the work of this picture: its frames and those its decoder drops
    // before them, never the time a decoder waited between parts.
    let work = |dropped: i64| Limits {
        timeout: Duration::from_secs(60 + (frames.count + u64::try_from(dropped).unwrap_or(0)) / 2),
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
    let ran = match (&job.decode, reading) {
        (None, _) => process::run_fed(&backend.ffmpeg, &encode, frames, work(0), cancel, &paint)
            .map(|_| None),
        (Some(decode), None) => process::run_piped(
            &backend.ffmpeg,
            decode,
            &encode,
            frames,
            work(job.dropped),
            cancel,
            &paint,
        )
        .map(|_| None),
        (Some(_), Some(mut r)) => {
            let last = r.end <= job.first + job.count;
            process::run_continued(
                &backend.ffmpeg,
                &mut r.decoder,
                last,
                &encode,
                frames,
                work(r.dropped),
                cancel,
                &paint,
            )
            .map(|_| (!last).then_some(r.decoder))
        }
    };
    match process::writing(ran, out) {
        Ok(onward) => Ok(onward),
        Err(MediaError::Painter { frame, message, .. }) => Err(failed(first + frame, message)),
        Err(e) => Err(of_clip(e, &clip)),
    }
}

/// `e`, saying whose picture was being painted (stderr stays as FFmpeg wrote it).
fn of_clip(e: MediaError, clip: &str) -> MediaError {
    match e {
        MediaError::Failed { what, code, stderr } => MediaError::Failed {
            what: format!("clip '{clip}': {what}"),
            code,
            stderr,
        },
        MediaError::Io(m) => MediaError::Io(format!("clip '{clip}': {m}")),
        MediaError::Timeout { secs, stderr } => MediaError::Timeout {
            secs,
            stderr: format!("{stderr}\npainting clip '{clip}'"),
        },
        e => e,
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
        make(backend, job, &file, painters, cancel, None).inspect_err(|_| {
            let _ = std::fs::remove_file(&file);
        })?;
        files.insert(job.at, file);
    }
    Ok(files)
}

/// How the decoder of a job of a render in parts goes on ([`link`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Link {
    /// The job of the next part that continues this one's decoder.
    pub next: Option<usize>,
    /// The first job (part, index) of the clip that this one continues, whose graph its decoders
    /// run: itself when it continues none.
    pub head: (usize, usize),
    /// Where the frames of the decoder end: at the end of the last job that continues it.
    pub end: i64,
}

/// Links the jobs of consecutive parts that read their footage through one decoder. Footage that
/// cannot be seeked to a frame is decoded from the clip's start, so a decoder of its own in every
/// part would decode all the parts before it again.
///
/// A job continues one of the part before that ends where it starts when the first job of that
/// one's clip (the head) has the same arguments for the frames from its first to this job's end.
/// Every decoder of the clip runs the head's graph, from the first frame it is needed for to the
/// last job's end. Frame k of a graph does not depend on where it starts and ends cutting (it
/// decodes from the clip's start, and its input runs 0.5 s of source past its last frame), so each
/// job gets the frames its own decoder gives it. A job that overlaps the one before (a part
/// boundary inside an overlay's fade or a dissolve) starts a decoder of its own, as before.
pub(crate) fn link(parts: &[Vec<Job>]) -> Vec<Vec<Link>> {
    let mut links: Vec<Vec<Link>> = (parts.iter().enumerate())
        .map(|(i, jobs)| {
            (jobs.iter().enumerate())
                .map(|(j, job)| Link {
                    next: None,
                    head: (i, j),
                    end: job.first + job.count,
                })
                .collect()
        })
        .collect();
    for i in 1..parts.len() {
        for (b, job) in parts[i].iter().enumerate() {
            let Some(graph) = &job.graph else {
                continue;
            };
            let end = job.first + job.count;
            let continues = |a: usize| {
                let (prev, link) = (&parts[i - 1][a], links[i - 1][a]);
                let head = &parts[link.head.0][link.head.1];
                link.next.is_none()
                    && prev.first + prev.count == job.first
                    && head.graph.as_ref().is_some_and(|g| {
                        g.decode(head.size, head.first, end)
                            == graph.decode(job.size, head.first, end)
                    })
            };
            if let Some(a) = (0..parts[i - 1].len()).find(|&a| continues(a)) {
                links[i - 1][a].next = Some(b);
                links[i][b].head = links[i - 1][a].head;
            }
        }
    }
    for i in (0..parts.len().saturating_sub(1)).rev() {
        for a in 0..links[i].len() {
            if let Some(b) = links[i][a].next {
                links[i][a].end = links[i + 1][b].end;
            }
        }
    }
    links
}

/// Most decoders that wait between parts at once. A waiting FFmpeg uses no processor but keeps
/// the frames of its decoder and filters (measured: about 180 MB for 1080p H.264). Beyond this,
/// the decoders that cost least to start again end, and the parts that need them decode from the
/// clip's start, as every part did before ([`Painting::wait`]).
const MAX_WAITING: usize = 4;

/// A decoder waiting at a job that needs none of its frames (its picture or its part is cached)
/// passes them on, read and dropped, when that costs less than starting a new one where frames
/// are needed again. Passing costs decoding and a trip through the pipe per frame; a new decoder
/// decodes every frame from the clip's start again, since the footage cannot be seeked to a frame.
/// A frame costs about twice as much to decode as to pass through the pipe (measured for P12.5b
/// on light 1080p H.264 at 59.94 fps into a 30 fps film: about 2.3 and 1.1 ms; camera footage
/// costs more to decode), so passing n frames is worth it for a decoder that has decoded at least
/// n / 2 so far.
const PASS_PER_DECODED: i64 = 2;

/// The painted pictures of a render in parts: the jobs of every part, how their decoders go on
/// from part to part ([`link`]), and the decoders waiting between parts, each blocked on its full
/// pipe. Dropping it ends them, whatever ends the render.
pub(crate) struct Painting<'a> {
    pub jobs: Vec<Vec<Job<'a>>>,
    links: Vec<Vec<Link>>,
    /// Decoders by the job (part, index) at whose first frame they wait, with what starting them
    /// again would cost: the source time from the clip's start.
    waiting: BTreeMap<(usize, usize), (Decoder, Time)>,
}

impl<'a> Painting<'a> {
    pub(crate) fn new(
        parts: &'a [RenderPlan],
        size: (u32, u32),
        looks: &LookFiles,
    ) -> Result<Painting<'a>, MediaError> {
        let jobs = (parts.iter())
            .map(|p| jobs(p, size, looks))
            .collect::<Result<Vec<_>, _>>()?;
        let links = link(&jobs);
        Ok(Painting {
            jobs,
            links,
            waiting: BTreeMap::new(),
        })
    }

    /// Whether a decoder may go on from part to part: some job continues one of the part before.
    pub(crate) fn goes_on(&self) -> bool {
        self.links.iter().flatten().any(|l| l.next.is_some())
    }

    /// Make job `at` (part, index) into `out`, with the decoder that waits for it if there is one;
    /// its decoder waits for the next part's job of the clip if that is worth it. `needs` says
    /// whether a job will need frames (neither its picture nor its part is cached).
    pub(crate) fn make(
        &mut self,
        at: (usize, usize),
        backend: &Backend,
        out: &Path,
        painters: &dyn Painters,
        cancel: &CancelToken,
        needs: &dyn Fn((usize, usize)) -> bool,
    ) -> Result<(), MediaError> {
        let waiting = self.waiting.remove(&at);
        let link = self.links[at.0][at.1];
        let next = (link.next.map(|b| (at.0 + 1, b)))
            .filter(|&n| self.worth(n, self.jobs[n.0][n.1].first, needs) && self.room(n));
        let job = &self.jobs[at.0][at.1];
        let reading = match waiting {
            Some((decoder, _)) => Some(Reading {
                decoder,
                end: link.end,
                dropped: 0,
            }),
            None => match (next, &self.jobs[link.head.0][link.head.1].graph) {
                (Some(_), Some(graph)) => {
                    let args = graph.decode(job.size, job.first, link.end);
                    let decoder = Decoder::start(&backend.ffmpeg, &args)
                        .map_err(|e| of_clip(e, &job.paint.clip))?;
                    Some(Reading {
                        decoder,
                        end: link.end,
                        dropped: job.dropped,
                    })
                }
                _ => None,
            },
        };
        let onward = make(backend, job, out, painters, cancel, reading)?;
        if let (Some(decoder), Some(n)) = (onward, next) {
            self.wait(n, decoder);
        }
        Ok(())
    }

    /// Job `at` needs no frames: its picture or its part is cached. A decoder that waits for it
    /// passes its frames on to the next part's job of the clip, or ends ([`PASS_PER_DECODED`]).
    pub(crate) fn pass(
        &mut self,
        at: (usize, usize),
        cancel: &CancelToken,
        needs: &dyn Fn((usize, usize)) -> bool,
    ) -> Result<(), MediaError> {
        let Some((mut decoder, _)) = self.waiting.remove(&at) else {
            return Ok(());
        };
        let job = &self.jobs[at.0][at.1];
        let next = (self.links[at.0][at.1].next.map(|b| (at.0 + 1, b)))
            .filter(|&n| self.worth(n, job.first, needs) && self.room(n));
        let Some(next) = next else {
            return Ok(());
        };
        let count = u64::try_from(job.count).unwrap_or(0);
        let limits = Limits {
            timeout: Duration::from_secs(60 + count / 2),
            max_stdout: 0,
        };
        let bytes = frame_len(job.size, job.alpha);
        process::skip_frames(&mut decoder, count, bytes, limits, cancel)
            .map_err(|e| of_clip(e, &job.paint.clip))?;
        self.wait(next, decoder);
        Ok(())
    }

    /// Lets `decoder` wait at the first frame of job `at`, in place of the decoder cheapest to start
    /// again of those that wait for a later part than the one being made, when [`MAX_WAITING`]
    /// wait already and that one costs less; otherwise it ends.
    fn wait(&mut self, at: (usize, usize), decoder: Decoder) {
        let cost = self.cost(at);
        if self.waiting.len() >= MAX_WAITING {
            match self.cheapest_later(at) {
                Some((k, c)) if c < cost => drop(self.waiting.remove(&k)),
                _ => return,
            }
        }
        self.waiting.insert(at, (decoder, cost));
    }

    /// Whether a decoder may wait at the first frame of job `at` ([`Painting::wait`]).
    fn room(&self, at: (usize, usize)) -> bool {
        self.waiting.len() < MAX_WAITING
            || self
                .cheapest_later(at)
                .is_some_and(|(_, c)| c < self.cost(at))
    }

    /// Of the decoders that wait for a part from `at`'s on, the one cheapest to start again. Those
    /// that wait for the part being made are about to be read.
    fn cheapest_later(&self, at: (usize, usize)) -> Option<((usize, usize), Time)> {
        (self.waiting.iter())
            .filter(|(k, _)| k.0 >= at.0)
            .map(|(k, (_, c))| (*k, *c))
            .min_by_key(|&(_, c)| c)
    }

    /// What starting a decoder again at the first frame of job `at` costs: the source time from
    /// the clip's start that it decodes.
    fn cost(&self, at: (usize, usize)) -> Time {
        let job = &self.jobs[at.0][at.1];
        (job.paint.speed).src(job.paint.fps.frames_to_time(job.first))
    }

    /// Whether a decoder that has decoded `decoded` frames of its clip, about to give the first
    /// frame of job `at`, is worth keeping: a job of the clip from `at` on needs frames, and
    /// passing those before it costs less than decoding them again ([`PASS_PER_DECODED`]).
    fn worth(
        &self,
        at: (usize, usize),
        decoded: i64,
        needs: &dyn Fn((usize, usize)) -> bool,
    ) -> bool {
        let mut t = at;
        while !needs(t) {
            match self.links[t.0][t.1].next {
                Some(b) => t = (t.0 + 1, b),
                None => return false,
            }
        }
        self.jobs[t.0][t.1].first - decoded <= PASS_PER_DECODED * decoded
    }

    /// After part `part`: no decoder waits for its jobs any more.
    pub(crate) fn done_with(&mut self, part: usize) {
        self.waiting.retain(|&(p, _), _| p > part);
    }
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
