//! What one drawing may cost. Chosen from measurements (docs/DECISIONS.md D46) so that ordinary
//! drawings never meet them and that no frame needs more than a bounded time and memory. Sizes
//! in pixels are pixels of the project's frame, so a drawing that passes in a preview passes in
//! the export. Every message that names a limit gives its value.

/// Bytes of SVG text in one frame of a drawing.
pub const SVG_BYTES: usize = 1 << 20;
/// XML nodes (elements, texts, comments) the parser builds.
pub const XML_NODES: usize = 60_000;
/// Elements after `<use>`, markers, patterns, masks and clip paths are expanded.
pub const ELEMENTS: usize = 20_000;
/// Elements inside each other, counting what `<use>` and references expand to. The renderer
/// recurses once per level; this keeps its stack far from the end.
pub const DEPTH: usize = 64;
/// Groups drawn apart into a layer of their own (opacity, filter, mask, clip-path, blending),
/// inside each other. Each holds a picture of up to the frame's size while it is drawn.
pub const LAYERS: usize = 8;
/// Characters in one `<text>`: laying text out takes time that grows faster than its length.
pub const TEXT_CHARS: usize = 2_000;
/// Characters in all texts of a drawing, counting repeats through `<use>`.
pub const ALL_TEXT_CHARS: usize = 20_000;
/// Area of a filter region, in frames.
pub const FILTER_REGION_FRAMES: f64 = 4.0;
/// Primitives in one filter.
pub const FILTER_PRIMITIVES: usize = 16;
/// Filter work of a drawing: the sum over all filter primitives of their region, in frames.
pub const FILTER_WORK_FRAMES: f64 = 16.0;
/// Blur and shadow radius (`stdDeviation`) and morphology radius, as a fraction of the frame's
/// larger side.
pub const RADIUS_OF_FRAME: f64 = 0.25;
/// Rows or columns of an `feConvolveMatrix` kernel.
pub const CONVOLVE_ORDER: u32 = 9;
/// Octaves of `feTurbulence`.
pub const OCTAVES: i32 = 10;
/// Dashes of all dashed strokes of a drawing.
pub const DASHES: f64 = 200_000.0;
/// Area of one tile of a pattern, in frames.
pub const PATTERN_TILE_FRAMES: f64 = 4.0;
/// Pixels of a picture given to drawings (4096 x 4096).
pub const IMAGE_PIXELS: u64 = 16_777_216;
/// Width or height of a picture.
pub const IMAGE_SIDE: u32 = 16_384;
/// Pixels of all pictures a drawing shows; each is decoded again for every frame.
pub const DRAWING_IMAGE_PIXELS: u64 = 33_554_432;
/// Width or height of the frame and of a canvas.
pub const CANVAS_SIDE: u32 = 8_192;
/// How far a shape that crosses the frame may reach, in frame widths: the renderer's fixed-point
/// arithmetic overflows somewhere past 10^9 pixels of the picture it draws.
pub const FAR_FRAMES: f64 = 1_000.0;
/// Bytes of a font file.
pub const FONT_BYTES: usize = 64 << 20;
