//! Looks on canvases: a grade and a LUT baked into one cube of `BAKE_SIZE`³ points, applied with
//! tetrahedral interpolation in integers. Footage gets the same cube from FFmpeg's `lut3d`
//! (`perception::look::bake`, `interp=tetrahedral`), so a drawn source and a film clip with the
//! same look agree within 1.

use cinecut_model::look::Grade;
use cinecut_perception::look::{BAKE_SIZE, Cube, look_rgb};

const N: usize = BAKE_SIZE;
/// The last grid index.
const M: u32 = (BAKE_SIZE - 1) as u32;

/// A look baked for 8-bit pixels.
pub(crate) struct Baked {
    /// Outputs at the grid points, 0..=65535, red fastest.
    table: Vec<[u32; 3]>,
    /// For each 8-bit value: the grid cell below it and the position in the cell, in 1/255.
    cell: [(u16, u16); 256],
}

impl std::fmt::Debug for Baked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Baked")
    }
}

impl Baked {
    /// The grade, then the LUT blended by its mix: `perception::look::look_rgb` at the points of
    /// the grid.
    pub fn new(grade: &Grade, lut: Option<(&Cube, f64)>) -> Baked {
        let m = f64::from(M);
        let mut table = Vec::with_capacity(N * N * N);
        for b in 0..N {
            for g in 0..N {
                for r in 0..N {
                    let o = look_rgb(grade, lut, [r as f64 / m, g as f64 / m, b as f64 / m]);
                    table.push(o.map(|v| (v.clamp(0.0, 1.0) * 65_535.0).round() as u32));
                }
            }
        }
        let mut cell = [(0u16, 0u16); 256];
        for (v, c) in cell.iter_mut().enumerate() {
            // v / 255 of the way through M cells.
            let pos = v as u32 * M;
            let (i, f) = (pos / 255, pos % 255);
            *c = if i == M {
                (M as u16 - 1, 255)
            } else {
                (i as u16, f as u16)
            };
        }
        Baked { table, cell }
    }

    fn at(&self, r: usize, g: usize, b: usize) -> [u32; 3] {
        self.table[r + N * (g + N * b)]
    }

    /// One straight colour through the cube.
    pub fn rgb(&self, [r, g, b]: [u8; 3]) -> [u8; 3] {
        let (r0, fr) = self.cell[r as usize];
        let (g0, fg) = self.cell[g as usize];
        let (b0, fb) = self.cell[b as usize];
        let (r0, g0, b0) = (r0 as usize, g0 as usize, b0 as usize);
        let (fr, fg, fb) = (u32::from(fr), u32::from(fg), u32::from(fb));
        let c000 = self.at(r0, g0, b0);
        let c111 = self.at(r0 + 1, g0 + 1, b0 + 1);
        // The tetrahedron that holds the point, with the weights of its corners (they add up
        // to 255), as FFmpeg's `interp_tetrahedral` chooses it.
        let (c1, c2, w) = if fr > fg {
            if fg > fb {
                (
                    self.at(r0 + 1, g0, b0),
                    self.at(r0 + 1, g0 + 1, b0),
                    [255 - fr, fr - fg, fg - fb, fb],
                )
            } else if fr > fb {
                (
                    self.at(r0 + 1, g0, b0),
                    self.at(r0 + 1, g0, b0 + 1),
                    [255 - fr, fr - fb, fb - fg, fg],
                )
            } else {
                (
                    self.at(r0, g0, b0 + 1),
                    self.at(r0 + 1, g0, b0 + 1),
                    [255 - fb, fb - fr, fr - fg, fg],
                )
            }
        } else if fb > fg {
            (
                self.at(r0, g0, b0 + 1),
                self.at(r0, g0 + 1, b0 + 1),
                [255 - fb, fb - fg, fg - fr, fr],
            )
        } else if fb > fr {
            (
                self.at(r0, g0 + 1, b0),
                self.at(r0, g0 + 1, b0 + 1),
                [255 - fg, fg - fb, fb - fr, fr],
            )
        } else {
            (
                self.at(r0, g0 + 1, b0),
                self.at(r0 + 1, g0 + 1, b0),
                [255 - fg, fg - fr, fr - fb, fb],
            )
        };
        // Weighted sum in units of 65535 * 255; one rounding to 8 bits.
        [0, 1, 2].map(|i| {
            let s = c000[i] * w[0] + c1[i] * w[1] + c2[i] * w[2] + c111[i] * w[3];
            ((s + 32_767) / 65_535).min(255) as u8
        })
    }

