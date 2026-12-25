//! One drawing, from SVG text to pixels: Cinecut's check, `usvg`'s parse, the check of what the
//! parse resolved (`cost.rs`), and `resvg`'s render. All of it runs on a thread of its own with a
//! stack chosen here, so that the depth the check allows is far from overflowing it, and so that
//! a panic inside the SVG libraries ends as an error instead of taking the process down.

use crate::check::{self, Pre};
use crate::cost;
use crate::facts::{self, TreeFacts};
use crate::library::{Fonts, INTER, Library};
use crate::net;
use resvg::tiny_skia;
use resvg::usvg;
use std::sync::Mutex;

/// The stack of a drawing thread. The check allows `limits::DEPTH` levels; the renderer needs
/// roughly 3 KiB of stack per level (measured: 668 levels on 2 MiB).
const STACK: usize = 8 << 20;

/// What is wrong with a drawing, and the byte of its SVG text it is about, if any.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fault {
    pub byte: Option<usize>,
    pub message: String,
}

impl Fault {
    pub fn new(message: String) -> Fault {
        Fault {
            byte: None,
            message,
        }
    }

    pub fn at(byte: usize, message: String) -> Fault {
        Fault {
            byte: Some(byte),
            message,
        }
    }
}

/// A drawing to check or draw: its SVG text and the frame its units are pixels of.
#[derive(Clone, Copy)]
pub(crate) struct Job<'a> {
    pub svg: &'a str,
    pub library: &'a Library,
    pub frame: (u32, u32),
}

/// Checks everything that would make drawing `job` fail, without drawing.
pub(crate) fn check(job: Job) -> Result<(), Fault> {
    run(job, Want::Check).map(|_| ())
}

/// Draws `job` at `size`, into `buf` (its contents do not matter; it is resized). `at`: from the
/// frame's units to output pixels; `None` scales the frame to `size`.
pub(crate) fn render(
    job: Job,
    size: (u32, u32),
    at: Option<tiny_skia::Transform>,
    buf: Vec<u8>,
) -> Result<Vec<u8>, Fault> {
    match run(job, Want::Pixels(Out { size, at, buf }))? {
        Got::Pixels(px) => Ok(px),
        _ => Err(Fault::new("the drawing gave no pixels".into())),
    }
}

/// The texts of `job` and whether it draws anything, without drawing (`facts.rs`). `at`: from
/// the frame's units to the frame's pixels (the identity, or a drawn source's crop and fit);
/// `visible`: where it can be seen there (x0, y0, x1, y1).
pub(crate) fn facts(
    job: Job,
    at: tiny_skia::Transform,
    visible: [f32; 4],
) -> Result<TreeFacts, Fault> {
    match run(job, Want::Facts(at, visible))? {
        Got::Facts(f) => Ok(f),
        _ => Err(Fault::new("the drawing gave no facts".into())),
    }
}

/// What the drawing thread is asked for.
enum Want {
    Check,
    Pixels(Out),
    Facts(tiny_skia::Transform, [f32; 4]),
}

enum Got {
    Checked,
    Pixels(Vec<u8>),
    Facts(TreeFacts),
}

/// Where a drawing goes.
struct Out {
    size: (u32, u32),
    at: Option<tiny_skia::Transform>,
    buf: Vec<u8>,
}

fn run(job: Job, want: Want) -> Result<Got, Fault> {
    let svg = job.svg;
    let outcome = guarded(move || net::catch(|| work(job, want)));
    let (result, warnings) = outcome.map_err(|panic| {
        let start: String = svg.split_whitespace().collect::<Vec<_>>().join(" ");
        let start: String = start.chars().take(80).collect();
        Fault::new(format!(
            "the SVG renderer stopped while drawing this frame of \"{start}…\" ({panic}); \
             nothing was drawn. This is a fault of the renderer, not of the drawing: simplify \
             the drawing around what changed last, and report it"
        ))
    })?;
    let drawn = result?;
    if let Some(w) = warnings
        .iter()
        .find(|w| !follows_from_zero(w) && !below_a_pixel(w))
    {
        return Err(warning(svg, w));
    }
    Ok(drawn)
}

/// Warnings of `tiny-skia` about what is too small or too thin to be seen where it is drawn, or
/// what the SVG rules do not draw. Whether most of them come depends on the size a frame is drawn
/// at, which must not decide whether it can be drawn; none leaves out anything that could be
/// seen there, so they are no error:
/// - a fill, clip or mask whose width or height is under 1/4096 of a pixel (no area);
/// - a stroke with butt caps all of whose segments are shorter than 1/16384 of a pixel, or a
///   dashed one of length 0 (the SVG rules do not stroke a subpath of length 0 with butt caps;
///   round and square caps are drawn, and a dashed one is refused by `cost.rs`);
/// - a picture or a pattern whose transform cannot be inverted there: a picture smaller than
///   about 0.004 square pixels in all, or a transform the SVG rules do not draw (a pattern tile
///   under one pixel of the frame is refused by `cost.rs`);
/// - a gradient squeezed under about 1/250000 of a pixel with a rotation or a skew.
fn below_a_pixel(w: &str) -> bool {
    const BELOW: [&str; 5] = [
        "empty paths and horizontal/vertical lines cannot be filled",
        "path stroking failed",
        "path dashing failed",
        "failed to invert a pattern transform. Nothing will be rendered",
        "failed to invert a gradient transform. Nothing will be rendered",
    ];
    BELOW.contains(&w)
}

