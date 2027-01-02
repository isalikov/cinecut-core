//! Colour grading arithmetic: the grade of `cinecut_model::look::Grade`, `.cube` LUTs (1D and
//! 3D), and baking a grade, a LUT and its mix into the tables FFmpeg's `lut1d` and `lut3d`
//! apply. All values are BT.709-encoded RGB in 0..1 (SDR video, after the source conversions).

use cinecut_model::look::Grade;

/// Largest LUT grid accepted from a file.
pub const MAX_CUBE_SIZE: usize = 129;
/// Points of the table of a look baked in stages: one for each 16-bit value, which is what
/// `lut1d` reads, so the table is exact for every value it meets.
pub const TABLE_SIZE: usize = 65_536;
/// Largest LUT applied on its own grid; a larger one (or one of another domain) is sampled
/// on a grid of this size.
pub const OWN_GRID_MAX: usize = 65;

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

/// A curve of a grade: the monotone cubic of Fritsch and Carlson through its points, with the
/// slopes SciPy's `PchipInterpolator` gives them (inside, the weighted harmonic mean of the
/// slopes on either side, 0 where the points turn; at the ends the three-point estimate,
/// kept from turning or overshooting). Between two points it never leaves their values, so
/// rising points give a rising curve. Input below 0 or above 1 is read as 0 or 1.
#[derive(Debug, Clone)]
pub struct Curve {
    x: Vec<f64>,
    y: Vec<f64>,
    /// Slope at each point.
    d: Vec<f64>,
}

/// -1, 0 or 1 (0 for 0, unlike `f64::signum`).
fn sign(v: f64) -> f64 {
    if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        0.0
    }
}

impl Curve {
    /// The curve of the points as a grade holds them (the ends `(0, 0)` and `(1, 1)` implied,
    /// see `Grade::points`); `None` for no points. The points must be valid (`Grade::fault`).
    pub fn new(points: &[[f64; 2]]) -> Option<Curve> {
        let p = Grade::points(points);
        if p.len() < 2 {
            return None;
        }
        let x: Vec<f64> = p.iter().map(|q| q[0]).collect();
        let y: Vec<f64> = p.iter().map(|q| q[1]).collect();
        let n = x.len();
        let h: Vec<f64> = (0..n - 1).map(|k| x[k + 1] - x[k]).collect();
        let s: Vec<f64> = (0..n - 1).map(|k| (y[k + 1] - y[k]) / h[k]).collect();
        let mut d = vec![s[0]; n];
        if n > 2 {
            for k in 1..n - 1 {
                d[k] = if s[k - 1] == 0.0 || s[k] == 0.0 || sign(s[k - 1]) != sign(s[k]) {
                    0.0
                } else {
                    let (w1, w2) = (2.0 * h[k] + h[k - 1], h[k] + 2.0 * h[k - 1]);
                    (w1 + w2) / (w1 / s[k - 1] + w2 / s[k])
                };
            }
            let end = |h0: f64, h1: f64, s0: f64, s1: f64| {
                let e = ((2.0 * h0 + h1) * s0 - h0 * s1) / (h0 + h1);
                if sign(e) != sign(s0) {
                    0.0
                } else if sign(s0) != sign(s1) && e.abs() > 3.0 * s0.abs() {
                    3.0 * s0
                } else {
                    e
                }
            };
            d[0] = end(h[0], h[1], s[0], s[1]);
            d[n - 1] = end(h[n - 2], h[n - 3], s[n - 2], s[n - 3]);
        }
        Some(Curve { x, y, d })
    }

    /// The curve at `v`.
    pub fn at(&self, v: f64) -> f64 {
        let v = v.clamp(0.0, 1.0);
        let k = self.x[1..self.x.len() - 1].partition_point(|&x| x < v);
        let (x0, x1, y0, y1) = (self.x[k], self.x[k + 1], self.y[k], self.y[k + 1]);
        let h = x1 - x0;
        let t = (v - x0) / h;
        let (t2, t3) = (t * t, t * t * t);
        let y = (2.0 * t3 - 3.0 * t2 + 1.0) * y0
            + (t3 - 2.0 * t2 + t) * h * self.d[k]
            + (3.0 * t2 - 2.0 * t3) * y1
            + (t3 - t2) * h * self.d[k + 1];
        // Exact arithmetic stays between the two values; rounding must not leave them either.
        y.clamp(y0.min(y1), y0.max(y1))
    }
}

