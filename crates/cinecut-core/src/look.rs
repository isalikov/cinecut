//! Colour grading of pictures: a grade (white balance, exposure, contrast, saturation) and
//! an optional `.cube` LUT, on a clip or on the whole frame. The model only; the arithmetic is
//! in `cinecut-perception::look`, applied by renders in SDR BT.709 after the conversions of
//! the source (see `plan::SourcePicture`).

use serde::{Deserialize, Serialize};

/// A grade and/or a LUT for a picture.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Look {
    #[serde(default, skip_serializing_if = "Grade::is_neutral")]
    pub grade: Grade,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lut: Option<Lut>,
}

impl Look {
    pub fn is_neutral(&self) -> bool {
        self.grade.is_neutral() && self.lut.is_none()
    }

    /// `None` for a neutral look, so projects without grading keep their files and content ids.
    pub fn non_neutral(self) -> Option<Look> {
        (!self.is_neutral()).then_some(self)
    }

    /// A stable key of what the look does (grade values, LUT content and mix).
    pub fn key(&self) -> String {
        let g = &self.grade;
        format!(
            "e{}c{}s{}t{}n{}|{}",
            g.exposure,
            g.contrast,
            g.saturation,
            g.temp,
            g.tint,
            self.lut
                .as_ref()
                .map(|l| format!("{}@{}", l.fingerprint, l.mix))
                .unwrap_or_default()
        )
    }
}

/// Grade controls; the neutral grade changes nothing. Applied in this order: white balance
/// (`temp`, `tint`) and exposure on linear light, then contrast and saturation on the
/// BT.709-encoded values.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Grade {
    /// Stops: linear light times 2^exposure.
    #[serde(default)]
    pub exposure: f64,
    /// Around mid grey (the encoded value of 18 % grey): 1 unchanged, 0 flat.
    #[serde(default = "one")]
    pub contrast: f64,
    /// Around each pixel's luma: 1 unchanged, 0 grey.
    #[serde(default = "one")]
    pub saturation: f64,
    /// Warmth, -1 (bluer) .. 1 (more orange).
    #[serde(default)]
    pub temp: f64,
    /// -1 (greener) .. 1 (more magenta).
    #[serde(default)]
    pub tint: f64,
}

fn one() -> f64 {
    1.0
}

impl Default for Grade {
    fn default() -> Self {
        Grade {
            exposure: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            temp: 0.0,
            tint: 0.0,
        }
    }
}

impl Grade {
    pub fn is_neutral(&self) -> bool {
        *self == Grade::default()
    }

    /// The first value outside its range, as `(name, value, range)`.
    pub fn invalid(&self) -> Option<(&'static str, f64, &'static str)> {
        [
            ("exposure", self.exposure, -5.0, 5.0, "-5..5 stops"),
            ("contrast", self.contrast, 0.0, 4.0, "0..4"),
            ("saturation", self.saturation, 0.0, 4.0, "0..4"),
            ("temp", self.temp, -1.0, 1.0, "-1..1"),
            ("tint", self.tint, -1.0, 1.0, "-1..1"),
        ]
        .into_iter()
        .find(|&(_, v, lo, hi, _)| !(lo..=hi).contains(&v))
        .map(|(n, v, _, _, r)| (n, v, r))
    }
}

/// A `.cube` LUT file, blended with the graded picture by `mix` (1 = the LUT's result).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lut {
    /// Canonical path of the file.
    pub path: String,
    /// Content fingerprint when it was chosen (a changed file is a lint error).
    pub fingerprint: String,
    #[serde(default = "one")]
    pub mix: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_looks_are_not_stored() {
        assert!(Look::default().non_neutral().is_none());
        let g = Grade {
            saturation: 1.2,
            ..Grade::default()
        };
        let look = Look {
            grade: g,
            lut: None,
        };
        let json = serde_json::to_string(&look).unwrap();
        assert_eq!(
            json,
            r#"{"grade":{"exposure":0.0,"contrast":1.0,"saturation":1.2,"temp":0.0,"tint":0.0}}"#
        );
        assert_eq!(
            serde_json::from_str::<Look>(r#"{"grade":{"saturation":1.2}}"#).unwrap(),
            look
        );
        assert_eq!(
            Grade { temp: 2.0, ..g }.invalid().map(|x| x.0),
            Some("temp")
        );
        assert!(g.invalid().is_none());
    }
}
