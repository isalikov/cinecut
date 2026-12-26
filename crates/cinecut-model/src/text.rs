//! How text on screen looks: one type for titles, subtitles and their planned form, so both
//! take the same parameters and draw the same way. The model only; the drawing is
//! `cinecut_perception::text`.

use serde::{Deserialize, Serialize};

/// Accepted font heights (fraction of the frame height).
pub const TEXT_SIZE: (f64, f64) = (0.01, 0.5);

/// A ready-made look; every parameter given beside it wins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    /// Inter Bold with a dark outline, or on a box when `bg` is set.
    #[default]
    Classic,
    /// Inter Medium with a soft shadow: no box, no outline.
    Clean,
    /// Inter Medium on a compact translucent box with round corners.
    Boxed,
}

impl Preset {
    pub const NAMES: &str = "\"classic\", \"clean\" or \"boxed\"";

    pub fn parse(s: &str) -> Option<Preset> {
        Some(match s {
            "classic" => Preset::Classic,
            "clean" => Preset::Clean,
            "boxed" => Preset::Boxed,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Preset::Classic => "classic",
            Preset::Clean => "clean",
            Preset::Boxed => "boxed",
        }
    }

    fn is_classic(&self) -> bool {
        *self == Preset::Classic
    }

    /// Font height when no `size` is given.
    pub fn title_size(self) -> f64 {
        match self {
            Preset::Classic => 0.07,
            Preset::Clean | Preset::Boxed => 0.066,
        }
    }

    pub fn subtitle_size(self) -> f64 {
        match self {
            Preset::Classic => 0.055,
            Preset::Clean | Preset::Boxed => 0.044,
        }
    }

    /// The box when no `bg` is given.
    pub fn bg(self) -> Option<[u8; 4]> {
        (self == Preset::Boxed).then_some([0, 0, 0, 140])
    }
}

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

/// A soft black shadow of the letters. Lengths are fractions of the font height.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Shadow {
    /// Standard deviation of the blur.
    pub blur: f64,
    /// How far it lies below the letters.
    pub dy: f64,
    /// 0 (none) .. 1.
    pub opacity: f64,
}

impl Shadow {
    /// Readable on white, invisible on dark: fitted to the blurred captions it replaces (D44).
    pub const SOFT: Shadow = Shadow {
        blur: 0.12,
        dy: 0.04,
        opacity: 0.6,
    };
    pub const NONE: Shadow = Shadow {
        blur: 0.0,
        dy: 0.0,
        opacity: 0.0,
    };
}

/// The outline of a text without a box, unless told otherwise.
const CLASSIC_OUTLINE: f64 = 0.06;
const OUTLINE_COLOR: [u8; 4] = [0, 0, 0, 200];
const CLASSIC_PADDING: f64 = 0.25;
const BOXED_PADDING: f64 = 0.28;
const BOXED_RADIUS: f64 = 0.28;
/// Distance of `pos="top"|"bottom"` from the edge of the frame (fraction of its height).
pub const MARGIN: f64 = 0.08;

