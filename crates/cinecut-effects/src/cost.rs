//! The second look, at what `usvg` resolved: geometry in the frame's pixels, fonts chosen for
//! each piece of text. Here the limits that need resolved sizes are enforced (filter regions,
//! blur radii, layers inside layers, pattern tiles, dashes, picture pixels), and every
//! character must have a glyph. Nothing is drawn yet.

use crate::draw::{Fault, Job};
use crate::library::{Library, describe_chars};
use crate::limits;
use resvg::tiny_skia::{PathSegment, Transform};
use resvg::usvg;
use usvg::filtra_types::Primitive;

struct Walk<'a> {
    job: Job<'a>,
    /// Drawing units to frame pixels.
    fit: Transform,
    frame_area: f64,
    max_radius: f64,
    work: f64,
    dashes: f64,
    image_pixels: u64,
    /// How far from the frame a shape that crosses it may reach (frame pixels).
    far: f64,
    /// Inside a pattern tile or a nested picture, whose units are not the drawing's.
    nested: usize,
}

/// Checks the parsed drawing against the limits and the fonts. `fit`: from the drawing's
/// units to the frame's pixels.
pub(crate) fn check(tree: &usvg::Tree, job: Job, fit: Transform) -> Result<(), Fault> {
    let (w, h) = (f64::from(job.frame.0), f64::from(job.frame.1));
    let mut walk = Walk {
        job,
        fit,
        frame_area: w * h,
        max_radius: w.max(h) * limits::RADIUS_OF_FRAME,
        work: 0.0,
        dashes: 0.0,
        image_pixels: 0,
        far: w * limits::FAR_FRAMES,
        nested: 0,
    };
    walk.group(tree.root(), 0)
}

