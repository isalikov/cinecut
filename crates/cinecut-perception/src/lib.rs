//! cinecut-perception: pure-Rust perception building blocks.
//!
//! Frame and audio analysis algorithms (`video`, `audio`), labelled contact sheets and
//! waveforms (`sheet`, `audio::waveform`), a raster with a built-in font (`image`), and
//! JPEG/PNG/base64 encoding (`encode`), colour grading and `.cube` LUTs (`look`). Nothing here decodes media or spawns processes:
//! the media backend feeds decoded frames and samples in, which keeps these algorithms
//! deterministic and unit-testable.

pub mod audio;
pub mod beats;
pub mod encode;
pub mod image;
pub mod look;
pub mod sheet;
pub mod text;
pub mod video;

pub use audio::{AudioAnalysis, AudioAnalyzer, AudioParams};
pub use encode::Format;
pub use image::Image;
pub use sheet::{Tile, contact_sheet};
pub use text::{Align, PixelStyle, RgbaImage};
pub use video::{Shot, VideoAnalysis, VideoAnalyzer, VideoParams};

/// Flicks in one 100 ms loudness block.
pub(crate) const FLICKS_PER_BLOCK: i64 = cinecut_model::time::FLICKS / 10;