/// A grade ready to be applied to many values: its curves built once.
#[derive(Debug, Clone)]
pub struct Prepared {
    contrast: f64,
    saturation: f64,
    /// 2^exposure.
    exposure: f64,
    /// White balance factors on linear light.
    wb: [f64; 3],
    mid: f64,
    /// Lift, gain and 1/gamma per channel, when a wheel is set.
    wheels: Option<[[f64; 3]; 3]>,
    /// The master curve, then red, green, blue.
    curves: [Option<Curve>; 4],
}

impl Prepared {
    pub fn new(g: &Grade) -> Prepared {
        let set = g.lift != [0.0; 3] || g.gamma != [1.0; 3] || g.gain != [1.0; 3];
        Prepared {
            contrast: g.contrast,
            saturation: g.saturation,
            exposure: 2f64.powf(g.exposure),
            wb: [1.0 + 0.2 * g.temp, 1.0 - 0.2 * g.tint, 1.0 - 0.2 * g.temp],
            mid: mid_grey(),
            wheels: set.then(|| [g.lift, g.gain, g.gamma.map(|v| 1.0 / v)]),
            curves: g.curves().map(|(_, c)| Curve::new(c)),
        }
    }

    /// One channel (0 red, 1 green, 2 blue) through every step before saturation, not clipped:
    /// white balance and exposure on linear light (clipped there to 0..1), contrast around mid
    /// grey, then the wheels (`lift + (gain - lift) * v`, then `v^(1/gamma)` where `v > 0`: an
    /// ASC CDL of slope `gain - lift`, offset `lift` and power `1/gamma`), then the master curve
    /// and the channel's own.
    pub fn channel(&self, i: usize, v: f64) -> f64 {
        let c = from_linear((to_linear(v) * self.wb[i] * self.exposure).clamp(0.0, 1.0));
        let mut c = self.mid + (c - self.mid) * self.contrast;
        if let Some([lift, gain, power]) = &self.wheels {
            c = lift[i] + (gain[i] - lift[i]) * c;
            if c > 0.0 {
                c = libm::pow(c, power[i]);
            }
        }
        for curve in [&self.curves[0], &self.curves[i + 1]].into_iter().flatten() {
            c = curve.at(c);
        }
        c
    }

    /// Saturation around BT.709 luma, not clipped.
    pub fn saturate(&self, c: [f64; 3]) -> [f64; 3] {
        let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        c.map(|v| y + (v - y) * self.saturation)
    }

    /// The whole grade of one encoded RGB value, clipped to 0..1.
    pub fn rgb(&self, rgb: [f64; 3]) -> [f64; 3] {
        let c = [0, 1, 2].map(|i| self.channel(i, rgb[i]));
        self.saturate(c).map(|v| v.clamp(0.0, 1.0))
    }
}

/// Apply a grade to one encoded RGB value: white balance and exposure on linear light
/// (`temp` scales red up and blue down by up to 20 %, `tint` green down by up to 20 %;
/// exposure multiplies by 2^stops), then on the encoded values contrast around mid grey, the
/// wheels, the curves and saturation around BT.709 luma; the result is clipped to 0..1.
pub fn grade_rgb(g: &Grade, rgb: [f64; 3]) -> [f64; 3] {
    Prepared::new(g).rgb(rgb)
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
    look_prepared(&Prepared::new(grade), lut, rgb)
}

fn look_prepared(p: &Prepared, lut: Option<(&Cube, f64)>, rgb: [f64; 3]) -> [f64; 3] {
    let g = p.rgb(rgb);
    match lut {
        Some((cube, mix)) => blend(cube, mix, g),
        None => g,
    }
}

/// A LUT's result blended with its input by `mix`, clipped.
fn blend(cube: &Cube, mix: f64, c: [f64; 3]) -> [f64; 3] {
    let l = cube.sample(c);
    [0, 1, 2].map(|i| (c[i] + (l[i] - c[i]) * mix).clamp(0.0, 1.0))
}