    /// Every pixel of a premultiplied RGBA buffer, through its straight colour.
    pub fn apply(&self, px: &mut [u8]) {
        for p in px.as_chunks_mut::<4>().0 {
            let a = u32::from(p[3]);
            if a == 0 {
                continue;
            }
            if a == 255 {
                let o = self.rgb([p[0], p[1], p[2]]);
                p[..3].copy_from_slice(&o);
                continue;
            }
            let straight = |c: u8| ((u32::from(c) * 255 + a / 2) / a).min(255) as u8;
            let o = self.rgb([straight(p[0]), straight(p[1]), straight(p[2])]);
            for i in 0..3 {
                p[i] = div255(u32::from(o[i]) * a) as u8;
            }
        }
    }
}

/// `x / 255`, rounded, for `x` up to 255 * 255.
fn div255(x: u32) -> u32 {
    (x + 128 + ((x + 128) >> 8)) >> 8
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinecut_perception::look::parse_cube;

    /// FFmpeg's tetrahedral interpolation in floating point, on the cube as `bake` writes it
    /// (six decimals), from 16-bit input as `lut3d` gets it.
    fn reference(cube: &[[f64; 3]], rgb: [u8; 3]) -> [f64; 3] {
        let m = f64::from(M);
        let pos = rgb.map(|v| f64::from(v) * 257.0 / 65_535.0 * m);
        let lo = pos.map(|p| (p.floor() as usize).min(N - 2));
        let f = [0, 1, 2].map(|i| pos[i] - lo[i] as f64);
        let at = |r: usize, g: usize, b: usize| cube[lo[0] + r + N * (lo[1] + g + N * (lo[2] + b))];
        let (c000, c111) = (at(0, 0, 0), at(1, 1, 1));
        let (fr, fg, fb) = (f[0], f[1], f[2]);
        let (c1, c2, w) = if fr > fg {
            if fg > fb {
                (at(1, 0, 0), at(1, 1, 0), [1.0 - fr, fr - fg, fg - fb, fb])
            } else if fr > fb {
                (at(1, 0, 0), at(1, 0, 1), [1.0 - fr, fr - fb, fb - fg, fg])
            } else {
                (at(0, 0, 1), at(1, 0, 1), [1.0 - fb, fb - fr, fr - fg, fg])
            }
        } else if fb > fg {
            (at(0, 0, 1), at(0, 1, 1), [1.0 - fb, fb - fg, fg - fr, fr])
        } else if fb > fr {
            (at(0, 1, 0), at(0, 1, 1), [1.0 - fg, fg - fb, fb - fr, fr])
        } else {
            (at(0, 1, 0), at(1, 1, 0), [1.0 - fg, fg - fr, fr - fb, fb])
        };
        [0, 1, 2].map(|i| (c000[i] * w[0] + c1[i] * w[1] + c2[i] * w[2] + c111[i] * w[3]) * 255.0)
    }

    fn baked_text(grade: &Grade, lut: Option<(&Cube, f64)>) -> Vec<[f64; 3]> {
        let text = cinecut_perception::look::bake(grade, lut);
        parse_cube(&text).unwrap().table
    }

    #[test]
    fn the_cube_agrees_with_the_baked_look_within_one() {
        let grade = Grade {
            exposure: 0.6,
            contrast: 1.4,
            saturation: 0.3,
            temp: 0.4,
            tint: -0.2,
        };
        // A LUT that swaps red and blue and lifts the shadows.
        let mut text = String::from("LUT_3D_SIZE 5\n");
        for b in 0..5 {
            for g in 0..5 {
                for r in 0..5 {
                    let v = |x: i32| 0.1 + 0.9 * f64::from(x) / 4.0;
                    text.push_str(&format!("{} {} {}\n", v(b), v(g), v(r)));
                }
            }
        }
        let cube = parse_cube(&text).unwrap();
        for (g, lut) in [
            (grade, None),
            (Grade::default(), Some((&cube, 0.7))),
            (grade, Some((&cube, 1.0))),
        ] {
            let baked = Baked::new(&g, lut);
            let file = baked_text(&g, lut);
            let mut worst: f64 = 0.0;
            for r in (0..=255).step_by(5) {
                for gg in (0..=255).step_by(7) {
                    for b in (0..=255).step_by(11) {
                        let rgb = [r as u8, gg as u8, b as u8];
                        let ours = baked.rgb(rgb);
                        let want = reference(&file, rgb);
                        for i in 0..3 {
                            worst = worst.max((f64::from(ours[i]) - want[i]).abs());
                        }
                    }
                }
            }
            assert!(worst <= 1.0, "off by {worst}");
        }
    }

    #[test]
    fn a_neutral_cube_changes_nothing() {
        let baked = Baked::new(&Grade::default(), None);
        for v in 0..=255u8 {
            assert_eq!(baked.rgb([v, 255 - v, v / 2]), [v, 255 - v, v / 2]);
        }
        let mut px = vec![200, 100, 50, 255, 100, 50, 25, 128, 0, 0, 0, 0];
        let before = px.clone();
        baked.apply(&mut px);
        assert_eq!(px, before);
    }
}
