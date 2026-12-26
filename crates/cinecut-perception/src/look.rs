//! Colour grading arithmetic: the grade of `cinecut_model::look::Grade`, `.cube` LUTs (1D and
//! 3D), and baking a grade, a LUT and its mix into one 3D LUT that FFmpeg's `lut3d` applies.
//! All values are BT.709-encoded RGB in 0..1 (SDR video, after the source conversions).

use cinecut_model::look::Grade;

/// Grid size of baked LUTs (33³ points, the common size for grading LUTs).
pub const BAKE_SIZE: usize = 33;
/// Largest LUT grid accepted from a file.
pub const MAX_CUBE_SIZE: usize = 129;

/// BT.709 transfer: encoded value to linear light.
pub fn to_linear(v: f64) -> f64 {
    if v < 0.081 {
        v / 4.5
    } else {
        ((v + 0.099) / 1.099).powf(1.0 / 0.45)
    }
}

/// Linear light to the BT.709-encoded value.
pub fn from_linear(l: f64) -> f64 {
    if l < 0.018 {
        4.5 * l
    } else {
        1.099 * l.powf(0.45) - 0.099
    }
}

/// The encoded value of 18 % grey, the contrast pivot.
pub fn mid_grey() -> f64 {
    from_linear(0.18)
}

/// Apply a grade to one encoded RGB value: white balance and exposure on linear light
/// (`temp` scales red up and blue down by up to 20 %, `tint` green down by up to 20 %;
/// exposure multiplies by 2^stops), then on the encoded values contrast around mid grey and
/// saturation around BT.709 luma; the result is clipped to 0..1.
pub fn grade_rgb(g: &Grade, rgb: [f64; 3]) -> [f64; 3] {
    let gain = 2f64.powf(g.exposure);
    let wb = [1.0 + 0.2 * g.temp, 1.0 - 0.2 * g.tint, 1.0 - 0.2 * g.temp];
    let mut c = [0.0; 3];
    for i in 0..3 {
        c[i] = from_linear((to_linear(rgb[i]) * wb[i] * gain).clamp(0.0, 1.0));
    }
    let p = mid_grey();
    for v in &mut c {
        *v = p + (*v - p) * g.contrast;
    }
    let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    c.map(|v| (y + (v - y) * g.saturation).clamp(0.0, 1.0))
}

/// A parsed `.cube` LUT.
#[derive(Debug, Clone, PartialEq)]
pub struct Cube {
    /// Grid points per axis.
    pub size: usize,
    /// 3D (`size`³ entries, red fastest) or 1D (`size` entries per channel).
    pub three_d: bool,
    pub domain_min: [f64; 3],
    pub domain_max: [f64; 3],
    pub table: Vec<[f64; 3]>,
}

/// Parse the text of a `.cube` file (Adobe/Resolve format: `LUT_3D_SIZE` or `LUT_1D_SIZE`,
/// optional `DOMAIN_MIN`/`DOMAIN_MAX` and `TITLE`, `#` comments, one RGB triple per line).
pub fn parse_cube(text: &str) -> Result<Cube, String> {
    let mut size = None;
    let mut three_d = true;
    let mut domain_min = [0.0; 3];
    let mut domain_max = [1.0; 3];
    let mut table = Vec::new();
    let triple = |parts: &[&str], line: usize| -> Result<[f64; 3], String> {
        if parts.len() != 3 {
            return Err(format!("line {line}: expected three numbers"));
        }
        let mut out = [0.0; 3];
        for (o, p) in out.iter_mut().zip(parts) {
            *o = p
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("line {line}: '{p}' is not a number"))?;
        }
        Ok(out)
    };
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts[0] {
            "TITLE" => {}
            "LUT_3D_SIZE" | "LUT_1D_SIZE" => {
                let n: usize = parts
                    .get(1)
                    .and_then(|n| n.parse().ok())
                    .filter(|&n| (2..=MAX_CUBE_SIZE).contains(&n))
                    .ok_or_else(|| format!("line {}: size must be 2..{MAX_CUBE_SIZE}", i + 1))?;
                size = Some(n);
                three_d = parts[0] == "LUT_3D_SIZE";
            }
            "DOMAIN_MIN" => domain_min = triple(&parts[1..], i + 1)?,
            "DOMAIN_MAX" => domain_max = triple(&parts[1..], i + 1)?,
            word if word.starts_with(|c: char| c.is_ascii_alphabetic()) => {
                return Err(format!("line {}: unknown keyword '{word}'", i + 1));
            }
            _ => table.push(triple(&parts, i + 1)?),
        }
    }
    let size = size.ok_or("no LUT_3D_SIZE or LUT_1D_SIZE")?;
    let want = if three_d { size.pow(3) } else { size };
    if table.len() != want {
        return Err(format!(
            "{} entries for a {} LUT of size {size} (want {want})",
            table.len(),
            if three_d { "3D" } else { "1D" }
        ));
    }
    if (0..3).any(|i| domain_max[i] <= domain_min[i]) {
        return Err("DOMAIN_MAX must be above DOMAIN_MIN".into());
    }
    Ok(Cube {
        size,
        three_d,
        domain_min,
        domain_max,
        table,
    })
}

