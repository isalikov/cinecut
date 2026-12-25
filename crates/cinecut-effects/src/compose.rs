//! Frames of a `Paint` (P12.4): the clip's picture (footage planes, or a drawn source) through
//! the clip's effects, and back to planes.
//!
//! - Footage comes as planes with its crop and look already applied by FFmpeg, and goes to RGBA
//!   once ([`yuv::to_rgba`]); a drawn source is drawn, then cropped and fitted as the `Paint`
//!   says and given its look.
//! - Each effect takes the result of the one before as its `picture`, in RGBA, with its own clock.
//! - The result goes back to planes once: opaque over black (V1), or with straight alpha
//!   (overlays). Samples of footage that no layer touched are copied, not converted, so an effect
//!   that only shows `picture` is bit-exact and one that draws a corner leaves the rest so.
//! - Frames without footage whose layers are the same as the frame before are not drawn again.

use crate::library::Library;
use crate::paint::{Canvas, Fit, Looks, Stack, fault};
use crate::yuv::{self, Planes, Rect, Touched};
use cinecut_core::effect::{DrawingSource, EffectDef};
use cinecut_core::plan::Paint;
use cinecut_core::time::{Rate, Time};
use cinecut_lang::fx::{Bound, Effect, Files, FxError, Layer, Place, Stage};
use resvg::tiny_skia::Transform;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// The clip's own picture for one frame: planes at the output size, and where the source's
/// picture lies in them (bars outside, transparent for effects).
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    pub planes: Planes<'a>,
    pub inside: Rect,
}

/// Draws the frames of one `Paint` at one output size. Shared by threads; frames come in any
/// order.
pub struct Composer {
    size: (u32, u32),
    alpha: bool,
    fps: Rate,
    library: Arc<Library>,
    looks: Looks,
    /// A drawn source, or `None` for footage.
    source: Option<Source>,
    effects: Vec<Step>,
    pool: Mutex<Vec<Scratch>>,
    /// The last frame without footage.
    still: Mutex<Option<Still>>,
}

impl std::fmt::Debug for Composer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Composer")
            .field("size", &self.size)
            .field("alpha", &self.alpha)
            .field("source", &self.source.is_some())
            .field("effects", &self.effects.len())
            .finish()
    }
}

/// A frame without footage: its layers and its planes.
struct Still {
    layers: Vec<Vec<Layer>>,
    bytes: Vec<u8>,
}

/// A drawn source: its clock is `src_in + speed · k / fps` at clip frame `k`.
struct Source {
    bound: Bound,
    stack: Stack,
    src_in: Time,
    speed: cinecut_core::time::Speed,
    /// The `Paint`'s look, for a drawn source with effects (footage gets it from FFmpeg).
    look: Option<cinecut_core::look::Look>,
}

/// An effect on the clip: its clock is `offset + k / fps` at clip frame `k`.
struct Step {
    bound: Bound,
    stack: Stack,
    offset: Time,
}

/// Buffers of one frame, reused.
struct Scratch {
    a: Canvas,
    b: Canvas,
    touched: Touched,
}

/// Buffers kept for the next frames: as many as threads paint at once, at most this many.
const POOL: usize = 16;