/// Warnings about sizes that are zero or less: the shape, picture or effect is invisible by its
/// own numbers, which is what a value moving from 0 means at its first frame. (Missing sizes are
/// refused by the check before.)
fn follows_from_zero(w: &str) -> bool {
    const ZERO: [&str; 6] = [
        "has an invalid 'width' value",
        "has an invalid 'height' value",
        "has an invalid 'r' value",
        "has an invalid 'rx' value",
        "has an invalid 'ry' value",
        "zero-sized shapes",
    ];
    ZERO.iter().any(|z| w.contains(z))
        || w.starts_with("Image has an invalid size")
        || w.ends_with("has an invalid size. Skipped.")
        || w.ends_with("has an invalid region. Skipped.")
        || w.contains("has less than 2 points")
}

/// The renderer's warning as an error, placed at the value it quotes if that can be found.
fn warning(svg: &str, w: &str) -> Fault {
    let quoted = w.split('\'').nth(1).filter(|q| q.len() >= 2);
    let byte = quoted.and_then(|q| svg.find(q));
    Fault {
        byte,
        message: format!(
            "the SVG renderer would leave something out here: \"{}\"",
            w.trim_end_matches('.')
        ),
    }
}

/// Runs `f` on a thread with a large stack. A panic becomes its message.
pub(crate) fn guarded<T: Send>(f: impl FnOnce() -> T + Send) -> Result<T, String> {
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("cinecut-draw".into())
            .stack_size(STACK)
            .spawn_scoped(scope, f)
            .map_err(|e| format!("no thread to draw on: {e}"))?;
        handle.join().map_err(|payload| {
            payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic without a message".to_string())
        })
    })
}

fn options(frame: (u32, u32)) -> Result<usvg::Options, Fault> {
    let default_size = usvg::Size::from_wh(frame.0 as f32, frame.1 as f32)
        .ok_or_else(|| Fault::new(format!("a frame of {}x{} pixels", frame.0, frame.1)))?;
    Ok(usvg::Options {
        font_family: INTER.into(),
        default_size,
        languages: vec!["en".into()],
        ..usvg::Options::default()
    })
}

/// The work on the drawing thread.
fn work(job: Job, want: Want) -> Result<Got, Fault> {
    let doc = check::parse(job.svg)?;
    let (pre, rewrites) = check::check(&doc, job.library, job.frame)?;
    // What the renderer reads: the text itself, or with the rewrites the check asked for.
    let fixed = (!rewrites.is_empty()).then(|| check::rewritten(job.svg, &rewrites));
    let fixed_doc = match &fixed {
        Some(text) => Some(check::parse(text)?),
        None => None,
    };
    let doc = fixed_doc.as_ref().unwrap_or(&doc);
    let fonts = Fonts::new(job.library);
    let lost: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let note = |s: String| {
        if let Ok(mut l) = lost.lock() {
            l.push(s);
        }
    };
    let library = job.library;
    let resolvers = usvg::Resolvers {
        image_href: usvg::ImageHrefResolver {
            resolve_data: Box::new(|mime, _, _, _| {
                note(format!("a data URL ({mime}) is not read"));
                None
            }),
            resolve_string: Box::new(|href, _, _| match library.picture(href) {
                Some(p) => Some(usvg::ImageKind::PNG(p.png.clone())),
                None => {
                    note(format!("the picture {href} is not loaded"));
                    None
                }
            }),
        },
        font: &fonts,
    };
    let tree = usvg::Tree::from_xmltree(doc, &options(job.frame)?, &resolvers)
        .map_err(|e| Fault::new(format!("the SVG cannot be read: {e}")))?;
    drop(resolvers);
    // Without a viewBox the units are the frame's (`0 0 w h`). The parser would size such a
    // root by what it contains, and the fit would then blow a corner up to the whole frame.
    let size = if pre.view_box {
        tree.size()
    } else {
        usvg::Size::from_wh(job.frame.0 as f32, job.frame.1 as f32).unwrap_or_else(|| tree.size())
    };
    let fit = fit(size, job.frame, pre);
    cost::check(&tree, job, fit)?;
    if let Some(p) = fonts.take().into_iter().next() {
        return Err(Fault::new(p));
    }
    if let Some(p) = lost.lock().ok().and_then(|l| l.first().cloned()) {
        return Err(Fault::new(p));
    }
    let Out {
        size: (w, h),
        at,
        mut buf,
    } = match want {
        Want::Check => return Ok(Got::Checked),
        Want::Facts(at, visible) => {
            return Ok(Got::Facts(facts::of_tree(
                &tree,
                job.svg,
                at.pre_concat(fit),
                visible,
            )));
        }
        Want::Pixels(out) => out,
    };
    let size = tiny_skia::IntSize::from_wh(w, h)
        .ok_or_else(|| Fault::new(format!("cannot draw at {w}x{h} pixels")))?;
    buf.clear();
    buf.resize(w as usize * h as usize * 4, 0);
    let mut pixmap = tiny_skia::Pixmap::from_vec(buf, size)
        .ok_or_else(|| Fault::new(format!("cannot draw at {w}x{h} pixels")))?;
    let scale = at.unwrap_or_else(|| {
        tiny_skia::Transform::from_scale(
            w as f32 / job.frame.0 as f32,
            h as f32 / job.frame.1 as f32,
        )
    });
    resvg::render(&tree, scale.pre_concat(fit), &mut pixmap.as_mut());
    Ok(Got::Pixels(pixmap.take()))
}