impl Cube {
    /// The LUT's output for an input colour (trilinear for 3D, linear per channel for 1D),
    /// inputs outside the domain clamped to it.
    pub fn sample(&self, rgb: [f64; 3]) -> [f64; 3] {
        let n = self.size;
        let m = (n - 1) as f64;
        let pos = |i: usize| {
            let t = (rgb[i] - self.domain_min[i]) / (self.domain_max[i] - self.domain_min[i]);
            let x = t.clamp(0.0, 1.0) * m;
            let lo = (x.floor() as usize).min(n - 2);
            (lo, x - lo as f64)
        };
        if !self.three_d {
            let mut out = [0.0; 3];
            for (i, o) in out.iter_mut().enumerate() {
                let (lo, f) = pos(i);
                *o = self.table[lo][i] * (1.0 - f) + self.table[lo + 1][i] * f;
            }
            return out;
        }
        let ((r0, fr), (g0, fg), (b0, fb)) = (pos(0), pos(1), pos(2));
        let at = |r: usize, g: usize, b: usize| self.table[r + n * (g + n * b)];
        let mut out = [0.0; 3];
        for (dr, wr) in [(0, 1.0 - fr), (1, fr)] {
            for (dg, wg) in [(0, 1.0 - fg), (1, fg)] {
                for (db, wb) in [(0, 1.0 - fb), (1, fb)] {
                    let w = wr * wg * wb;
                    if w == 0.0 {
                        continue;
                    }
                    let v = at(r0 + dr, g0 + dg, b0 + db);
                    for i in 0..3 {
                        out[i] += w * v[i];
                    }
                }
            }
        }
        out
    }
}

/// One colour through a grade, then a LUT blended by `mix`.
pub fn look_rgb(grade: &Grade, lut: Option<(&Cube, f64)>, rgb: [f64; 3]) -> [f64; 3] {
    let g = grade_rgb(grade, rgb);
    match lut {
        Some((cube, mix)) => {
            let l = cube.sample(g);
            [0, 1, 2].map(|i| (g[i] + (l[i] - g[i]) * mix).clamp(0.0, 1.0))
        }
        None => g,
    }
}

/// A `.cube` (3D, `BAKE_SIZE`³) of the grade followed by the LUT at `mix`, for `lut3d`.
pub fn bake(grade: &Grade, lut: Option<(&Cube, f64)>) -> String {
    let n = BAKE_SIZE;
    let m = (n - 1) as f64;
    let mut s = String::with_capacity(n * n * n * 27 + 64);
    s.push_str("TITLE \"cinecut look\"\n");
    s.push_str(&format!("LUT_3D_SIZE {n}\n"));
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let o = look_rgb(grade, lut, [r as f64 / m, g as f64 / m, b as f64 / m]);
                s.push_str(&format!("{:.6} {:.6} {:.6}\n", o[0], o[1], o[2]));
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f64; 3], b: [f64; 3], tol: f64) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
    }

    #[test]
    fn the_neutral_grade_changes_nothing_and_each_control_does_its_job() {
        let c = [0.8, 0.4, 0.2];
        assert!(near(grade_rgb(&Grade::default(), c), c, 1e-9));
        let g = |f: fn(&mut Grade)| {
            let mut x = Grade::default();
            f(&mut x);
            grade_rgb(&x, c)
        };
        let brighter = g(|x| x.exposure = 1.0);
        assert!(brighter.iter().zip(c).all(|(b, a)| *b > a));
        // One stop doubles linear light.
        assert!(
            (to_linear(
                grade_rgb(
                    &Grade {
                        exposure: 1.0,
                        ..Grade::default()
                    },
                    [0.4; 3]
                )[0]
            ) - 2.0 * to_linear(0.4))
            .abs()
                < 1e-9
        );
        let flat = g(|x| x.contrast = 0.0);
        assert!(near(flat, [mid_grey(); 3], 1e-9));
        let grey = g(|x| x.saturation = 0.0);
        assert!(grey[0] == grey[1] && grey[1] == grey[2]);
        let warm = g(|x| x.temp = 1.0);
        assert!(warm[0] > c[0] && warm[2] < c[2] && (warm[1] - c[1]).abs() < 1e-9);
        let magenta = g(|x| x.tint = 1.0);
        assert!(magenta[1] < c[1]);
        // Mid grey stays put under contrast.
        let p = mid_grey();
        assert!(near(
            grade_rgb(
                &Grade {
                    contrast: 2.0,
                    ..Grade::default()
                },
                [p; 3]
            ),
            [p; 3],
            1e-9
        ));
    }

    #[test]
    fn cubes_parse_sample_and_bake() {
        let mut text = String::from("# test\nTITLE \"swap\"\nLUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    text.push_str(&format!("{b} {g} {r}\n"));
                }
            }
        }
        let swap = parse_cube(&text).unwrap();
        assert!(near(swap.sample([0.8, 0.4, 0.2]), [0.2, 0.4, 0.8], 1e-9));
        let one_d = parse_cube("LUT_1D_SIZE 2\n0 0 0\n0.5 1 1\n").unwrap();
        assert!(near(one_d.sample([1.0, 0.5, 0.0]), [0.5, 0.5, 0.0], 1e-9));
        assert!(
            parse_cube("LUT_3D_SIZE 2\n0 0 0\n")
                .unwrap_err()
                .contains("1 entries")
        );
        assert!(parse_cube("LUT_3D_SIZE 2\nFOO 1\n").is_err());
        assert!(parse_cube("0 0 0\n").is_err());
        // Half mix of the swap: half way between the colour and its swap.
        let c = [0.8, 0.4, 0.2];
        assert!(near(
            look_rgb(&Grade::default(), Some((&swap, 0.5)), c),
            [0.5, 0.4, 0.5],
            1e-9
        ));
        let baked = parse_cube(&bake(&Grade::default(), Some((&swap, 1.0)))).unwrap();
        assert_eq!((baked.size, baked.three_d), (BAKE_SIZE, true));
        assert!(near(baked.sample(c), [0.2, 0.4, 0.8], 1e-6));
        let identity = parse_cube(&bake(&Grade::default(), None)).unwrap();
        assert!(near(identity.sample(c), c, 1e-6));
    }
}