impl Composer {
    /// `size`: the output, the project's frame (`paint.frame`, the units of drawings and the
    /// `w`, `h` of effects) or smaller for previews, the same composition. `alpha`: yuva420p out
    /// (overlays), or yuv420p over black (V1). The fonts, pictures and LUTs that `paint` names
    /// must be in `library` ([`Paint::files`]).
    pub fn new(
        paint: &Paint,
        library: Arc<Library>,
        size: (u32, u32),
        alpha: bool,
    ) -> Result<Composer, FxError> {
        let frame = paint.frame;
        crate::paint::sizes(frame, size).map_err(fault)?;
        let fps = paint.fps;
        let stage = |frames: i64| Stage {
            width: frame.0,
            height: frame.1,
            fps,
            frames: frames.max(1),
        };
        let mut effects = Vec::new();
        for u in &paint.fx {
            let def = definition(&paint.effects, &u.effect)?;
            let effect = Effect::compile(&def.source, &files_of(def))?;
            let frames = u
                .part
                .map_or(paint.clip_frames, |p| fps.time_to_frames_round(p.total));
            let bound = effect.bind(&u.args, stage(frames))?;
            effects.push(Step {
                bound,
                stack: Stack::new(library.clone(), frame, size, Fit::Frame),
                offset: u.part.map_or(Time::ZERO, |p| p.offset),
            });
        }
        let source = match &paint.drawing {
            None => None,
            Some(d) => {
                let frames = fps.time_to_frames_round(paint.src_len);
                let effect = match &d.source {
                    DrawingSource::Svg {
                        text,
                        file,
                        images,
                        fonts,
                    } => {
                        let names: Vec<&str> = d.args.keys().map(String::as_str).collect();
                        let none = BTreeMap::new();
                        let luts = BTreeMap::new();
                        let files = Files {
                            drawings: &none,
                            images,
                            fonts,
                            luts: &luts,
                        };
                        Effect::drawing(text, file.as_deref(), &names, &files)?
                    }
                    DrawingSource::Effect { name } => {
                        let def = definition(&paint.effects, name)?;
                        Effect::compile(&def.source, &files_of(def))?
                    }
                };
                let bound = effect.bind(&d.args, stage(frames))?;
                // With effects, the source is cropped and fitted before them, like footage.
                let fit = if paint.fx.is_empty() {
                    Fit::Frame
                } else {
                    crop_fit(paint, frame, size)
                };
                Some(Source {
                    bound,
                    stack: Stack::new(library.clone(), frame, size, fit),
                    src_in: paint.src_in,
                    speed: paint.speed,
                    look: if paint.fx.is_empty() {
                        None
                    } else {
                        paint.look.clone().filter(|l| !l.is_neutral())
                    },
                })
            }
        };
        if source.is_none() && paint.inputs.is_empty() {
            return Err(FxError::new(
                Place::default(),
                format!(
                    "the clip {} has neither a picture nor a drawing",
                    paint.clip
                ),
            ));
        }
        Ok(Composer {
            size,
            alpha,
            fps,
            looks: Looks::new(library.clone()),
            library,
            source,
            effects,
            pool: Mutex::new(Vec::new()),
            still: Mutex::new(None),
        })
    }

    /// True when frames need the clip's own picture (footage).
    pub fn needs_picture(&self) -> bool {
        self.source.is_none()
    }

    /// Bytes of one output frame.
    pub fn frame_len(&self) -> usize {
        yuv::frame_len(self.size.0, self.size.1, self.alpha)
    }

