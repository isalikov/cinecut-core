//! Looks on canvases: a grade and a LUT in the stages of `perception::look::stages` (a table per
//! channel and small cubes), applied on 16-bit values with tetrahedral interpolation in
//! integers. Footage gets the same tables and cubes from FFmpeg's `lut1d` and `lut3d`
//! (`interp=tetrahedral`), so a drawn source and a film clip with the same look agree within 1.

use cinecut_model::look::Grade;
use cinecut_perception::look::{Cube, Stage, stages};

/// A look baked for 8-bit pixels: its stages, in order (none for a neutral look).
pub(crate) struct Baked {
    steps: Vec<Step>,
}

/// A stage of a look on 16-bit values, as FFmpeg's `lut1d` and `lut3d` apply it.
enum Step {
    /// The output for each 16-bit input, per channel.
    Table(Vec<[u16; 3]>),
    /// A cube of `n`³ points in 16-bit units, not clipped (the clip follows interpolation).
    Cube { n: usize, table: Vec<[i64; 3]> },
}

impl Step {
    fn new(stage: &Stage) -> Step {
        let units = |v: f64| (v * 65_535.0).round();
        match stage {
            Stage::Table(t) => {
                let m = (t.len() - 1) as f64;
                Step::Table(
                    (0..=65_535u32)
                        .map(|code| {
                            // The point of the table at this value, linear in between.
                            let x = f64::from(code) / 65_535.0 * m;
                            let k = (x as usize).min(t.len() - 2);
                            let f = x - k as f64;
                            [0, 1, 2].map(|i| {
                                units(t[k][i] * (1.0 - f) + t[k + 1][i] * f).clamp(0.0, 65_535.0)
                                    as u16
                            })
                        })
                        .collect(),
                )
            }
            Stage::Cube { size, table } => Step::Cube {
                n: *size,
                table: table.iter().map(|v| v.map(|c| units(c) as i64)).collect(),
            },
        }
    }

    fn apply(&self, c: [u16; 3]) -> [u16; 3] {
        match self {
            Step::Table(t) => [0, 1, 2].map(|i| t[usize::from(c[i])][i]),
            Step::Cube { n, table } => {
                let n = *n;
                let m = (n - 1) as u64;
                // The cell below each value and the position in it, in 1/65535.
                let cell = |v: u16| {
                    let pos = u64::from(v) * m;
                    let (i, f) = (pos / 65_535, pos % 65_535);
                    if i == m {
                        ((m - 1) as usize, 65_535i64)
                    } else {
                        (i as usize, f as i64)
                    }
                };
                let ((r0, fr), (g0, fg), (b0, fb)) = (cell(c[0]), cell(c[1]), cell(c[2]));
                let at = |r: usize, g: usize, b: usize| table[r + n * (g + n * b)];
                let (c1, c2, w) = tetrahedron([fr, fg, fb], 65_535, |dr, dg, db| {
                    at(r0 + dr, g0 + dg, b0 + db)
                });
                let (c000, c111) = (at(r0, g0, b0), at(r0 + 1, g0 + 1, b0 + 1));
                [0, 1, 2].map(|i| {
                    let s = c000[i] * w[0] + c1[i] * w[1] + c2[i] * w[2] + c111[i] * w[3];
                    (s + 32_767).div_euclid(65_535).clamp(0, 65_535) as u16
                })
            }
        }
    }
}

/// The two inner corners of the tetrahedron that holds a point of a cell, and the weights of its
/// four corners (adding up to `one`), as FFmpeg's `interp_tetrahedral` chooses them.
fn tetrahedron<T>(
    [fr, fg, fb]: [i64; 3],
    one: i64,
    at: impl Fn(usize, usize, usize) -> T,
) -> (T, T, [i64; 4]) {
    if fr > fg {
        if fg > fb {
            (at(1, 0, 0), at(1, 1, 0), [one - fr, fr - fg, fg - fb, fb])
        } else if fr > fb {
            (at(1, 0, 0), at(1, 0, 1), [one - fr, fr - fb, fb - fg, fg])
        } else {
            (at(0, 0, 1), at(1, 0, 1), [one - fb, fb - fr, fr - fg, fg])
        }
    } else if fb > fg {
        (at(0, 0, 1), at(0, 1, 1), [one - fb, fb - fg, fg - fr, fr])
    } else if fb > fr {
        (at(0, 1, 0), at(0, 1, 1), [one - fg, fg - fb, fb - fr, fr])
    } else {
        (at(0, 1, 0), at(1, 1, 0), [one - fg, fg - fr, fr - fb, fb])
    }
}

impl std::fmt::Debug for Baked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Baked")
    }
}