/// Whether the steps before saturation leave every channel as it is: no white balance,
/// exposure, contrast, wheels or curves.
fn channels_neutral(g: &Grade) -> bool {
    g.exposure == 0.0
        && g.temp == 0.0
        && g.tint == 0.0
        && g.contrast == 1.0
        && !g.has_wheels_or_curves()
}

/// One step of a baked look, applied in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    /// A curve per channel: entry `k` is the output for the input `k / (len - 1)`, linear in
    /// between (FFmpeg's `lut1d`).
    Table(Vec<[f64; 3]>),
    /// A cube of `size`³ points over inputs 0..1, red fastest, tetrahedral in between (FFmpeg's
    /// `lut3d`); outputs outside 0..1 are clipped after the interpolation, as `lut3d` does.
    Cube { size: usize, table: Vec<[f64; 3]> },
}

impl Stage {
    /// The `.cube` text FFmpeg reads.
    pub fn text(&self) -> String {
        let (head, size, table) = match self {
            Stage::Table(t) => ("LUT_1D_SIZE", t.len(), t),
            Stage::Cube { size, table } => ("LUT_3D_SIZE", *size, table),
        };
        let mut s = String::with_capacity(table.len() * 27 + 64);
        s.push_str("TITLE \"cinecut look\"\n");
        s.push_str(&format!("{head} {size}\n"));
        for o in table {
            s.push_str(&format!("{:.6} {:.6} {:.6}\n", o[0], o[1], o[2]));
        }
        s
    }

    pub fn is_table(&self) -> bool {
        matches!(self, Stage::Table(_))
    }
}

/// A cube of `n`³ points of `f` over the inputs `lo..hi` per channel.
fn grid(n: usize, lo: [f64; 3], hi: [f64; 3], f: impl Fn([f64; 3]) -> [f64; 3]) -> Vec<[f64; 3]> {
    let m = (n - 1) as f64;
    let mut t = Vec::with_capacity(n * n * n);
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let e = [r, g, b].map(|k| k as f64 / m);
                t.push(f([0, 1, 2].map(|i| lo[i] + (hi[i] - lo[i]) * e[i])));
            }
        }
    }
    t
}

/// The stages of a grade followed by a LUT at `mix`, exact up to the LUT (D69). Each is left
/// out when it would change nothing:
/// - a table per channel of every step before saturation (`TABLE_SIZE` points, so each 16-bit
///   value is a point of it), unless those steps are neutral;
/// - when saturation is not 1, a cube of 2³ points of saturation without its clip: saturation
///   is linear, so two points are exact, and `lut3d` clips after interpolating. The table then
///   spans what the steps before reach (contrast or gain may leave 0..1, saturation may bring
///   a value back), its outputs scaled into 0..1;
/// - with a LUT, the LUT on its own grid with the mix in its points (blending is linear, so
///   this is the LUT blended), or as a table when it is one-dimensional.
///
/// A neutral grade without a LUT has no stages.
pub fn stages(grade: &Grade, lut: Option<(&Cube, f64)>) -> Vec<Stage> {
    let p = Prepared::new(grade);
    let saturates = grade.saturation != 1.0;
    let (mut lo, mut hi) = ([0.0f64; 3], [1.0f64; 3]);
    let mut out = Vec::new();
    if !channels_neutral(grade) {
        let m = (TABLE_SIZE - 1) as f64;
        let raw: Vec<[f64; 3]> = (0..TABLE_SIZE)
            .map(|k| [0, 1, 2].map(|i| p.channel(i, k as f64 / m)))
            .collect();
        if saturates {
            for v in &raw {
                for i in 0..3 {
                    lo[i] = lo[i].min(v[i]);
                    hi[i] = hi[i].max(v[i]);
                }
            }
        }
        let table = raw
            .iter()
            .map(|v| [0, 1, 2].map(|i| ((v[i] - lo[i]) / (hi[i] - lo[i])).clamp(0.0, 1.0)))
            .collect();
        out.push(Stage::Table(table));
    }
    if saturates {
        out.push(Stage::Cube {
            size: 2,
            table: grid(2, lo, hi, |c| p.saturate(c)),
        });
    }
    if let Some((cube, mix)) = lut {
        out.push(lut_stage(cube, mix));
    }
    out
}

