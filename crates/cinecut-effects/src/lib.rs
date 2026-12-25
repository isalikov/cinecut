//! cinecut-effects: the pixels of effects and drawings.
//!
//! `cinecut_lang::fx` says what a frame of an effect is made of: layers, and for a drawing the
//! SVG text of that frame. This crate turns it into pixels. Drawings are drawn by `resvg`, but
//! only after Cinecut has checked the document itself (`check.rs`): an SVG renderer skips what
//! it does not understand, and a picture that silently lacks something its author wrote is worse
//! than an error. Limits (`limits`) keep every frame within a bounded time and memory, whatever
//! the text; what `resvg` still reports while it works is an error too (`net.rs`).
//!
//! [`Composer`] puts the frames of a clip with effects together: the clip's picture (footage
//! planes, or a drawn source), each effect over the result of the one before, and back to
//! planes (`yuv`), with the samples no layer touched copied as they came.
//!
//! Pure: no files and no processes. Fonts, pictures and LUTs come in as bytes ([`Library`]).
//!
//! Pixels: every buffer here is RGBA, 8 bits, premultiplied alpha, rows without padding, the
//! colour values taken as encoded BT.709 like the rest of Cinecut's frames. Planes in and out
//! are Y'CbCr 4:2:0, BT.709 limited range, with straight alpha.

mod check;
mod compose;
mod cost;
mod css;
mod draw;
mod facts;
mod image;
mod library;
pub mod limits;
mod look;
mod names;
mod net;
mod paint;
pub mod yuv;

pub use compose::{Composer, FrameError, Picture};
pub use facts::{
    Facts, MAX_SAMPLES, Part, SAMPLES_PER_SECOND, Shows, TEXT_CHARS, TextBox, sample_frames,
};
pub use image::image_size;
pub use library::Library;
pub use paint::{Canvas, Painter, check, check_drawing, draw};
pub use yuv::{Planes, Rect};

/// Part of every cache key of a picture this crate makes. Raise it when pixels change.
pub const RENDERER_VERSION: u32 = 1;