    /// Clip frame `n` into `out` (yuv420p, or yuva420p with alpha; [`Composer::frame_len`]
    /// bytes). `picture`: the clip's own picture at the output size, for footage.
    pub fn paint(&self, n: i64, picture: Option<Picture>, out: &mut [u8]) -> Result<(), FxError> {
        if out.len() != self.frame_len() {
            return Err(fault(format!(
                "a frame of {}x{} needs {} bytes, not {}",
                self.size.0,
                self.size.1,
                self.frame_len(),
                out.len()
            )));
        }
        let footage = match (&self.source, picture) {
            (None, Some(p)) if (p.planes.w, p.planes.h) != self.size => {
                return Err(fault(format!(
                    "the clip's picture is {}x{}, the frame {}x{}",
                    p.planes.w, p.planes.h, self.size.0, self.size.1
                )));
            }
            (None, Some(p)) => Some(p),
            (None, None) => {
                return Err(fault(
                    "this clip's effects need its picture, and none was given",
                ));
            }
            (Some(_), _) => None,
        };
        // The layers of every part of the frame, computed first: frames without footage whose
        // layers did not change are copied.
        let k = self.fps.frames_to_time(n);
        let mut all: Vec<Vec<Layer>> = Vec::with_capacity(self.effects.len() + 1);
        if let Some(s) = &self.source {
            let clock = s.src_in.saturating_add(s.speed.src(k));
            all.push(s.bound.frame(clock, &*self.library)?);
        }
        for step in &self.effects {
            all.push(
                step.bound
                    .frame(step.offset.saturating_add(k), &*self.library)?,
            );
        }
        if footage.is_none()
            && let Ok(still) = self.still.lock()
            && let Some(still) = still.as_ref()
            && still.layers == all
        {
            out.copy_from_slice(&still.bytes);
            return Ok(());
        }
        let mut s = self.scratch();
        let result = self.compose(&all, footage, &mut s, out);
        if let Ok(mut pool) = self.pool.lock()
            && pool.len() < POOL
        {
            pool.push(s);
        }
        result?;
        if footage.is_none()
            && let Ok(mut still) = self.still.lock()
        {
            *still = Some(Still {
                layers: all,
                bytes: out.to_vec(),
            });
        }
        Ok(())
    }

    fn scratch(&self) -> Scratch {
        let (w, h) = self.size;
        self.pool
            .lock()
            .ok()
            .and_then(|mut p| p.pop())
            .unwrap_or_else(|| Scratch {
                a: Canvas::new(w, h),
                b: Canvas::new(w, h),
                touched: Touched::new(w, h),
            })
    }

    fn compose(
        &self,
        all: &[Vec<Layer>],
        footage: Option<Picture>,
        s: &mut Scratch,
        out: &mut [u8],
    ) -> Result<(), FxError> {
        s.touched.clear();
        let mut layers = all.iter();
        match (&self.source, footage) {
            (Some(src), _) => {
                let first = layers.next().map_or(&[][..], Vec::as_slice);
                src.stack
                    .compose(first, None, &mut s.a, None, &self.looks)?;
                if let Some(look) = &src.look {
                    self.looks.look(look)?.apply(&mut s.a.px);
                }
            }
            (None, Some(p)) => {
                yuv::to_rgba(&p.planes, p.inside, &mut s.a).map_err(fault)?;
            }
            (None, None) => {}
        }
        for (step, layers) in self.effects.iter().zip(layers) {
            step.stack.compose(
                layers,
                Some(&s.a),
                &mut s.b,
                Some(&mut s.touched),
                &self.looks,
            )?;
            std::mem::swap(&mut s.a, &mut s.b);
        }
        let keep = footage.as_ref().map(|p| (&p.planes, &s.touched));
        let done = if self.alpha {
            yuv::to_yuva(&s.a, keep, out)
        } else {
            yuv::to_yuv(&s.a, keep, out)
        };
        done.map_err(fault)
    }
}

fn definition<'a>(
    effects: &'a BTreeMap<String, EffectDef>,
    name: &str,
) -> Result<&'a EffectDef, FxError> {
    effects.get(name).ok_or_else(|| {
        FxError::new(
            Place::default(),
            format!("the effect {name} is not defined in this project"),
        )
    })
}

fn files_of(def: &EffectDef) -> Files<'_> {
    Files {
        drawings: &def.drawings,
        images: &def.images,
        fonts: &def.fonts,
        luts: &def.luts,
    }
}