/// A LUT blended by `mix`, on its own grid where it can be.
fn lut_stage(cube: &Cube, mix: f64) -> Stage {
    if !cube.three_d {
        let m = (TABLE_SIZE - 1) as f64;
        return Stage::Table(
            (0..TABLE_SIZE)
                .map(|k| blend(cube, mix, [k as f64 / m; 3]))
                .collect(),
        );
    }
    let own =
        cube.domain_min == [0.0; 3] && cube.domain_max == [1.0; 3] && cube.size <= OWN_GRID_MAX;
    let size = if own { cube.size } else { OWN_GRID_MAX };
    Stage::Cube {
        size,
        table: grid(size, [0.0; 3], [1.0; 3], |c| blend(cube, mix, c)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f64; 3], b: [f64; 3], tol: f64) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
    }

    #[test]
    fn a_grade_that_is_a_cdl_is_graded_as_the_cdl() {
        // The model's mid grey (for exchange files) is this one.
        assert!((mid_grey() - cinecut_model::look::MID_GREY).abs() < 1e-15);
        let g = Grade {
            contrast: 1.15,
            saturation: 1.3,
            lift: [0.03, 0.0, 0.05],
            gamma: [1.1, 1.0, 0.9],
            gain: [0.95, 1.0, 0.9],
            ..Grade::default()
        };
        let cdl = cinecut_model::look::Look {
            grade: g.clone(),
            lut: None,
        }
        .cdl()
        .unwrap();
        for c in [[0.2, 0.4, 0.6], [0.5, 0.5, 0.5], [0.7, 0.3, 0.1]] {
            let sop = [0, 1, 2].map(|i| {
                let v = c[i] * cdl.slope[i] + cdl.offset[i];
                if v > 0.0 { v.powf(cdl.power[i]) } else { v }
            });
            let y = 0.2126 * sop[0] + 0.7152 * sop[1] + 0.0722 * sop[2];
            let asc = sop.map(|v| (y + (v - y) * cdl.saturation).clamp(0.0, 1.0));
            assert!(near(grade_rgb(&g, c), asc, 1e-9), "{c:?}");
        }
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
        // A LUT alone is one stage, on its own grid; a neutral look has none.
        let st = stages(&Grade::default(), Some((&swap, 1.0)));
        let baked = parse_cube(&st[0].text()).unwrap();
        assert_eq!((st.len(), baked.size, baked.three_d), (1, 2, true));
        assert!(near(baked.sample(c), [0.2, 0.4, 0.8], 1e-6));
        assert!(stages(&Grade::default(), None).is_empty());
    }

    /// The grade as 0.9 computed it, before wheels and curves.
    fn old_grade_rgb(g: &Grade, rgb: [f64; 3]) -> [f64; 3] {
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

    fn old_grades() -> Vec<Grade> {
        vec![
            Grade::default(),
            Grade {
                exposure: 0.6,
                contrast: 1.4,
                saturation: 0.3,
                temp: 0.4,
                tint: -0.2,
                ..Grade::default()
            },
            Grade {
                exposure: -2.0,
                contrast: 4.0,
                saturation: 4.0,
                temp: -1.0,
                tint: 1.0,
                ..Grade::default()
            },
        ]
    }

    #[test]
    fn grades_without_wheels_or_curves_compute_the_same_numbers() {
        for g in old_grades() {
            for r in (0..=255).step_by(15) {
                for b in (0..=255).step_by(17) {
                    let c = [r as f64 / 255.0, 0.37, b as f64 / 255.0];
                    assert_eq!(grade_rgb(&g, c), old_grade_rgb(&g, c));
                }
            }
        }
    }

    #[test]
    fn stages_that_change_nothing_are_left_out() {
        let kinds = |g: Grade| -> Vec<(bool, usize)> {
            (stages(&g, None).iter())
                .map(|s| match s {
                    Stage::Table(t) => (true, t.len()),
                    Stage::Cube { size, .. } => (false, *size),
                })
                .collect()
        };
        let table = (true, TABLE_SIZE);
        let saturation = (false, 2);
        assert_eq!(kinds(Grade::default()), []);
        assert_eq!(kinds(old_grades()[1].clone()), [table, saturation]);
        for g in [
            Grade {
                exposure: 0.5,
                ..Grade::default()
            },
            Grade {
                contrast: 1.2,
                ..Grade::default()
            },
            Grade {
                temp: 0.1,
                ..Grade::default()
            },
            Grade {
                tint: 0.1,
                ..Grade::default()
            },
            Grade {
                gamma: [1.0, 1.0, 1.1],
                ..Grade::default()
            },
            Grade {
                curve_g: vec![[0.5, 0.6]],
                ..Grade::default()
            },
        ] {
            assert_eq!(kinds(g), [table]);
        }
        let grey = Grade {
            saturation: 0.0,
            ..Grade::default()
        };
        assert_eq!(kinds(grey.clone()), [saturation]);
        // Saturation alone works on 0..1, clipped by the cube.
        let st = stages(&grey, None);
        let c = [0.8, 0.4, 0.2];
        assert!(near(apply(&st, c), grade_rgb(&grey, c), 1e-12));
    }

    fn curve(points: &[[f64; 2]]) -> Curve {
        Curve::new(points).unwrap()
    }

    #[test]
    fn curves_are_monotone_cubics_that_never_overshoot() {
        // One point opens the middle; the ends are implied. By hand from Fritsch-Carlson with
        // SciPy's slopes: 1.4, 0.96 and 0.6 at x = 0, 0.5, 1.
        let c = curve(&[[0.5, 0.6]]);
        assert!((c.at(0.25) - 0.3275).abs() < 1e-12, "{}", c.at(0.25));
        assert_eq!((c.at(0.0), c.at(0.5), c.at(1.0)), (0.0, 0.6, 1.0));
        // Outside 0..1 the ends hold.
        assert_eq!((c.at(-0.3), c.at(1.7)), (0.0, 1.0));
        // Rising points, however steep, give a rising curve within their values.
        let steep = curve(&[[0.4, 0.1], [0.45, 0.9]]);
        let mut last = -1.0;
        for k in 0..=10_000 {
            let v = steep.at(k as f64 / 10_000.0);
            assert!(v >= last && (0.0..=1.0).contains(&v));
            last = v;
        }
        // Points that turn: between two points the curve stays between their values.
        let zig = curve(&[[0.0, 0.2], [0.3, 0.9], [0.31, 0.1], [0.7, 0.8], [1.0, 0.5]]);
        let x = [0.0, 0.3, 0.31, 0.7, 1.0];
        let y: [f64; 5] = [0.2, 0.9, 0.1, 0.8, 0.5];
        for k in 0..4 {
            for j in 0..=100 {
                let v = zig.at(x[k] + (x[k + 1] - x[k]) * j as f64 / 100.0);
                assert!(v >= y[k].min(y[k + 1]) - 1e-12 && v <= y[k].max(y[k + 1]) + 1e-12);
            }
        }
        // Two points (both ends given) are a straight line.
        let line = curve(&[[0.0, 0.1], [1.0, 0.9]]);
        assert!((line.at(0.5) - 0.5).abs() < 1e-12);
        assert!(Curve::new(&[]).is_none());
    }

    #[test]
    fn wheels_are_one_asc_cdl() {
        let g = Grade {
            lift: [0.05, -0.02, 0.1],
            gamma: [1.2, 0.8, 2.0],
            gain: [1.1, 0.9, 1.3],
            ..Grade::default()
        };
        let p = Prepared::new(&g);
        for i in 0..3 {
            let (slope, offset, power) = (g.gain[i] - g.lift[i], g.lift[i], 1.0 / g.gamma[i]);
            for k in 0..=20 {
                let v = k as f64 / 20.0;
                // OCIO's no-clamp style: below 0 the power is not applied.
                let sop = v * slope + offset;
                let cdl = if sop > 0.0 { sop.powf(power) } else { sop };
                assert!((p.channel(i, v) - cdl).abs() < 1e-12);
            }
        }
        // Black goes to lift and white to gain while gamma is 1; gamma 2 lifts a quarter to half.
        let one = |g: Grade, v: f64| Prepared::new(&g).channel(0, v);
        let lift = Grade {
            lift: [0.1; 3],
            ..Grade::default()
        };
        assert!((one(lift.clone(), 0.0) - 0.1).abs() < 1e-12);
        assert!((one(lift, 1.0) - 1.0).abs() < 1e-12);
        let gain = Grade {
            gain: [0.8; 3],
            ..Grade::default()
        };
        assert!((one(gain.clone(), 1.0) - 0.8).abs() < 1e-12 && one(gain, 0.0) == 0.0);
        let gamma = Grade {
            gamma: [2.0; 3],
            ..Grade::default()
        };
        assert!((one(gamma, 0.25) - 0.5).abs() < 1e-12);
    }

    /// The stages applied in exact arithmetic: tables linear, cubes trilinear (exact for the
    /// linear saturation, and the LUT's own sampling on its own grid), clipped as `lut3d` does.
    fn apply(stages: &[Stage], rgb: [f64; 3]) -> [f64; 3] {
        let mut c = rgb;
        for s in stages {
            c = match s {
                Stage::Table(t) => [0, 1, 2].map(|i| {
                    let x = c[i].clamp(0.0, 1.0) * (t.len() - 1) as f64;
                    let k = (x.floor() as usize).min(t.len() - 2);
                    let f = x - k as f64;
                    t[k][i] * (1.0 - f) + t[k + 1][i] * f
                }),
                Stage::Cube { size, table } => Cube {
                    size: *size,
                    three_d: true,
                    domain_min: [0.0; 3],
                    domain_max: [1.0; 3],
                    table: table.clone(),
                }
                .sample(c)
                .map(|v| v.clamp(0.0, 1.0)),
            };
        }
        c
    }

    #[test]
    fn looks_are_the_grade_and_the_lut() {
        let mut text = String::from("LUT_3D_SIZE 5\n");
        for b in 0..5 {
            for g in 0..5 {
                for r in 0..5 {
                    let v = |x: i32| (f64::from(x) / 4.0).powf(0.7);
                    text.push_str(&format!("{} {} {}\n", v(b), v(g) * 0.9, v(r)));
                }
            }
        }
        let film = parse_cube(&text).unwrap();
        let wheels = Grade {
            contrast: 2.0,
            saturation: 0.6,
            lift: [-0.03, 0.0, 0.04],
            gamma: [1.1, 1.0, 0.9],
            gain: [1.2, 1.0, 0.92],
            curve_r: vec![[0.3, 0.1], [0.35, 0.8]],
            ..Grade::default()
        };
        for (g, lut) in [
            (wheels.clone(), None),
            (wheels.clone(), Some((&film, 0.7))),
            (
                Grade {
                    saturation: 1.0,
                    ..wheels.clone()
                },
                Some((&film, 1.0)),
            ),
            // Grades without wheels or curves, strong and ordinary, and a LUT alone.
            (old_grades()[2].clone(), None),
            (old_grades()[1].clone(), Some((&film, 0.5))),
            (Grade::default(), Some((&film, 0.8))),
        ] {
            let st = stages(&g, lut);
            assert_eq!(st[0].is_table(), !channels_neutral(&g));
            assert_eq!(
                st.len(),
                usize::from(!channels_neutral(&g))
                    + usize::from(g.saturation != 1.0)
                    + usize::from(lut.is_some())
            );
            let mut worst: f64 = 0.0;
            for r in (0..=255).step_by(5) {
                for gg in (0..=255).step_by(7) {
                    for b in (0..=255).step_by(11) {
                        let c = [r, gg, b].map(|v| v as f64 / 255.0);
                        let (got, want) = (apply(&st, c), look_rgb(&g, lut, c));
                        for i in 0..3 {
                            worst = worst.max((got[i] - want[i]).abs() * 255.0);
                        }
                    }
                }
            }
            // Away from the table's points the steep curve is bent between them: a few
            // hundredths of a level in this coarse check.
            assert!(worst < 0.1, "off by {worst} levels");
        }
        // The LUT stage is the LUT's own grid; a one-dimensional LUT becomes a table.
        let st = stages(&wheels, Some((&film, 1.0)));
        assert!(matches!(&st[2], Stage::Cube { size: 5, .. }));
        let one_d = parse_cube("LUT_1D_SIZE 2\n0 0 0\n0.5 1 1\n").unwrap();
        assert!(stages(&wheels, Some((&one_d, 1.0)))[2].is_table());
        // Text that FFmpeg reads: a 1D table of 65,536 lines.
        let t = st[0].text();
        assert!(t.starts_with("TITLE \"cinecut look\"\nLUT_1D_SIZE 65536\n"));
        assert_eq!(t.lines().count(), 2 + TABLE_SIZE);
    }
}