/// The optional parameters of a text style: only what was given is stored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TextLook {
    /// Fills in what the fields below leave open.
    #[serde(default, rename = "style", skip_serializing_if = "Preset::is_classic")]
    pub preset: Preset,
    /// Weight of the bundled font.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<Weight>,
    /// A font file instead of the bundled font.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<FontFile>,
    /// Outline width as a fraction of the font height (0: none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline: Option<f64>,
    /// RGBA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_color: Option<[u8; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Shadow>,
    /// Corner radius of the box as a fraction of the font height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    /// Space between the text and the edge of its box as a fraction of the font height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<f64>,
    /// Distance between lines, relative to the font's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_height: Option<f64>,
    /// Distance of `pos="top"|"bottom"` from the edge, as a fraction of the frame height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin: Option<f64>,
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
        self.look.weight.unwrap_or(match self.look.preset {
            Preset::Classic => Weight::Bold,
            Preset::Clean | Preset::Boxed => Weight::Medium,
        })
    }

    /// Outline width (fraction of the font height) and color, if there is one.
    pub fn outline(&self) -> Option<(f64, [u8; 4])> {
        let width = self
            .look
            .outline
            .unwrap_or(match (self.look.preset, self.bg) {
                (Preset::Classic, None) => CLASSIC_OUTLINE,
                _ => 0.0,
            });
        (width > 0.0).then(|| (width, self.look.outline_color.unwrap_or(OUTLINE_COLOR)))
    }

    pub fn shadow(&self) -> Option<Shadow> {
        let preset = (self.look.preset == Preset::Clean).then_some(Shadow::SOFT);
        self.look.shadow.or(preset).filter(|s| s.opacity > 0.0)
    }

    pub fn radius(&self) -> f64 {
        self.look.radius.unwrap_or(match self.look.preset {
            Preset::Boxed => BOXED_RADIUS,
            _ => 0.0,
        })
    }

    pub fn padding(&self) -> f64 {
        self.look.padding.unwrap_or(match self.look.preset {
            Preset::Boxed => BOXED_PADDING,
            _ => CLASSIC_PADDING,
        })
    }

    /// Whether this style could be written in 0.4.1 and earlier, when the image was cut at the text box:
    /// such text must keep every pixel.
    pub fn is_classic(&self) -> bool {
        self.look == TextLook::default()
    }

    /// What is out of range, if anything.
    pub fn invalid(&self) -> Option<String> {
        let l = &self.look;
        let shadow = l.shadow.unwrap_or(Shadow::NONE);
        [
            ("size", Some(self.size), TEXT_SIZE, "of the frame height"),
            ("outline", l.outline, (0.0, 0.2), "of the font height"),
            (
                "shadow blur",
                Some(shadow.blur),
                (0.0, 0.5),
                "of the font height",
            ),
            (
                "shadow dy",
                Some(shadow.dy),
                (-1.0, 1.0),
                "of the font height",
            ),
            ("shadow opacity", Some(shadow.opacity), (0.0, 1.0), ""),
            ("radius", l.radius, (0.0, 2.0), "of the font height"),
            ("padding", l.padding, (0.0, 2.0), "of the font height"),
            (
                "line_height",
                l.line_height,
                (0.5, 3.0),
                "of the font's own",
            ),
            ("margin", l.margin, (0.0, 0.45), "of the frame height"),
        ]
        .into_iter()
        .find_map(|(name, v, (lo, hi), of)| {
            let v = v.filter(|v| !(lo..=hi).contains(v))?;
            Some(
                format!("{name} {v} must be within {lo}..{hi} {of}")
                    .trim_end()
                    .into(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_range_values_are_named() {
        let with = |f: fn(&mut TextLook)| {
            let mut s = TextStyle::new(0.07, [255; 4], None);
            f(&mut s.look);
            s.invalid()
        };
        assert_eq!(with(|_| {}), None);
        assert_eq!(with(|l| l.shadow = Some(Shadow::SOFT)), None);
        for (name, got) in [
            ("outline", with(|l| l.outline = Some(0.3))),
            ("radius", with(|l| l.radius = Some(-1.0))),
            ("padding", with(|l| l.padding = Some(f64::NAN))),
            ("line_height", with(|l| l.line_height = Some(0.1))),
            ("margin", with(|l| l.margin = Some(0.5))),
            (
                "shadow blur",
                with(|l| {
                    l.shadow = Some(Shadow {
                        blur: 1.0,
                        ..Shadow::SOFT
                    })
                }),
            ),
        ] {
            assert!(
                got.as_ref().is_some_and(|m| m.starts_with(name)),
                "{name}: {got:?}"
            );
        }
        let size = TextStyle::new(0.9, [255; 4], None).invalid();
        assert_eq!(
            size.as_deref(),
            Some("size 0.9 must be within 0.01..0.5 of the frame height")
        );
    }
}