/// Where a drawn source lands before its effects: drawn at the output size, the crop cut and
/// scaled into the fitted rectangle, transparent around (`Paint::picture_rect`). Drawn by a
/// transform rather than scaled afterwards, so edges stay sharp.
fn crop_fit(paint: &Paint, frame: (u32, u32), size: (u32, u32)) -> Fit {
    let Some(r) = paint.picture_rect(size) else {
        return Fit::Frame;
    };
    let (cx, cy, cw, ch) = r.crop;
    if (cw, ch, cx, cy) == (size.0, size.1, 0, 0) && (r.x, r.y, r.w, r.h) == (0, 0, size.0, size.1)
    {
        return Fit::Frame;
    }
    // Frame units -> output pixels -> the crop's pixels moved and scaled into the rectangle.
    let base = Transform::from_scale(
        size.0 as f32 / frame.0 as f32,
        size.1 as f32 / frame.1 as f32,
    );
    let (sx, sy) = (r.w as f32 / cw.max(1) as f32, r.h as f32 / ch.max(1) as f32);
    let place = Transform::from_row(
        sx,
        0.0,
        0.0,
        sy,
        r.x as f32 - cx as f32 * sx,
        r.y as f32 - cy as f32 * sy,
    );
    let clip = clip_rect(r.x, r.y, r.w, r.h, size);
    Fit::Placed {
        transform: place.pre_concat(base),
        clip,
    }
}

/// The part of a rectangle inside the output.
fn clip_rect(x: i64, y: i64, w: u32, h: u32, size: (u32, u32)) -> Rect {
    let x0 = x.clamp(0, i64::from(size.0));
    let y0 = y.clamp(0, i64::from(size.1));
    let x1 = (x + i64::from(w)).clamp(0, i64::from(size.0));
    let y1 = (y + i64::from(h)).clamp(0, i64::from(size.1));
    Rect {
        x: x0 as u32,
        y: y0 as u32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinecut_core::effect::Drawing;
    use cinecut_core::time::Speed;

    fn drawn(svg: &str) -> Paint {
        Paint {
            clip: "c1".into(),
            fps: Rate { num: 25, den: 1 },
            frame: (16, 8),
            drawing: Some(Drawing {
                source: DrawingSource::Svg {
                    text: svg.into(),
                    file: None,
                    images: BTreeMap::new(),
                    fonts: BTreeMap::new(),
                },
                args: BTreeMap::new(),
            }),
            fx: Vec::new(),
            effects: BTreeMap::new(),
            src_in: Time::ZERO,
            speed: Speed::ONE,
            src_len: Rate { num: 25, den: 1 }.frames_to_time(10),
            clip_frames: 10,
            inputs: Vec::new(),
            look: None,
            crop: [0.0; 4],
        }
    }

    /// A frame whose layers are those of the frame before is copied, not drawn.
    #[test]
    fn unchanging_frames_are_drawn_once() {
        let p = drawn(r##"<svg><rect width="8" height="8" fill="#fff"/></svg>"##);
        let c = Composer::new(&p, Arc::new(Library::new()), (16, 8), true).unwrap();
        let mut first = vec![0; c.frame_len()];
        c.paint(0, None, &mut first).unwrap();
        // Mark the kept frame: a later frame with the same layers shows the mark.
        let mark = {
            let mut still = c.still.lock().unwrap();
            let s = still.as_mut().unwrap();
            assert_eq!(s.bytes, first);
            s.bytes[0] ^= 0xff;
            s.bytes.clone()
        };
        let mut again = vec![0; c.frame_len()];
        c.paint(7, None, &mut again).unwrap();
        assert_eq!(again, mark);
        // A changing drawing is drawn every frame.
        let p = drawn(r##"<svg><rect width="{8 * p}" height="8" fill="#fff"/></svg>"##);
        let c = Composer::new(&p, Arc::new(Library::new()), (16, 8), true).unwrap();
        let (mut a, mut b) = (vec![0; c.frame_len()], vec![0; c.frame_len()]);
        c.paint(2, None, &mut a).unwrap();
        c.paint(8, None, &mut b).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn rectangles_are_clipped_to_the_frame() {
        let r = clip_rect(-4, 2, 10, 100, (8, 8));
        assert_eq!((r.x, r.y, r.w, r.h), (0, 2, 6, 6));
        let r = clip_rect(20, 0, 4, 4, (8, 8));
        assert_eq!(r.w, 0);
    }
}