impl Walk<'_> {
    /// The byte where the element with this id starts, if it has one.
    fn by_id(&self, id: &str) -> Option<usize> {
        if id.is_empty() {
            return None;
        }
        let svg = self.job.svg;
        svg.find(&format!("id=\"{id}\""))
            .or_else(|| svg.find(&format!("id='{id}'")))
    }

    fn fault(&self, id: &str, message: String) -> Fault {
        Fault {
            byte: self.by_id(id),
            message,
        }
    }

    fn group(&mut self, g: &usvg::Group, layers: usize) -> Result<(), Fault> {
        let layers = layers + usize::from(g.should_isolate());
        if layers > limits::LAYERS {
            return Err(self.fault(
                g.id(),
                format!(
                    "groups drawn apart (with opacity, a filter, a mask, a clip-path or a blend \
                     mode) are nested more than {} deep here; each holds a picture of the frame \
                     while it is drawn: put opacity on the shapes, or merge the groups",
                    limits::LAYERS
                ),
            ));
        }
        for f in g.filters() {
            self.filter(f, g, layers)?;
        }
        if let Some(c) = g.clip_path() {
            self.clip_path(c, layers + 1)?;
        }
        if let Some(m) = g.mask() {
            self.mask(m, layers + 1)?;
        }
        for node in g.children() {
            match node {
                usvg::Node::Group(g) => self.group(g, layers)?,
                usvg::Node::Path(p) => self.path(p, layers)?,
                usvg::Node::Image(i) => self.image(i, layers)?,
                usvg::Node::Text(t) => {
                    if let Some((message, piece)) = text_problem(self.job.library, t) {
                        let byte = text_byte(self.job.svg, t, piece);
                        return Err(Fault { byte, message });
                    }
                    self.not_far("text", t.id(), Some(t.abs_stroke_bounding_box()))?;
                    self.group(t.flattened(), layers)?;
                }
            }
        }
        Ok(())
    }

    fn clip_path(&mut self, c: &usvg::ClipPath, layers: usize) -> Result<(), Fault> {
        self.group(c.root(), layers)?;
        if let Some(inner) = c.clip_path() {
            self.clip_path(inner, layers + 1)?;
        }
        Ok(())
    }

    fn mask(&mut self, m: &usvg::Mask, layers: usize) -> Result<(), Fault> {
        self.group(m.root(), layers)?;
        if let Some(inner) = m.mask() {
            self.mask(inner, layers + 1)?;
        }
        Ok(())
    }

    fn filter(
        &mut self,
        f: &usvg::filter::Filter,
        g: &usvg::Group,
        layers: usize,
    ) -> Result<(), Fault> {
        let ts = self.fit.pre_concat(g.abs_transform());
        let (fw, fh) = (f64::from(self.job.frame.0), f64::from(self.job.frame.1));
        let area = f
            .rect()
            .transform(ts)
            .map(|r| {
                // The renderer clips filter regions to five frames' width and height around it.
                let l = f64::from(r.left()).max(-2.0 * fw);
                let t = f64::from(r.top()).max(-2.0 * fh);
                let rr = f64::from(r.right()).min(3.0 * fw);
                let b = f64::from(r.bottom()).min(3.0 * fh);
                (rr - l).max(0.0) * (b - t).max(0.0)
            })
            .unwrap_or(0.0);
        let frames = area / self.frame_area;
        if frames > limits::FILTER_REGION_FRAMES {
            return Err(self.fault(
                f.id(),
                format!(
                    "the region of filter #{} covers {frames:.1} frames; at most {} are filtered: \
                     give the filter x, y, width and height that hold just what it changes",
                    f.id(),
                    limits::FILTER_REGION_FRAMES
                ),
            ));
        }
        let nodes = f.nodes();
        if nodes.len() > limits::FILTER_PRIMITIVES {
            return Err(self.fault(
                f.id(),
                format!(
                    "filter #{} has {} primitives; at most {} are applied",
                    f.id(),
                    nodes.len(),
                    limits::FILTER_PRIMITIVES
                ),
            ));
        }
        self.work += frames * nodes.len() as f64;
        if self.work > limits::FILTER_WORK_FRAMES {
            return Err(self.fault(
                f.id(),
                format!(
                    "the filters of this drawing would process {:.0} frames of pixels for each \
                     frame (every primitive over its region); at most {} are processed: use fewer \
                     primitives or smaller filter regions",
                    self.work.ceil(),
                    limits::FILTER_WORK_FRAMES
                ),
            ));
        }
        let (sx, sy) = ts.get_scale();
        let (sx, sy) = (f64::from(sx), f64::from(sy));
        let max_radius = self.max_radius;
        let by_id = self.by_id(f.id());
        let radius = |what: &str, x: f32, y: f32| -> Result<(), Fault> {
            let r = (f64::from(x) * sx).max(f64::from(y) * sy);
            if r > max_radius {
                return Err(Fault {
                    byte: by_id,
                    message: format!(
                        "{what} of filter #{} is {r:.0} pixels of the frame; at most {max_radius:.0} \
                         (a quarter of the frame's larger side)",
                        f.id(),
                    ),
                });
            }
            Ok(())
        };
        for node in nodes {
            match &node.primitive {
                Primitive::GaussianBlur(b) => {
                    radius("the blur (stdDeviation)", b.std_dev_x, b.std_dev_y)?
                }
                Primitive::DropShadow(d) => {
                    radius("the shadow's blur (stdDeviation)", d.std_dev_x, d.std_dev_y)?
                }
                Primitive::Morphology(m) => {
                    radius("the morphology radius", m.radius_x, m.radius_y)?
                }
                Primitive::ConvolveMatrix(c) => {
                    if c.order_x > limits::CONVOLVE_ORDER || c.order_y > limits::CONVOLVE_ORDER {
                        return Err(self.fault(
                            f.id(),
                            format!(
                                "feConvolveMatrix of filter #{} has the order {}x{}; at most {}x{}",
                                f.id(),
                                c.order_x,
                                c.order_y,
                                limits::CONVOLVE_ORDER,
                                limits::CONVOLVE_ORDER
                            ),
                        ));
                    }
                }
                Primitive::Turbulence(t) => {
                    if t.num_octaves > limits::OCTAVES {
                        return Err(self.fault(
                            f.id(),
                            format!(
                                "feTurbulence of filter #{} has {} octaves; at most {} (more add \
                                 nothing visible)",
                                f.id(),
                                t.num_octaves,
                                limits::OCTAVES
                            ),
                        ));
                    }
                }
                Primitive::Image(root) => self.group(root, layers + 1)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn path(&mut self, p: &usvg::Path, layers: usize) -> Result<(), Fault> {
        let bounds = p.abs_stroke_bounding_box().or(p.abs_bounding_box());
        self.not_far("shape", p.id(), bounds)?;
        if let Some(s) = p.stroke()
            && s.dasharray().is_some()
            && s.linecap() != usvg::LineCap::Butt
            && without_length(p.data())
        {
            return Err(self.fault(
                p.id(),
                "a dashed stroke with round or square caps on a path of length 0: the renderer \
                 cannot dash it and would leave its caps out; draw it without dashes while its \
                 length is 0, or with butt caps"
                    .into(),
            ));
        }
        let paints = [p.fill().map(|f| f.paint()), p.stroke().map(|s| s.paint())];
        for paint in paints.into_iter().flatten() {
            if let usvg::Paint::Pattern(pattern) = paint {
                self.pattern(pattern, p, layers)?;
            }
        }
        if let Some(dashes) = p.stroke().and_then(|s| s.dasharray()) {
            let period: f64 = dashes.iter().map(|&d| f64::from(d)).sum();
            if period > 0.0 {
                self.dashes += length(p.data()) / period * dashes.len() as f64;
                if self.dashes > limits::DASHES {
                    return Err(self.fault(
                        p.id(),
                        format!(
                            "the dashed strokes of this drawing have {:.0} dashes; at most {:.0} \
                             are drawn: make the dashes longer",
                            self.dashes,
                            limits::DASHES
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// A shape, text or picture (`what`) that crosses the frame and reaches farther than
    /// [`limits::FAR_FRAMES`] frame widths from it (`bounds` in the drawing's units). One wholly
    /// beyond is never drawn.
    fn not_far(&self, what: &str, id: &str, bounds: Option<usvg::Rect>) -> Result<(), Fault> {
        let Some(r) = bounds.and_then(|b| b.transform(self.fit)) else {
            return Ok(());
        };
        if self.nested > 0 {
            return Ok(());
        }
        let far = self.far;
        let (l, t, rr, b) = (
            f64::from(r.left()),
            f64::from(r.top()),
            f64::from(r.right()),
            f64::from(r.bottom()),
        );
        let crosses = l < far && rr > -far && t < far && b > -far;
        let reach = l.abs().max(t.abs()).max(rr.abs()).max(b.abs());
        if crosses && reach > far {
            let named = if id.is_empty() {
                format!("a {what}")
            } else {
                format!("the {what} #{id}")
            };
            let widths = reach / f64::from(self.job.frame.0);
            return Err(self.fault(
                id,
                format!(
                    "{named} crosses the frame and reaches {widths:.0} frame widths from it; the \
                     renderer draws at most {:.0} frame widths away: keep its coordinates closer",
                    limits::FAR_FRAMES
                ),
            ));
        }
        Ok(())
    }

    fn pattern(
        &mut self,
        pattern: &usvg::Pattern,
        p: &usvg::Path,
        layers: usize,
    ) -> Result<(), Fault> {
        let ts = self
            .fit
            .pre_concat(p.abs_transform())
            .pre_concat(pattern.transform());
        let (sx, sy) = ts.get_scale();
        let r = pattern.rect();
        let (w, h) = (f64::from(r.width() * sx), f64::from(r.height() * sy));
        if w.round() < 1.0 || h.round() < 1.0 {
            return Err(self.fault(
                pattern.id(),
                format!(
                    "the tile of pattern #{} is {w:.2}x{h:.2} pixels of the frame and would draw \
                     nothing; make it at least one pixel",
                    pattern.id()
                ),
            ));
        }
        let frames = w * h / self.frame_area;
        if frames > limits::PATTERN_TILE_FRAMES {
            return Err(self.fault(
                pattern.id(),
                format!(
                    "the tile of pattern #{} is {w:.0}x{h:.0} pixels ({frames:.1} frames); at most \
                     {} frames",
                    pattern.id(),
                    limits::PATTERN_TILE_FRAMES
                ),
            ));
        }
        self.nested += 1;
        let inside = self.group(pattern.root(), layers + 1);
        self.nested -= 1;
        inside
    }

    fn image(&mut self, i: &usvg::Image, layers: usize) -> Result<(), Fault> {
        self.not_far("picture", i.id(), Some(i.abs_bounding_box()))?;
        match i.kind() {
            usvg::ImageKind::PNG(data) => {
                let size = crate::image::image_size(data).unwrap_or((0, 0));
                self.image_pixels += u64::from(size.0) * u64::from(size.1);
                if self.image_pixels > limits::DRAWING_IMAGE_PIXELS {
                    return Err(self.fault(
                        i.id(),
                        format!(
                            "the pictures of this drawing have {:.1} million pixels; each is \
                             decoded for every frame, and at most {:.1} million are shown: use \
                             smaller pictures",
                            self.image_pixels as f64 / 1e6,
                            limits::DRAWING_IMAGE_PIXELS as f64 / 1e6
                        ),
                    ));
                }
            }
            usvg::ImageKind::SVG(tree) => {
                self.nested += 1;
                let inside = self.group(tree.root(), layers + 1);
                self.nested -= 1;
                inside?;
            }
            _ => {}
        }
        Ok(())
    }
}

/// Whether every subpath of `path` stays on its first point (a path of length 0).
fn without_length(path: &resvg::tiny_skia::Path) -> bool {
    let mut start = None;
    path.segments().all(|seg| {
        let points: &[resvg::tiny_skia::Point] = match &seg {
            PathSegment::MoveTo(p) => {
                start = Some(*p);
                return true;
            }
            PathSegment::LineTo(p) => &[*p],
            PathSegment::QuadTo(a, p) => &[*a, *p],
            PathSegment::CubicTo(a, b, p) => &[*a, *b, *p],
            PathSegment::Close => return true,
        };
        points.iter().all(|p| Some(*p) == start)
    })
}

/// A length that is at least the path's: lines exactly, curves by their control polygon.
fn length(path: &resvg::tiny_skia::Path) -> f64 {
    let mut total = 0.0;
    let (mut x, mut y, mut sx, mut sy) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let mut go = |px: f32, py: f32, x: &mut f64, y: &mut f64| {
        let (px, py) = (f64::from(px), f64::from(py));
        total += (px - *x).hypot(py - *y);
        *x = px;
        *y = py;
    };
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                (x, y) = (f64::from(p.x), f64::from(p.y));
                (sx, sy) = (x, y);
            }
            PathSegment::LineTo(p) => go(p.x, p.y, &mut x, &mut y),
            PathSegment::QuadTo(a, p) => {
                go(a.x, a.y, &mut x, &mut y);
                go(p.x, p.y, &mut x, &mut y);
            }
            PathSegment::CubicTo(a, b, p) => {
                go(a.x, a.y, &mut x, &mut y);
                go(b.x, b.y, &mut x, &mut y);
                go(p.x, p.y, &mut x, &mut y);
            }
            PathSegment::Close => go(sx as f32, sy as f32, &mut x, &mut y),
        }
    }
    total
}

/// What is wrong with the fonts of a text: a font that cannot draw it as asked, or characters
/// it has no glyph for.
/// The byte of the SVG text where a text is: its id, or `piece` (by default the start of its
/// characters) after a `>`, or anywhere. `None` when it cannot be found, e.g. when it was written
/// with entities.
pub(crate) fn text_byte(svg: &str, t: &usvg::Text, piece: Option<String>) -> Option<usize> {
    let id = t.id();
    if !id.is_empty()
        && let Some(b) = svg
            .find(&format!("id=\"{id}\""))
            .or_else(|| svg.find(&format!("id='{id}'")))
    {
        return Some(b);
    }
    let piece = piece.or_else(|| {
        let first = t
            .chunks()
            .iter()
            .map(|c| c.text().trim())
            .find(|s| !s.is_empty())?;
        Some(first.chars().take(24).collect())
    });
    let piece = piece.filter(|p| !p.is_empty() && !p.contains(['&', '<', '>']))?;
    svg.find(&format!(">{piece}"))
        .map(|b| b + 1)
        .or_else(|| svg.find(&piece))
}

pub(crate) fn text_problem(lib: &Library, t: &usvg::Text) -> Option<(String, Option<String>)> {
    for chunk in t.chunks() {
        let text = chunk.text();
        for span in chunk.spans() {
            let piece = text.get(span.start()..span.end()).unwrap_or("");
            let shown: String = piece.trim().chars().take(30).collect();
            // The start of the piece, to find it in the SVG.
            let find: String = piece.trim().chars().take(24).collect();
            let find = (!find.is_empty()).then_some(find);
            let (face, problem) = lib.select(span.font());
            if let Some(p) = problem {
                return Some((format!("{p} (text \"{shown}\")"), find));
            }
            let missing = lib.missing_glyphs(face, piece);
            if !missing.is_empty() {
                return Some((
                    format!(
                        "the font {} has no glyph for {} (text \"{shown}\"): give a font that \
                         has them as a parameter, e.g. font(\"x.ttf\"), or leave them out",
                        lib.face_name(face),
                        describe_chars(&missing)
                    ),
                    find,
                ));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use resvg::tiny_skia::PathBuilder;

    #[test]
    fn path_length_bounds_curves_by_their_control_points() {
        let mut b = PathBuilder::new();
        b.move_to(0.0, 0.0);
        b.line_to(3.0, 4.0);
        b.close();
        let p = b.finish().unwrap();
        assert!((length(&p) - 10.0).abs() < 1e-9);
        let mut b = PathBuilder::new();
        b.move_to(0.0, 0.0);
        b.quad_to(5.0, 0.0, 10.0, 0.0);
        assert!((length(&b.finish().unwrap()) - 10.0).abs() < 1e-9);
    }
}
