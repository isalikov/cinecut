//! How text on screen looks: one type for titles, subtitles and their planned form, so both
//! take the same parameters and draw the same way. The model only; the drawing is
//! `cinecut_perception::text`.

use serde::{Deserialize, Serialize};

/// Accepted font heights (fraction of the frame height).
pub const TEXT_SIZE: (f64, f64) = (0.01, 0.5);

/// The look of a title or of the subtitles, stored next to its other fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    /// Font height (ascender to descender) as a fraction of the frame height.
    pub size: f64,
    /// RGBA.
    pub color: [u8; 4],
    /// Box behind the text (RGBA).
    pub bg: Option<[u8; 4]>,
}

impl TextStyle {
    pub fn new(size: f64, color: [u8; 4], bg: Option<[u8; 4]>) -> TextStyle {
        TextStyle { size, color, bg }
    }

    /// What is out of range, if anything.
    pub fn invalid(&self) -> Option<String> {
        let (lo, hi) = TEXT_SIZE;
        (!(lo..=hi).contains(&self.size)).then(|| {
            format!(
                "size {} must be within {lo}..{hi} of the frame height",
                self.size
            )
        })
    }
}