impl Baked {
    /// The grade, then the LUT blended by its mix.
    pub fn new(grade: &Grade, lut: Option<(&Cube, f64)>) -> Baked {
        Baked {
            steps: stages(grade, lut).iter().map(Step::new).collect(),
        }
    }

    /// One straight colour through the stages, on 16-bit values as FFmpeg applies them.
    pub fn rgb(&self, rgb: [u8; 3]) -> [u8; 3] {
        let mut c = rgb.map(|v| u16::from(v) * 257);
        for step in &self.steps {
            c = step.apply(c);
        }
        c.map(|v| ((u32::from(v) * 255 + 32_767) / 65_535) as u8)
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
    use cinecut_perception::look::{look_rgb, parse_cube};

    /// FFmpeg's `lut1d` (linear) and `lut3d` (tetrahedral, clipped) in floating point, on the
    /// stages as their files hold them (six decimals), from 16-bit input; in levels of 255.
    fn reference(stages: &[(bool, usize, Vec<[f64; 3]>)], rgb: [u8; 3]) -> [f64; 3] {
        let mut c = rgb.map(|v| f64::from(v) * 257.0 / 65_535.0);
        for (table, n, t) in stages {
            let (table, n) = (*table, *n);
            let m = (n - 1) as f64;
            let pos = c.map(|v| v.clamp(0.0, 1.0) * m);
            let lo = pos.map(|p| (p.floor() as usize).min(n - 2));
            let f = [0, 1, 2].map(|i| pos[i] - lo[i] as f64);
            if table {
                c = [0, 1, 2].map(|i| t[lo[i]][i] * (1.0 - f[i]) + t[lo[i] + 1][i] * f[i]);
                continue;
            }
            let at =
                |r: usize, g: usize, b: usize| t[lo[0] + r + n * (lo[1] + g + n * (lo[2] + b))];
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
            c = [0, 1, 2].map(|i| {
                (c000[i] * w[0] + c1[i] * w[1] + c2[i] * w[2] + c111[i] * w[3]).clamp(0.0, 1.0)
            });
        }
        c.map(|v| v * 255.0)
    }

    /// The numbers of each stage's file (`parse_cube` takes at most 129 points, not a table):
    /// whether it is a table, its size, its entries.
    fn files(stages: &[Stage]) -> Vec<(bool, usize, Vec<[f64; 3]>)> {
        (stages.iter())
            .map(|stage| {
                let text = stage.text();
                let t: Vec<[f64; 3]> = (text.lines().skip(2))
                    .map(|l| {
                        let v: Vec<f64> = l.split(' ').map(|x| x.parse().unwrap()).collect();
                        [v[0], v[1], v[2]]
                    })
                    .collect();
                let n = if stage.is_table() {
                    t.len()
                } else {
                    (1..).find(|n| n * n * n == t.len()).unwrap()
                };
                (stage.is_table(), n, t)
            })
            .collect()
    }

    #[test]
    fn the_stages_agree_with_ffmpeg_and_the_arithmetic_within_one() {
        let grade = Grade {
            exposure: 0.6,
            contrast: 1.4,
            saturation: 0.3,
            temp: 0.4,
            tint: -0.2,
            ..Grade::default()
        };
        let wheels = Grade {
            gamma: [3.0, 1.0, 0.5],
            gain: [1.1, 0.9, 1.0],
            curve: vec![[0.4, 0.1], [0.45, 0.9]],
            saturation: 1.5,
            ..Grade::default()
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
            (grade.clone(), None),
            (Grade::default(), Some((&cube, 0.7))),
            (grade, Some((&cube, 1.0))),
            (wheels.clone(), None),
            (wheels, Some((&cube, 0.5))),
        ] {
            let baked = Baked::new(&g, lut);
            let st = files(&stages(&g, lut));
            let (mut ffmpeg, mut exact): (f64, f64) = (0.0, 0.0);
            for r in (0..=255).step_by(5) {
                for gg in (0..=255).step_by(7) {
                    for b in (0..=255).step_by(11) {
                        let rgb = [r as u8, gg as u8, b as u8];
                        let ours = baked.rgb(rgb).map(f64::from);
                        let want = reference(&st, rgb);
                        let true_ = look_rgb(&g, lut, rgb.map(|v| f64::from(v) / 255.0));
                        for i in 0..3 {
                            ffmpeg = ffmpeg.max((ours[i] - want[i]).abs());
                            exact = exact.max((ours[i] - true_[i] * 255.0).abs());
                        }
                    }
                }
            }
            assert!(ffmpeg <= 1.0, "off FFmpeg's by {ffmpeg}");
            assert!(exact <= 1.0, "off the arithmetic by {exact}");
        }
    }

    #[test]
    fn a_neutral_look_changes_nothing() {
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
