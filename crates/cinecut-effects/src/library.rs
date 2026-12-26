//! The fonts and pictures drawings may use. Nothing else reaches the renderer: no system fonts,
//! no files, no URLs.

use crate::image;
use crate::limits;
use cinecut_lang::fx::{TextMeasure, font_ref, image_ref};
use cinecut_model::fx::{ImageFile, LutFile};
use cinecut_model::text::{FontFile, Weight};
use cinecut_perception::look::{Cube, parse_cube};
use resvg::usvg;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The family name of the bundled font.
pub(crate) const INTER: &str = "Inter";
const INTER_WEIGHTS: [(Weight, u16); 4] = [
    (Weight::Regular, 400),
    (Weight::Medium, 500),
    (Weight::Semibold, 600),
    (Weight::Bold, 700),
];

/// Fonts and pictures that drawings may use: the bundled Inter weights, plus files given as
/// bytes. Shared by the threads that draw.
pub struct Library {
    faces: Vec<Face>,
    pictures: HashMap<String, Picture>,
    /// `.cube` LUTs by fingerprint.
    cubes: HashMap<String, Cube>,
    widths: Mutex<HashMap<WidthKey, f64>>,
}

/// One face, bundled or from a file.
pub(crate) struct Face {
    pub data: FaceBytes,
    pub index: u32,
    /// Full name, for messages.
    pub name: String,
    /// `None`: Inter. Otherwise the reference templates insert.
    pub reference: Option<String>,
    /// The path of the file, for messages.
    pub path: Option<String>,
    /// Its own weight (`usWeightClass`).
    pub weight: u16,
    pub italic: bool,
    /// The range of its weight axis, if it is a variable font.
    pub weight_axis: Option<(f32, f32)>,
}

#[derive(Clone)]
pub(crate) enum FaceBytes {
    Bundled(&'static [u8]),
    File(Arc<Vec<u8>>),
}

impl AsRef<[u8]> for FaceBytes {
    fn as_ref(&self) -> &[u8] {
        match self {
            FaceBytes::Bundled(b) => b,
            FaceBytes::File(b) => b,
        }
    }
}

/// A picture, stored for fast decoding.
pub(crate) struct Picture {
    pub png: Arc<Vec<u8>>,
}

#[derive(PartialEq, Eq, Hash)]
struct WidthKey {
    text: String,
    size: u64,
    weight: u16,
    font: Option<String>,
}

/// Measured widths kept; the table starts again when it is full.
const WIDTHS: usize = 8_192;

impl Default for Library {
    fn default() -> Self {
        Library::new()
    }
}

impl std::fmt::Debug for Library {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Library")
            .field("faces", &self.faces.len())
            .field("pictures", &self.pictures.len())
            .field("luts", &self.cubes.len())
            .finish()
    }
}

impl Library {
    /// The bundled Inter in four weights, no files.
    pub fn new() -> Library {
        let faces = INTER_WEIGHTS
            .iter()
            .map(|&(w, weight)| {
                let (data, name) = cinecut_perception::text::bundled_font(w);
                Face {
                    data: FaceBytes::Bundled(data),
                    index: 0,
                    name: name.into(),
                    reference: None,
                    path: None,
                    weight,
                    italic: false,
                    weight_axis: None,
                }
            })
            .collect();
        Library {
            faces,
            pictures: HashMap::new(),
            cubes: HashMap::new(),
            widths: Mutex::new(HashMap::new()),
        }
    }

    /// Adds a face of a font file under the reference templates insert for it
    /// (`cinecut_lang::fx::font_ref`).
    pub fn add_font(&mut self, file: &FontFile, data: Vec<u8>) -> Result<(), String> {
        if data.len() > limits::FONT_BYTES {
            return Err(format!(
                "the font file {} has {} MB; at most {} MB are accepted",
                file.path,
                data.len() >> 20,
                limits::FONT_BYTES >> 20
            ));
        }
        let face = ttf_parser::Face::parse(&data, file.face)
            .map_err(|e| format!("{} is not a usable font: {e}", file.path))?;
        let weight = face.weight().to_number();
        let italic = face.is_italic() || face.is_oblique();
        let weight_axis = face
            .raw_face()
            .table(ttf_parser::Tag::from_bytes(b"fvar"))
            .and_then(weight_axis);
        let reference = font_ref(file);
        let face = Face {
            data: FaceBytes::File(Arc::new(data)),
            index: file.face,
            name: file.name.clone(),
            reference: Some(reference.clone()),
            path: Some(file.path.clone()),
            weight,
            italic,
            weight_axis,
        };
        match self
            .faces
            .iter()
            .position(|f| f.reference.as_deref() == Some(&reference))
        {
            Some(i) => self.faces[i] = face,
            None => self.faces.push(face),
        }
        self.clear_widths();
        Ok(())
    }

