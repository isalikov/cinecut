//! Fonts of titles and subtitles: the bundled one, or a face read from a font file. A font
//! that cannot be read is an error, never replaced by another.

use cinecut_model::text::{FaceChoice, TextStyle};
use cinecut_perception::text::Font;
use std::collections::BTreeMap;
use std::path::Path;

/// Largest font file read by `font="…"` (system collections reach tens of megabytes).
pub const MAX_FONT_FILE: u64 = 64 << 20;

/// Read a face of a font file.
pub fn read(path: &Path, face: Option<&FaceChoice>) -> Result<Font, String> {
    let shown = path.display();
    let err = |e: std::io::Error| format!("cannot read font '{shown}': {e}");
    if std::fs::metadata(path).map_err(err)?.len() > MAX_FONT_FILE {
        return Err(format!(
            "font '{shown}' is larger than {MAX_FONT_FILE} bytes"
        ));
    }
    let data = std::fs::read(path).map_err(err)?;
    Font::parse(data, face).map_err(|e| format!("font '{shown}': {e}"))
}

/// Fonts opened so far, so many cues of one style read their file once.
#[derive(Default)]
pub struct Fonts {
    open: BTreeMap<String, Font>,
}

impl Fonts {
    /// The font a style draws with.
    pub fn get(&mut self, style: &TextStyle) -> Result<&Font, String> {
        use std::collections::btree_map::Entry;
        let key = match &style.look.font {
            Some(f) => format!("{}#{}", f.path, f.face),
            None => format!("{:?}", style.weight()),
        };
        Ok(match self.open.entry(key) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(match &style.look.font {
                Some(f) => read(Path::new(&f.path), Some(&FaceChoice::Index(f.face)))?,
                None => Font::bundled(style.weight()),
            }),
        })
    }
}