/// Maps the drawing's size onto the frame as the root's `preserveAspectRatio` says (default:
/// fitted whole and centred). Without a viewBox the size is the frame and this is the identity.
pub(crate) fn fit(size: usvg::Size, frame: (u32, u32), pre: Pre) -> tiny_skia::Transform {
    use svgtypes::Align;
    let (fw, fh) = (frame.0 as f32, frame.1 as f32);
    let (vw, vh) = (size.width(), size.height());
    let (mut sx, mut sy) = (fw / vw, fh / vh);
    if pre.aspect.align != Align::None {
        let s = if pre.aspect.slice {
            sx.max(sy)
        } else {
            sx.min(sy)
        };
        sx = s;
        sy = s;
    }
    let (rw, rh) = (fw - vw * sx, fh - vh * sy);
    let (tx, ty) = match pre.aspect.align {
        Align::None | Align::XMinYMin => (0.0, 0.0),
        Align::XMidYMin => (rw / 2.0, 0.0),
        Align::XMaxYMin => (rw, 0.0),
        Align::XMinYMid => (0.0, rh / 2.0),
        Align::XMidYMid => (rw / 2.0, rh / 2.0),
        Align::XMaxYMid => (rw, rh / 2.0),
        Align::XMinYMax => (0.0, rh),
        Align::XMidYMax => (rw / 2.0, rh),
        Align::XMaxYMax => (rw, rh),
    };
    tiny_skia::Transform::from_row(sx, 0.0, 0.0, sy, tx, ty)
}

/// The width of one line of text as a drawing will lay it out: the same parser, the same fonts.
pub(crate) fn measure(
    library: &Library,
    text: &str,
    size: f64,
    weight: u16,
    font: Option<&str>,
) -> Result<f64, String> {
    if !(size.is_finite() && size > 0.0) {
        return Err(format!("a font size must be a positive number, not {size}"));
    }
    if text.trim().is_empty() {
        return Ok(0.0);
    }
    let family = font.unwrap_or(INTER);
    if !library.knows_family(family) {
        return Err(format!("the font {family} is not loaded"));
    }
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><text font-family="'{family}'" font-size="{size}" font-weight="{weight}">{escaped}</text></svg>"#
    );
    let fonts = Fonts::new(library);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        net::catch(|| {
            let resolvers = usvg::Resolvers {
                font: &fonts,
                ..usvg::Resolvers::default()
            };
            let opt = usvg::Options {
                font_family: INTER.into(),
                ..usvg::Options::default()
            };
            usvg::Tree::from_str(&svg, &opt, &resolvers).map(|tree| {
                let text = first_text(tree.root());
                let problem = text
                    .and_then(|t| cost::text_problem(library, t))
                    .map(|p| p.0);
                (
                    text.map_or(0.0, |t| f64::from(t.bounding_box().width())),
                    problem,
                )
            })
        })
    }));
    let (parsed, warnings) =
        outcome.map_err(|_| "the text could not be measured: the layout stopped".to_string())?;
    let (width, problem) = parsed.map_err(|e| format!("the text could not be measured: {e}"))?;
    if let Some(p) = problem {
        return Err(p);
    }
    if let Some(p) = fonts.take().into_iter().next() {
        return Err(p);
    }
    if let Some(w) = warnings.first() {
        return Err(format!("the text could not be measured: {w}"));
    }
    Ok(width)
}

fn first_text(g: &usvg::Group) -> Option<&usvg::Text> {
    g.children().iter().find_map(|n| match n {
        usvg::Node::Text(t) => Some(t.as_ref()),
        usvg::Node::Group(g) => first_text(g),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_on_the_drawing_thread_is_an_error() {
        let r: Result<(), String> = guarded(|| panic!("boom inside"));
        assert_eq!(r.unwrap_err(), "boom inside");
        let r: Result<u32, String> = guarded(|| 7);
        assert_eq!(r.unwrap(), 7);
    }
}