    /// Adds a PNG or JPEG picture under the reference templates insert for it
    /// (`cinecut_lang::fx::image_ref`).
    pub fn add_image(&mut self, file: &ImageFile, data: Vec<u8>) -> Result<(), String> {
        let png = image::prepare(&data).map_err(|e| format!("{}: {e}", file.path))?;
        self.pictures
            .insert(image_ref(file), Picture { png: Arc::new(png) });
        Ok(())
    }

    /// Adds a `.cube` LUT (its text), found by its fingerprint by `lut(…)` and by looks.
    pub fn add_lut(&mut self, file: &LutFile, text: &str) -> Result<(), String> {
        let cube = parse_cube(text).map_err(|e| format!("{}: {e}", file.path))?;
        self.cubes.insert(file.fingerprint.clone(), cube);
        Ok(())
    }

    pub(crate) fn cube(&self, fingerprint: &str) -> Option<&Cube> {
        self.cubes.get(fingerprint)
    }

    fn clear_widths(&self) {
        if let Ok(mut w) = self.widths.lock() {
            w.clear();
        }
    }

    pub(crate) fn picture(&self, reference: &str) -> Option<&Picture> {
        self.pictures.get(reference)
    }

    /// Whether `family` names a font of the library.
    pub(crate) fn knows_family(&self, family: &str) -> bool {
        family == INTER || self.file_face(family).is_some()
    }

    fn file_face(&self, reference: &str) -> Option<usize> {
        self.faces
            .iter()
            .position(|f| f.reference.as_deref() == Some(reference))
    }

    /// The fonts a drawing may name, for messages.
    pub(crate) fn family_list(&self) -> String {
        let mut list = vec!["Inter (weights 400, 500, 600, 700)".to_string()];
        for f in &self.faces {
            if let (Some(r), Some(p)) = (&f.reference, &f.path) {
                list.push(format!("\"{r}\" ({}, from {p})", f.name));
            }
        }
        list.join(", ")
    }

    /// The face that draws `font`, and what is wrong with the choice. A face is returned even
    /// then, so that the parser can go on and report everything.
    pub(crate) fn select(&self, font: &usvg::Font) -> (usize, Option<String>) {
        let family = match font.families().first() {
            Some(usvg::FontFamily::Named(n)) => n.clone(),
            Some(other) => {
                return (
                    0,
                    Some(format!(
                        "font-family {other} is a generic family; drawings name their font: {}",
                        self.family_list()
                    )),
                );
            }
            None => INTER.to_string(),
        };
        let weight = font.weight();
        let slanted = font.style() != usvg::FontStyle::Normal;
        let stretched = font.stretch() != usvg::FontStretch::Normal;
        if family == INTER {
            let nearest = (0..INTER_WEIGHTS.len())
                .min_by_key(|&i| INTER_WEIGHTS[i].1.abs_diff(weight))
                .unwrap_or(0);
            let problem = if INTER_WEIGHTS[nearest].1 != weight {
                Some(format!(
                    "Inter has the weights 400, 500, 600 and 700; font-weight {weight} is none \
                     of them"
                ))
            } else if slanted {
                Some("Inter is drawn upright only: font-style italic or oblique cannot be drawn; give an italic font file as a parameter".into())
            } else if stretched {
                Some("Inter has one width: font-stretch cannot be drawn".into())
            } else {
                None
            };
            return (nearest, problem);
        }
        let Some(i) = self.file_face(&family) else {
            return (
                0,
                Some(format!(
                    "font-family \"{family}\" is not a font of this drawing; the fonts are: {}",
                    self.family_list()
                )),
            );
        };
        let face = &self.faces[i];
        let weight_ok = weight == 400
            || weight == face.weight
            || face
                .weight_axis
                .is_some_and(|(lo, hi)| (lo..=hi).contains(&f32::from(weight)));
        let problem = if !weight_ok {
            Some(format!(
                "the font {} has the weight {}; font-weight {weight} cannot be drawn with it",
                face.name, face.weight
            ))
        } else if slanted && !face.italic {
            Some(format!(
                "the font {} is upright: font-style italic or oblique cannot be drawn with it",
                face.name
            ))
        } else if stretched {
            Some(format!(
                "font-stretch cannot be drawn with the font {}",
                face.name
            ))
        } else {
            None
        };
        (i, problem)
    }

