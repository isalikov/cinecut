//! How text on screen looks: one type for titles, subtitles and their planned form, so both
//! take the same parameters and draw the same way. The model only; the drawing is
//! `cinecut_perception::text`.

use serde::{Deserialize, Serialize};

/// Accepted font heights (fraction of the frame height).
pub const TEXT_SIZE: (f64, f64) = (0.01, 0.5);

/// A weight of the bundled font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
    Bold,
}

impl Weight {
    pub const NAMES: &str = "\"regular\", \"medium\", \"semibold\" or \"bold\"";

    pub fn parse(s: &str) -> Option<Weight> {
        Some(match s {
            "regular" => Weight::Regular,
            "medium" => Weight::Medium,
            "semibold" => Weight::Semibold,
            "bold" => Weight::Bold,
            _ => return None,
        })
    }
}

/// Which face of a font collection to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaceChoice {
    /// Position in the file, from 0.
    Index(u32),
    /// Style name ("Medium") or full name ("Avenir Next Medium"), in any letter case.
    Name(String),
}

/// One face of a font file, as it was when it was chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontFile {
    /// Canonical path of the file.
    pub path: String,
    /// Content fingerprint when it was chosen (a changed file is a lint warning).
    pub fingerprint: String,
    /// Position of the face in a collection.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub face: u32,
    /// Full name of the face, for messages.
    pub name: String,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// The optional parameters of a text style: only what was given is stored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TextLook {
    /// Weight of the bundled font.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<Weight>,
    /// A font file instead of the bundled font.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<FontFile>,
}

/// The look of a title or of the subtitles, stored next to its other fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    /// Font height (ascender to descender) as a fraction of the frame height.
    pub size: f64,
    /// RGBA.
    pub color: [u8; 4],
    /// Box behind the text (RGBA).
    pub bg: Option<[u8; 4]>,
    #[serde(flatten)]
    pub look: TextLook,
}

impl TextStyle {
    pub fn new(size: f64, color: [u8; 4], bg: Option<[u8; 4]>) -> TextStyle {
        TextStyle {
            size,
            color,
            bg,
            look: TextLook::default(),
        }
    }

    /// The weight of the bundled font to draw with (when no font file is set).
    pub fn weight(&self) -> Weight {
        self.look.weight.unwrap_or(Weight::Bold)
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
