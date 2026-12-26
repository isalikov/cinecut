//! A clip's own picture at chosen frames, as a render hands it to the clip's painter: what
//! `watch` draws a clip with effects from.
//!
//! The plan holds the clip alone (`cinecut_model::plan::clip_alone`); its painted picture is
//! decoded by the render's own arguments (`painted::jobs`), run once up to the last frame asked
//! for, keeping only the frames asked for. The plan decides where decoding starts: footage that
//! can be seeked to a frame from its range, other footage from the clip's in point
//! (`Segment::skip`, `render::overlay_skip`), so the frames are those of a render of the clip in
//! any range.

use crate::backend::Backend;
use crate::error::MediaError;
use crate::painted::{self, Rect, frame_len};
use crate::process::{self, CancelToken, Limits};
use crate::render;
use crate::tmp::TempDir;
use cinecut_model::plan::RenderPlan;
use std::time::Duration;

/// Frames asked for at a time (as many as a contact sheet shows).
pub const MAX_PICTURES: usize = 48;

/// Bytes of the frames asked for at a time.
const MAX_BYTES: u64 = 512 << 20;

/// The clip's own picture at the frames asked for.
#[derive(Debug, Clone)]
pub struct Pictures {
    /// Clip id.
    pub clip: String,
    pub size: (u32, u32),
    /// yuva420p (straight alpha) on an overlay, else yuv420p.
    pub alpha: bool,
    /// Where the source's picture lies (see `painted::Picture::inside`).
    pub inside: Rect,
    /// One frame per frame asked for, in the order asked.
    pub frames: Vec<Vec<u8>>,
}

/// The picture a render of `plan` at frame size `size` hands to the painter of its one clip with
/// effects on footage, for clip frames `ns` (in any order, repeats allowed; at most
/// [`MAX_PICTURES`]). A frame outside the plan's frames of the clip is an error that names it.
pub fn pictures(
    backend: &Backend,
    plan: &RenderPlan,
    size: (u32, u32),
    ns: &[i64],
    cancel: &CancelToken,
) -> Result<Pictures, MediaError> {
    if ns.is_empty() || ns.len() > MAX_PICTURES {
        return Err(MediaError::Unsupported(format!(
            "1..{MAX_PICTURES} frames at a time, not {}",
            ns.len()
        )));
    }
    let temp = TempDir::new("pictures")?;
    let looks = render::bake_looks(std::slice::from_ref(plan), temp.path())?;
    let jobs = painted::jobs(plan, size, &looks)?;
    let mut footage = jobs.iter().filter(|j| j.decode.is_some());
    let (Some(job), None) = (footage.next(), footage.next()) else {
        return Err(MediaError::Unsupported(
            "the plan must hold one clip with effects on footage".into(),
        ));
    };
    let Some(decode) = job.decode.as_ref() else {
        return Err(MediaError::Unsupported("no footage to decode".into()));
    };
    let clip = job.paint.clip.clone();
    let (first, end) = (job.first, job.first + job.count);
    if let Some(n) = ns.iter().find(|&&n| n < first || n >= end) {
        return Err(MediaError::Unsupported(format!(
            "frame {n} of clip '{clip}' is outside its frames {first}..{end}"
        )));
    }
    let bytes = frame_len(size, job.alpha);
    if ns.len() as u64 * bytes as u64 > MAX_BYTES {
        return Err(MediaError::TooLarge(format!(
            "{} frames of {}x{} need more than {} MB",
            ns.len(),
            size.0,
            size.1,
            MAX_BYTES >> 20
        )));
    }
    let last = ns.iter().copied().max().unwrap_or(first);
    // Decoding never starts before the clip's first frame (but for a short seek lead), as the
    // render's own decodes of painted pictures are timed (`painted::make`).
    let limits = Limits {
        timeout: Duration::from_secs(60 + u64::try_from(last + 1).unwrap_or(0) / 2),
        max_stdout: 0,
    };
    let mut frames: Vec<Option<Vec<u8>>> = vec![None; ns.len()];
    let mut n = first;
    let fin = process::run_stream(
        &backend.ffmpeg,
        decode,
        limits,
        cancel,
        bytes,
        |_| None,
        &mut |buf| {
            if buf.len() != bytes {
                return false;
            }
            for (slot, _) in frames.iter_mut().zip(ns).filter(|(_, m)| **m == n) {
                *slot = Some(buf.to_vec());
            }
            n += 1;
            n <= last
        },
    )?;
    process::check(&fin, "decoding the clip's picture")?;
    let frames = frames
        .into_iter()
        .zip(ns)
        .map(|(f, m)| {
            f.ok_or_else(|| {
                MediaError::Parse(format!(
                    "frame {m} of clip '{clip}' was not decoded (FFmpeg gave frames {first}..{n})"
                ))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Pictures {
        clip,
        size,
        alpha: job.alpha,
        inside: job.inside,
        frames,
    })
}