    /// The characters of `text` that the face `face` has no glyph for, each once.
    pub(crate) fn missing_glyphs(&self, face: usize, text: &str) -> Vec<char> {
        let Some(f) = self.faces.get(face) else {
            return Vec::new();
        };
        let Ok(parsed) = ttf_parser::Face::parse(f.data.as_ref(), f.index) else {
            return Vec::new();
        };
        let mut missing: Vec<char> = Vec::new();
        for c in text.chars() {
            if c.is_whitespace() || c.is_control() || missing.contains(&c) {
                continue;
            }
            if parsed.glyph_index(c).is_none() {
                missing.push(c);
            }
        }
        missing
    }

    pub(crate) fn face_name(&self, face: usize) -> &str {
        self.faces.get(face).map_or(INTER, |f| f.name.as_str())
    }
}

/// The range of the `wght` axis in an `fvar` table: a header of 16 bytes, then axis records of
/// tag, minimum, default and maximum (16.16 fixed point), flags and name.
fn weight_axis(fvar: &[u8]) -> Option<(f32, f32)> {
    let u16_at = |i: usize| Some(u16::from_be_bytes([*fvar.get(i)?, *fvar.get(i + 1)?]));
    let fixed_at = |i: usize| {
        let b = fvar.get(i..i + 4)?;
        Some(i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f32 / 65_536.0)
    };
    let (offset, count, size) = (
        u16_at(4)? as usize,
        u16_at(8)? as usize,
        u16_at(10)? as usize,
    );
    (0..count).find_map(|i| {
        let at = offset + i * size;
        (fvar.get(at..at + 4)? == b"wght").then(|| Some((fixed_at(at + 4)?, fixed_at(at + 12)?)))?
    })
}

/// `"中" (U+4E2D), "😀" (U+1F600)`.
pub(crate) fn describe_chars(chars: &[char]) -> String {
    let shown: Vec<String> = chars
        .iter()
        .take(12)
        .map(|c| format!("\"{c}\" (U+{:04X})", u32::from(*c)))
        .collect();
    let more = if chars.len() > 12 {
        format!(" and {} more", chars.len() - 12)
    } else {
        String::new()
    };
    format!("{}{more}", shown.join(", "))
}

/// The font resolver of one parse: faces of the library only, problems recorded.
pub(crate) struct Fonts<'a> {
    pub lib: &'a Library,
    pub problems: Mutex<Vec<String>>,
}

impl<'a> Fonts<'a> {
    pub fn new(lib: &'a Library) -> Fonts<'a> {
        Fonts {
            lib,
            problems: Mutex::new(Vec::new()),
        }
    }

    fn note(&self, problem: String) {
        if let Ok(mut p) = self.problems.lock()
            && !p.contains(&problem)
        {
            p.push(problem);
        }
    }

    pub fn take(&self) -> Vec<String> {
        self.problems
            .lock()
            .map(|mut p| std::mem::take(&mut *p))
            .unwrap_or_default()
    }
}

impl usvg::FontResolver for Fonts<'_> {
    fn select_font(&self, font: &usvg::Font) -> Option<usvg::FontKey> {
        let (i, problem) = self.lib.select(font);
        if let Some(p) = problem {
            self.note(p);
        }
        Some(usvg::FontKey(i as u64))
    }

    fn select_fallback(
        &self,
        c: char,
        font: &usvg::Font,
        used: &[usvg::FontKey],
    ) -> Option<usvg::FontKey> {
        let name = used
            .first()
            .map_or(INTER, |k| self.lib.face_name(k.0 as usize));
        let _ = font;
        self.note(format!(
            "the font {name} has no glyph for {}",
            describe_chars(&[c])
        ));
        None
    }

    fn load(&self, key: usvg::FontKey) -> Option<usvg::FontData> {
        let face = self.lib.faces.get(key.0 as usize)?;
        Some(usvg::FontData::new(face.data.clone(), face.index))
    }
}

impl TextMeasure for Library {
    fn width(
        &self,
        text: &str,
        size: f64,
        weight: u16,
        font: Option<&FontFile>,
    ) -> Result<f64, String> {
        let key = WidthKey {
            text: text.to_string(),
            size: size.to_bits(),
            weight,
            font: font.map(font_ref),
        };
        if let (Some(file), Some(r)) = (font, &key.font)
            && self.file_face(r).is_none()
        {
            return Err(format!("the font {} is not loaded", file.path));
        }
        if let Ok(w) = self.widths.lock()
            && let Some(&v) = w.get(&key)
        {
            return Ok(v);
        }
        let v = crate::draw::measure(self, text, size, weight, key.font.as_deref())?;
        if let Ok(mut w) = self.widths.lock() {
            if w.len() >= WIDTHS {
                w.clear();
            }
            w.insert(key, v);
        }
        Ok(v)
    }
}
