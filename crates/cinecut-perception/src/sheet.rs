//! Labelled contact sheets: a header line plus a grid of frames, each with a caption strip
//! carrying its tile number, source or clip id and exact time.

use crate::image::{ACCENT, BG, DIM, Image, PANEL, Rgb, TEXT, fit_text};

#[derive(Debug, Clone)]
pub struct Tile {
    pub image: Image,
    /// Primary caption, e.g. `#3 city 00:12.400`.
    pub label: String,
    /// Optional second caption line, e.g. `shot 2` or `intro@00:12.900`.
    pub sub: Option<String>,
    /// Accent color for the caption (highlights cut points, warnings).
    pub accent: Option<Rgb>,
}

const MARGIN: u32 = 8;
const GAP: u32 = 6;
const SCALE: u32 = 2;
const LINE: u32 = 7 * SCALE + 6;

/// Compose tiles into one sheet with `cols` columns. All tiles are fitted into the size of
/// the first tile (they normally share it).
pub fn contact_sheet(title: &str, tiles: &[Tile], cols: usize) -> Image {
    let cols = cols.clamp(1, tiles.len().max(1)) as u32;
    let rows = (tiles.len() as u32).div_ceil(cols).max(1);
    let (tw, th) = tiles
        .first()
        .map(|t| (t.image.w, t.image.h))
        .unwrap_or((160, 90));
    let has_sub = tiles.iter().any(|t| t.sub.is_some());
    let caption_h = LINE * if has_sub { 2 } else { 1 };
    let cell_w = tw;
    let cell_h = th + caption_h;
    let header_h = LINE + 6;
    let w = MARGIN * 2 + cols * cell_w + (cols - 1) * GAP;
    let h = MARGIN * 2 + header_h + rows * cell_h + (rows - 1) * GAP;
    let mut img = Image::new(w, h, BG);
    img.text(
        MARGIN as i64,
        MARGIN as i64 + 3,
        &fit_text(title, SCALE, w - 2 * MARGIN),
        SCALE,
        TEXT,
    );
    for (i, t) in tiles.iter().enumerate() {
        let c = i as u32 % cols;
        let r = i as u32 / cols;
        let x = (MARGIN + c * (cell_w + GAP)) as i64;
        let y = (MARGIN + header_h + r * (cell_h + GAP)) as i64;
        if t.image.w == tw && t.image.h == th {
            img.blit(&t.image, x, y);
        } else {
            img.blit(&t.image.resize(tw, th), x, y);
        }
        img.fill_rect(x, y + th as i64, cell_w as i64, caption_h as i64, PANEL);
        let color = t.accent.unwrap_or(ACCENT);
        img.text(
            x + 4,
            y + th as i64 + 3,
            &fit_text(&t.label, SCALE, cell_w - 8),
            SCALE,
            color,
        );
        if let Some(sub) = &t.sub {
            img.text(
                x + 4,
                y + (th + LINE) as i64 + 3,
                &fit_text(sub, SCALE, cell_w - 8),
                SCALE,
                DIM,
            );
        }
    }
    img
}

/// Columns that keep a sheet roughly 16:10 and at most `max_w` pixels wide.
pub fn auto_cols(n: usize, tile_w: u32, tile_h: u32, max_w: u32) -> usize {
    if n <= 1 {
        return 1;
    }
    let max_cols = ((max_w.saturating_sub(2 * MARGIN) + GAP) / (tile_w + GAP)).max(1) as usize;
    let cell_h = (tile_h + LINE * 2) as f64;
    let mut best = 1;
    let mut best_err = f64::MAX;
    for cols in 1..=max_cols.min(n) {
        let rows = n.div_ceil(cols);
        let aspect = (cols as f64 * tile_w as f64) / (rows as f64 * cell_h);
        let err = (aspect - 1.6).abs() + (rows * cols - n) as f64 * 0.05;
        if err < best_err {
            best_err = err;
            best = cols;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheet_dimensions_and_labels() {
        let tiles: Vec<Tile> = (0..5)
            .map(|i| Tile {
                image: Image::new(160, 90, [i * 40, 0, 0]),
                label: format!("#{i} a 00:0{i}.000"),
                sub: None,
                accent: None,
            })
            .collect();
        let s = contact_sheet("a.mp4 00:00-00:05", &tiles, 3);
        assert_eq!(s.w, 8 * 2 + 3 * 160 + 2 * 6);
        assert_eq!(s.h, 8 * 2 + (14 + 6 + 6) + 2 * (90 + 20) + 6);
        // Tile 4 (row 1, col 1) shows its frame color.
        let x = 8 + 166 + 10;
        let y = 8 + 26 + 116 + 10;
        assert_eq!(s.get(x, y), [160, 0, 0]);
    }

    #[test]
    fn auto_cols_is_reasonable() {
        assert_eq!(auto_cols(1, 320, 180, 1600), 1);
        let c = auto_cols(12, 320, 180, 1600);
        assert!((3..=4).contains(&c), "{c}");
        assert!(auto_cols(48, 160, 90, 1600) <= 9);
    }
}
