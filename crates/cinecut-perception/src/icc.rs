//! Colours of pictures: what an embedded ICC profile, a `colr nclx` box (HEIF, AVIF), the
//! colour description of a coded stream, or PNG's `cICP`, `gAMA` and `cHRM` say; and the exact
//! arithmetic that turns such values into sRGB values.
//!
//! Each channel goes to linear light by its curve, through a 3x3 matrix to XYZ relative to D50
//! (the profile connection space: the colorants of a profile are adapted to it already, other
//! descriptions are adapted to it by Bradford's transform here), from there to linear sRGB, is
//! clipped to 0..1 and encoded by sRGB's curve. Profiles made of tables (`A2B0`) are read by
//! their matrix and curves when they have them; otherwise they are taken as sRGB, and their name
//! says so. A profile is untrusted data: offsets, sizes and counts are checked, and names are
//! cleaned before anyone sees them.
//!
//! Pictures described as video is (H.273 code points) are read as Cinecut reads footage with
//! the same description: the transfers of BT.709, BT.601 and BT.2020 (SDR) give sRGB values
//! as they are, and BT.601's primaries are taken as BT.709's; wider primaries (Display P3,
//! BT.2020) are converted. PQ and HLG pictures are tone-mapped as HDR footage is: to linear
//! light with 100 cd/m² as 1 (HLG through BT.2100's OOTF for a display of 1,000 cd/m²), to
//! BT.709's primaries, Hable's curve on the largest component up to the picture's peak (its
//! content light level, else 1,000 cd/m²), and BT.709's curve.
//!
//! Only `libm` reaches pixels, so the results are the same on every platform.

use libm::{exp, pow};

/// Bytes of a profile read, at most.
pub const MAX_PROFILE: usize = 4 << 20;
/// Tags of a profile, at most.
const MAX_TAGS: usize = 256;
/// Entries of a curve's table, at most.
const MAX_CURVE: usize = 65_536;
/// Characters of a profile's name shown, at most.
const MAX_NAME: usize = 64;

/// The white of the profile connection space, as ICC profiles store it.
const D50: [f64; 3] = [0.964_202_880_859_375, 1.0, 0.824_905_395_507_812_5];
/// CIE D65 as chromaticities (BT.709, sRGB, Display P3, BT.2020).
const D65_XY: (f64, f64) = (0.3127, 0.3290);
const SRGB_XY: [(f64, f64); 3] = [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)];

/// A colour description of coded video (H.273 code points).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nclx {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

/// How encoded values become linear light.
#[derive(Debug, Clone, PartialEq)]
pub enum Curve {
    /// `x^g`.
    Gamma(f64),
    /// An ICC parametric curve: its type (0 to 4) and parameters `g, a, b, c, d, e, f`.
    Para(u16, [f64; 7]),
    /// Samples at equal steps of 0..1, joined by straight lines.
    Table(Vec<f64>),
    /// IEC 61966-2-1.
    Srgb,
    /// SMPTE ST 2084, in units of 100 cd/m².
    Pq,
    /// The inverse of HLG's OETF (BT.2100): scene light 0..1.
    Hlg,
}

impl Curve {
    /// Linear light of the encoded value `x` (0..1).
    pub fn eval(&self, x: f64) -> f64 {
        let x = unit(x);
        match self {
            Curve::Gamma(g) => pow(x, *g),
            Curve::Para(kind, [g, a, b, c, d, e, f]) => {
                let p = |v: f64| pow(v.max(0.0), *g);
                match kind {
                    0 => pow(x, *g),
                    1 if a * x + b >= 0.0 => p(a * x + b),
                    1 => 0.0,
                    2 if a * x + b >= 0.0 => p(a * x + b) + c,
                    2 => *c,
                    3 if x >= *d => p(a * x + b),
                    3 => c * x,
                    _ if x >= *d => p(a * x + b) + e,
                    _ => c * x + f,
                }
            }
            Curve::Table(t) => {
                let n = t.len();
                if n < 2 {
                    return x;
                }
                let p = x * (n - 1) as f64;
                let i = (p as usize).min(n - 2);
                t[i] + (t[i + 1] - t[i]) * (p - i as f64)
            }
            Curve::Srgb => srgb_to_linear(x),
            Curve::Pq => {
                let (m1, m2) = (2610.0 / 16_384.0, 2523.0 / 32.0);
                let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 128.0, 2392.0 / 128.0);
                let e = pow(x, 1.0 / m2);
                pow((e - c1).max(0.0) / (c2 - c3 * e), 1.0 / m1) * 100.0
            }
            Curve::Hlg => {
                let (a, b, c) = (0.178_832_77, 0.284_668_92, 0.559_910_73);
                if x <= 0.5 {
                    x * x / 3.0
                } else {
                    (exp((x - c) / a) + b) / 12.0
                }
            }
        }
    }
}

/// `x` within 0..1, NaN as 0 (what a hostile profile may make).
fn unit(x: f64) -> f64 {
    if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) }
}

fn srgb_to_linear(x: f64) -> f64 {
    if x <= 0.04045 {
        x / 12.92
    } else {
        pow((x + 0.055) / 1.055, 2.4)
    }
}

/// sRGB's curve: linear light (0..1) to the encoded value.
pub fn linear_to_srgb(l: f64) -> f64 {
    let l = unit(l);
    if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * pow(l, 1.0 / 2.4) - 0.055
    }
}

/// BT.709's curve: linear light (0..1) to the encoded value.
fn linear_to_bt709(l: f64) -> f64 {
    let l = unit(l);
    if l < 0.018 {
        4.5 * l
    } else {
        1.099 * pow(l, 0.45) - 0.099
    }
}

type M3 = [[f64; 3]; 3];

const IDENTITY: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn mul(a: &M3, b: &M3) -> M3 {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    m
}

fn apply(m: &M3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

fn invert(m: &M3) -> Option<M3> {
    let c = |i: usize, j: usize| {
        let (i1, i2) = ((i + 1) % 3, (i + 2) % 3);
        let (j1, j2) = ((j + 1) % 3, (j + 2) % 3);
        m[i1][j1] * m[i2][j2] - m[i1][j2] * m[i2][j1]
    };
    let det = m[0][0] * c(0, 0) + m[0][1] * c(0, 1) + m[0][2] * c(0, 2);
    if !det.is_finite() || det.abs() < 1e-9 {
        return None;
    }
    let mut r = [[0.0; 3]; 3];
    for (i, row) in r.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = c(j, i) / det;
        }
    }
    r.iter().flatten().all(|v| v.is_finite()).then_some(r)
}

fn xy_to_xyz((x, y): (f64, f64)) -> [f64; 3] {
    [x / y, 1.0, (1.0 - x - y) / y]
}

/// Bradford's transform from white `from` to white `to` (XYZ).
fn bradford(from: [f64; 3], to: [f64; 3]) -> M3 {
    const B: M3 = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    let back = invert(&B).unwrap_or(IDENTITY);
    let (s, d) = (apply(&B, from), apply(&B, to));
    let diag = [
        [d[0] / s[0], 0.0, 0.0],
        [0.0, d[1] / s[1], 0.0],
        [0.0, 0.0, d[2] / s[2]],
    ];
    mul(&back, &mul(&diag, &B))
}

/// Linear RGB of primaries `rgb` and white `white` (chromaticities) to XYZ of that white.
fn rgb_to_xyz(rgb: [(f64, f64); 3], white: (f64, f64)) -> Option<M3> {
    let ok = |(x, y): (f64, f64)| x > 0.0 && y > 0.0 && x + y <= 1.0;
    if !rgb.iter().all(|&p| ok(p)) || !ok(white) {
        return None;
    }
    let p = rgb.map(xy_to_xyz);
    let cols: M3 = [
        [p[0][0], p[1][0], p[2][0]],
        [p[0][1], p[1][1], p[2][1]],
        [p[0][2], p[1][2], p[2][2]],
    ];
    let s = apply(&invert(&cols)?, xy_to_xyz(white));
    Some([0, 1, 2].map(|i| [0, 1, 2].map(|j| cols[i][j] * s[j])))
}

/// The same relative to D50, as a profile made from them states it.
fn to_d50(rgb: [(f64, f64); 3], white: (f64, f64)) -> Option<M3> {
    let m = rgb_to_xyz(rgb, white)?;
    Some(mul(&bradford(xy_to_xyz(white), D50), &m))
}

/// sRGB's linear RGB to XYZ (D50).
fn srgb_d50() -> M3 {
    to_d50(SRGB_XY, D65_XY).unwrap_or(IDENTITY)
}

/// Primaries, white and name of an H.273 code point (BT.709 for unknown ones).
fn primaries(code: u16) -> ([(f64, f64); 3], (f64, f64), &'static str) {
    let d65 = D65_XY;
    match code {
        4 => (
            [(0.67, 0.33), (0.21, 0.71), (0.14, 0.08)],
            (0.310, 0.316),
            "BT.470 M",
        ),
        5 => ([(0.64, 0.33), (0.29, 0.60), (0.15, 0.06)], d65, "BT.601"),
        6 | 7 => (
            [(0.630, 0.340), (0.310, 0.595), (0.155, 0.070)],
            d65,
            "BT.601",
        ),
        8 => (
            [(0.681, 0.319), (0.243, 0.692), (0.145, 0.049)],
            (0.310, 0.316),
            "film",
        ),
        9 => (
            [(0.708, 0.292), (0.170, 0.797), (0.131, 0.046)],
            d65,
            "BT.2020",
        ),
        11 => (
            [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)],
            (0.314, 0.351),
            "DCI-P3",
        ),
        12 => (
            [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)],
            d65,
            "Display P3",
        ),
        22 => (
            [(0.630, 0.340), (0.295, 0.605), (0.155, 0.077)],
            d65,
            "EBU 3213",
        ),
        _ => (SRGB_XY, d65, "BT.709"),
    }
}

/// The tone mapping of an HDR picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hdr {
    /// HLG: BT.2100's OOTF for a display of 1,000 cd/m² comes first.
    pub hlg: bool,
    /// The brightest the picture gets, in units of 100 cd/m².
    pub peak: f64,
}

/// How a picture's values are to be read.
#[derive(Debug, Clone, PartialEq)]
pub struct Colour {
    /// Per channel: red, green, blue (grey pictures have the same curve thrice).
    pub curves: [Curve; 3],
    /// Linear RGB to XYZ (D50).
    pub to_xyz: M3,
    pub hdr: Option<Hdr>,
    /// What to call it where it is not sRGB.
    pub name: Option<String>,
    /// It is read as sRGB, not as it says (a profile of tables, of another kind of data).
    pub approximate: bool,
}

impl Colour {
    /// sRGB, as pictures without a description are read.
    pub fn srgb() -> Colour {
        Colour {
            curves: [Curve::Srgb, Curve::Srgb, Curve::Srgb],
            to_xyz: srgb_d50(),
            hdr: None,
            name: None,
            approximate: false,
        }
    }

    /// A description that is read as sRGB, named `name` (what it is and why it is not read).
    pub fn srgb_named(name: String) -> Colour {
        Colour {
            name: Some(name),
            approximate: true,
            ..Colour::srgb()
        }
    }

    /// Adobe RGB (1998), as cameras state it in EXIF when they embed no profile.
    pub fn adobe_rgb() -> Colour {
        let g = Curve::Gamma(563.0 / 256.0);
        Colour {
            curves: [g.clone(), g.clone(), g],
            to_xyz: to_d50([(0.64, 0.33), (0.21, 0.71), (0.15, 0.06)], D65_XY)
                .unwrap_or_else(srgb_d50),
            hdr: None,
            name: Some("Adobe RGB (1998)".into()),
            approximate: false,
        }
    }

    /// What an H.273 description says. `peak`: the brightest the picture gets in cd/m², when
    /// the file says (content light level).
    pub fn from_nclx(n: &Nclx, peak: Option<f64>) -> Colour {
        // BT.601's primaries are taken as BT.709's, as footage's are.
        let code = match n.primaries {
            5..=7 => 1,
            p => p,
        };
        let (rgb, white, pname) = primaries(code);
        let wide = matches!(code, 4 | 8 | 9 | 11 | 12 | 22);
        let hdr = |hlg| Hdr {
            hlg,
            peak: peak.map_or(10.0, |p| p / 100.0).clamp(1.0, 100.0),
        };
        let (curve, tname, hdr) = match n.transfer {
            4 => (Curve::Gamma(2.2), Some("gamma 2.2"), None),
            5 => (Curve::Gamma(2.8), Some("gamma 2.8"), None),
            8 => (Curve::Gamma(1.0), Some("linear"), None),
            17 => (Curve::Gamma(2.6), Some("gamma 2.6"), None),
            16 => (Curve::Pq, Some("PQ"), Some(hdr(false))),
            18 => (Curve::Hlg, Some("HLG"), Some(hdr(true))),
            _ => (Curve::Srgb, None, None),
        };
        let name = match (wide, tname) {
            (false, None) => None,
            (false, Some(t)) => Some(t.to_string()),
            (true, None) => Some(pname.to_string()),
            (true, Some(t)) => Some(format!("{pname} {t}")),
        };
        Colour {
            curves: [curve.clone(), curve.clone(), curve],
            to_xyz: to_d50(rgb, white).unwrap_or_else(srgb_d50),
            hdr,
            name,
            approximate: false,
        }
    }

    /// What PNG's `gAMA` (the encoding exponent times 100,000) and `cHRM` (white, red, green
    /// and blue chromaticities times 100,000) say. A `gAMA` within 1 % of 1/2.2 (45,455) with
    /// sRGB's primaries, or with no `cHRM`, is sRGB: that is the number writers put for sRGB,
    /// beside its chunk (as PNG asks, for decoders that do not know it) or alone, and macOS reads
    /// it so. With other primaries the gamma stated is taken as it is, as every other gamma.
    pub fn from_png(gama: Option<u32>, chrm: Option<[u32; 8]>) -> Colour {
        let mut c = Colour::srgb();
        let mut name = Vec::new();
        if let Some(v) = chrm {
            let xy = |i: usize| (f64::from(v[2 * i]) / 1e5, f64::from(v[2 * i + 1]) / 1e5);
            if let Some(m) = to_d50([xy(1), xy(2), xy(3)], xy(0)) {
                c.to_xyz = m;
                name.push("PNG chromaticities".to_string());
            }
        }
        if let Some(g) = gama.filter(|&g| g > 0) {
            let exponent = 100_000.0 / f64::from(g);
            let srgb = (f64::from(g) / 45_455.0 - 1.0).abs() <= 0.01 && c.is_srgb();
            if (0.2..=5.0).contains(&exponent) && !srgb {
                let curve = Curve::Gamma(exponent);
                c.curves = [curve.clone(), curve.clone(), curve];
                name.insert(0, format!("gamma {exponent:.2}"));
            }
        }
        if !name.is_empty() {
            c.name = Some(name.join(", "));
        }
        c
    }

    /// What an ICC profile says. A profile that cannot be read at all is an error; one that is
    /// read only in part (tables, another kind of data) is taken as sRGB and named so.
    pub fn from_icc(data: &[u8]) -> Result<Colour, String> {
        let p = Profile::parse(data)?;
        let name = p.name.clone().unwrap_or_else(|| "unnamed profile".into());
        let taken = |why: &str| Colour::srgb_named(format!("{name} ({why}, read as sRGB)"));
        match &p.space {
            b"RGB " => {
                let curves = [b"rTRC", b"gTRC", b"bTRC"].map(|t| p.curve(t));
                let cols = [b"rXYZ", b"gXYZ", b"bXYZ"].map(|t| p.xyz(t));
                let ([Some(r), Some(g), Some(b)], [Some(x), Some(y), Some(z)]) = (curves, cols)
                else {
                    return Ok(taken("a profile of tables"));
                };
                let m = [[x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]];
                if invert(&m).is_none() {
                    return Ok(taken("colorants that cannot be inverted"));
                }
                Ok(Colour {
                    curves: [r, g, b],
                    to_xyz: m,
                    hdr: None,
                    name: Some(name),
                    approximate: false,
                })
            }
            b"GRAY" => match p.curve(b"kTRC") {
                Some(k) => Ok(Colour {
                    curves: [k.clone(), k.clone(), k],
                    to_xyz: srgb_d50(),
                    hdr: None,
                    name: Some(name),
                    approximate: false,
                }),
                None => Ok(taken("a profile of tables")),
            },
            _ => Ok(taken("not an RGB or grey profile")),
        }
    }

    /// The exact conversion to sRGB; none for sRGB itself and what is read as sRGB.
    fn exact(&self) -> Option<Exact> {
        if self.approximate || *self == Colour::srgb() {
            return None;
        }
        let from_xyz = invert(&srgb_d50())?;
        Some(Exact {
            curves: self.curves.clone(),
            matrix: mul(&from_xyz, &self.to_xyz),
            hdr: self.hdr,
        })
    }

    /// The largest difference, in 8-bit levels, between reading values by this description and
    /// taking them as sRGB.
    #[cfg(test)]
    fn difference_from_srgb(&self) -> f64 {
        (self.exact()).map_or(0.0, |t| differences(&t).fold(0.0, f64::max))
    }

    /// True when reading values by this description moves none of them by a whole 8-bit level
    /// from sRGB, near black included: such pictures keep their values untouched. sRGB profiles
    /// differ by their rounded colorants, which the toe of sRGB's curve (x12.92) enlarges where a
    /// pure colour's other channels are near 0: by 0.11 levels with colorants adapted here, 0.33
    /// with the 4-place ones most JPEGs carry (HP's "sRGB IEC61966-2.1"), 0.34 with 7-place
    /// reference values, 0.49 with macOS's profile. The nearest descriptions that are not sRGB
    /// stay far out: sRGB's primaries with a pure gamma of 2.2 by 8.5 levels, with BT.709's
    /// curve by 15.9, Display P3 by 112, Adobe RGB (1998) by 143. Other descriptions are told at
    /// their first difference.
    pub fn is_srgb(&self) -> bool {
        self.hdr.is_none()
            && (self.exact()).is_none_or(|t| differences(&t).all(|d| d < SRGB_LEVELS))
    }

    /// The conversion of values to sRGB values, as tables; `None` when they are sRGB values.
    pub fn transform(&self) -> Option<Transform> {
        if self.is_srgb() {
            return None;
        }
        Some(Transform::new(&self.exact()?))
    }
}

/// The difference, in 8-bit levels, under which a description is taken as sRGB
/// ([`Colour::is_srgb`]).
const SRGB_LEVELS: f64 = 1.0;

/// The differences, in 8-bit levels, between reading values by `t` and taking them as sRGB:
/// first where descriptions differ most (pure colours, a dark and a middle grey), then over a
/// grid of colours and every grey.
fn differences(t: &Exact) -> impl Iterator<Item = f64> + '_ {
    let steps = 16;
    let first = [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.2; 3],
        [0.5; 3],
    ];
    let grid = (0..=steps).flat_map(move |r| {
        (0..=steps).flat_map(move |g| {
            (0..=steps).map(move |b| [r, g, b].map(|k| f64::from(k) / f64::from(steps)))
        })
    });
    let greys = (0..=255).map(|k| [f64::from(k) / 255.0; 3]);
    first.into_iter().chain(grid).chain(greys).map(|v| {
        let o = t.convert(v);
        (0..3)
            .map(|i| (o[i] - v[i]).abs() * 255.0)
            .fold(0.0, f64::max)
    })
}

/// The conversion by the exact arithmetic.
struct Exact {
    curves: [Curve; 3],
    /// Linear source RGB to linear sRGB (BT.709).
    matrix: M3,
    hdr: Option<Hdr>,
}

impl Exact {
    fn convert(&self, v: [f64; 3]) -> [f64; 3] {
        let mut l = [0, 1, 2].map(|i| self.curves[i].eval(v[i]));
        if self.hdr.is_some_and(|h| h.hlg) {
            l = hlg_ootf(l);
        }
        let mut o = apply(&self.matrix, l);
        match self.hdr {
            Some(h) => {
                o = tone_map(o, h.peak);
                o.map(linear_to_bt709)
            }
            None => o.map(linear_to_srgb),
        }
    }
}

/// BT.2100's OOTF for HLG on a display of 1,000 cd/m² (gamma 1.2), in units of 100 cd/m².
fn hlg_ootf(e: [f64; 3]) -> [f64; 3] {
    let y = 0.2627 * e[0] + 0.6780 * e[1] + 0.0593 * e[2];
    let k = 10.0 * pow(y.max(0.0), 0.2);
    e.map(|c| c * k)
}

fn hable(x: f64) -> f64 {
    let (a, b, c, d, e, f) = (0.15, 0.50, 0.10, 0.20, 0.02, 0.30);
    (x * (x * a + b * c) + d * e) / (x * (x * a + b) + d * f) - e / f
}

/// FFmpeg's `tonemap=hable:desat=0`: the largest component through Hable's curve scaled to the
/// peak, the others in proportion.
fn tone_map(v: [f64; 3], peak: f64) -> [f64; 3] {
    let sig = v[0].max(v[1]).max(v[2]).max(1e-6);
    let mapped = hable(sig) / hable(peak);
    v.map(|c| c * mapped / sig)
}

/// Intervals of the tables of a [`Transform`].
const STEPS: usize = 1 << 14;

/// The conversion of a picture's values to sRGB values (each 0..1) by tables: curves sampled at
/// 16,385 points and joined by straight lines (within a thousandth of an 8-bit level of the
/// exact curves), the matrix exact.
#[derive(Debug, Clone)]
pub struct Transform {
    decode: [Vec<f32>; 3],
    matrix: [[f32; 3]; 3],
    hdr: Option<Hdr>,
    encode: Vec<f32>,
}

/// Values of a curve at the points of a table; what a hostile profile makes of no number or a
/// huge one is bounded, so that nothing later becomes NaN.
fn table(f: impl Fn(f64) -> f64) -> Vec<f32> {
    (0..=STEPS)
        .map(|i| {
            let v = f(i as f64 / STEPS as f64);
            if v.is_finite() {
                v.clamp(-1e4, 1e4) as f32
            } else {
                0.0
            }
        })
        .collect()
}

#[inline]
fn look(t: &[f32], x: f32) -> f32 {
    let p = if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) } * STEPS as f32;
    let i = (p as usize).min(STEPS - 1);
    t[i] + (t[i + 1] - t[i]) * (p - i as f32)
}

impl Transform {
    fn new(e: &Exact) -> Transform {
        Transform {
            decode: [0, 1, 2].map(|i| table(|x| e.curves[i].eval(x))),
            matrix: e.matrix.map(|r| r.map(|v| v as f32)),
            hdr: e.hdr,
            encode: table(if e.hdr.is_some() {
                linear_to_bt709
            } else {
                linear_to_srgb
            }),
        }
    }

    /// Converts each pixel of `px` (`channels` values each, at least 3: red, green, blue, each
    /// 0..1) in place; a fourth value (alpha) is kept.
    pub fn apply(&self, px: &mut [f32], channels: usize) {
        let m = &self.matrix;
        for p in px.chunks_exact_mut(channels.max(3)) {
            let mut l = [0, 1, 2].map(|i| look(&self.decode[i], p[i]));
            if self.hdr.is_some_and(|h| h.hlg) {
                let y = 0.2627 * l[0] + 0.6780 * l[1] + 0.0593 * l[2];
                let k = (10.0 * pow(f64::from(y.max(0.0)), 0.2)) as f32;
                l = l.map(|c| c * k);
            }
            let mut o = [0, 1, 2].map(|i| m[i][0] * l[0] + m[i][1] * l[1] + m[i][2] * l[2]);
            if let Some(h) = self.hdr {
                let sig = o[0].max(o[1]).max(o[2]).max(1e-6);
                let mapped = (hable(f64::from(sig)) / hable(h.peak)) as f32;
                o = o.map(|c| c * mapped / sig);
            }
            for i in 0..3 {
                p[i] = look(&self.encode, o[i]);
            }
        }
    }
}

/// The tags of an ICC profile that matter here.
struct Profile<'a> {
    data: &'a [u8],
    space: [u8; 4],
    name: Option<String>,
    tags: Vec<([u8; 4], usize, usize)>,
}

fn be32(b: &[u8], i: usize) -> Option<u32> {
    let s = b.get(i..i.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn be16(b: &[u8], i: usize) -> Option<u16> {
    let s = b.get(i..i.checked_add(2)?)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn s15(b: &[u8], i: usize) -> Option<f64> {
    be32(b, i).map(|v| f64::from(v as i32) / 65_536.0)
}

/// Printable characters only, whitespace collapsed, at most 64 of them.
pub fn clean_name(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut n = 0;
    for c in s.chars() {
        if n >= MAX_NAME {
            break;
        }
        let c = if c.is_control() || c.is_whitespace() {
            ' '
        } else {
            c
        };
        if c == ' ' && (out.is_empty() || out.ends_with(' ')) {
            continue;
        }
        out.push(c);
        n += 1;
    }
    let out = out.trim_end().to_string();
    (!out.is_empty()).then_some(out)
}

impl<'a> Profile<'a> {
    fn parse(data: &'a [u8]) -> Result<Profile<'a>, String> {
        let bad = || "a damaged colour profile".to_string();
        if data.len() > MAX_PROFILE {
            return Err("a colour profile larger than 4 MB".into());
        }
        let size = be32(data, 0).ok_or_else(bad)? as usize;
        if size < 132 || data.get(36..40) != Some(b"acsp".as_slice()) {
            return Err(bad());
        }
        let data = &data[..size.min(data.len())];
        let space = data
            .get(16..20)
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
            .ok_or_else(bad)?;
        let count = be32(data, 128).ok_or_else(bad)? as usize;
        if count > MAX_TAGS {
            return Err(bad());
        }
        let mut tags = Vec::new();
        for i in 0..count {
            let at = 132 + 12 * i;
            let sig = data
                .get(at..at + 4)
                .and_then(|s| <[u8; 4]>::try_from(s).ok())
                .ok_or_else(bad)?;
            let off = be32(data, at + 4).ok_or_else(bad)? as usize;
            let len = be32(data, at + 8).ok_or_else(bad)? as usize;
            if off.checked_add(len).is_some_and(|end| end <= data.len()) {
                tags.push((sig, off, len));
            }
        }
        let mut p = Profile {
            data,
            space,
            name: None,
            tags,
        };
        p.name = p.description();
        Ok(p)
    }

    fn tag(&self, sig: &[u8; 4]) -> Option<&'a [u8]> {
        let &(_, off, len) = self.tags.iter().find(|t| &t.0 == sig)?;
        self.data.get(off..off + len)
    }

    fn xyz(&self, sig: &[u8; 4]) -> Option<[f64; 3]> {
        let t = self.tag(sig)?;
        if t.get(..4)? != b"XYZ " {
            return None;
        }
        Some([s15(t, 8)?, s15(t, 12)?, s15(t, 16)?])
    }

    fn curve(&self, sig: &[u8; 4]) -> Option<Curve> {
        let t = self.tag(sig)?;
        match t.get(..4)? {
            b"curv" => match be32(t, 8)? as usize {
                0 => Some(Curve::Gamma(1.0)),
                1 => {
                    let g = f64::from(be16(t, 12)?) / 256.0;
                    (g > 0.0).then_some(Curve::Gamma(g))
                }
                n if n <= MAX_CURVE => {
                    let v: Option<Vec<f64>> = (0..n)
                        .map(|i| be16(t, 12 + 2 * i).map(|x| f64::from(x) / 65_535.0))
                        .collect();
                    Some(Curve::Table(v?))
                }
                _ => None,
            },
            b"para" => {
                let kind = be16(t, 8)?;
                let n = [1, 3, 4, 5, 7].get(usize::from(kind)).copied()?;
                let mut p = [0.0; 7];
                for (i, v) in p.iter_mut().enumerate().take(n) {
                    *v = s15(t, 12 + 4 * i)?;
                }
                (p[0] > 0.0).then_some(Curve::Para(kind, p))
            }
            _ => None,
        }
    }

    fn description(&self) -> Option<String> {
        let t = self.tag(b"desc")?;
        match t.get(..4)? {
            b"desc" => {
                let n = (be32(t, 8)? as usize).min(t.len().saturating_sub(12));
                let s: String = t
                    .get(12..12 + n)?
                    .iter()
                    .take_while(|&&b| b != 0)
                    .map(|&b| if b.is_ascii() { b as char } else { '?' })
                    .collect();
                clean_name(&s)
            }
            b"mluc" => {
                let records = (be32(t, 8)? as usize).min(64);
                let size = be32(t, 12)? as usize;
                if size < 12 {
                    return None;
                }
                let pick = (0..records)
                    .find(|&i| t.get(16 + i * size..16 + i * size + 4) == Some(b"enUS"))
                    .unwrap_or(0);
                let r = 16 + pick * size;
                let len = (be32(t, r + 4)? as usize).min(512);
                let off = be32(t, r + 8)? as usize;
                let raw = t.get(off..off.checked_add(len)?)?;
                let units: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                clean_name(&String::from_utf16_lossy(&units))
            }
            _ => None,
        }
    }
}

/// Weights of red and blue in luma (`Kr`, `Kb`) for an H.273 matrix; `None` for the identity
/// (GBR) and YCgCo, which are not of this kind. Unknown and unspecified ones are BT.601's.
pub fn luma_weights(matrix: u16, primaries_code: u16) -> Option<(f64, f64)> {
    match matrix {
        0 | 8 => None,
        1 => Some((0.2126, 0.0722)),
        4 => Some((0.30, 0.11)),
        7 => Some((0.212, 0.087)),
        9 | 10 => Some((0.2627, 0.0593)),
        12 | 13 => {
            // From the primaries: each one's luminance relative to its white.
            let (rgb, white, _) = primaries(primaries_code);
            let m = rgb_to_xyz(rgb, white)?;
            Some((m[1][0], m[1][2]))
        }
        _ => Some((0.299, 0.114)),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn fixed(v: f64) -> [u8; 4] {
        ((v * 65_536.0).round() as i32).to_be_bytes()
    }

    fn colorants(rgb: [(f64, f64); 3], white: (f64, f64)) -> Vec<([u8; 4], Vec<u8>)> {
        let m = to_d50(rgb, white).unwrap();
        [b"rXYZ", b"gXYZ", b"bXYZ"]
            .into_iter()
            .enumerate()
            .map(|(i, sig)| {
                let mut t = b"XYZ \0\0\0\0".to_vec();
                for row in &m {
                    t.extend_from_slice(&fixed(row[i]));
                }
                (*sig, t)
            })
            .collect()
    }

    fn para(p: &[f64]) -> Vec<u8> {
        let mut t = b"para\0\0\0\0".to_vec();
        let kind = [1, 3, 4, 5, 7].iter().position(|&n| n == p.len()).unwrap() as u16;
        t.extend_from_slice(&kind.to_be_bytes());
        t.extend_from_slice(&[0, 0]);
        for &v in p {
            t.extend_from_slice(&fixed(v));
        }
        t
    }

    fn desc(name: &str) -> Vec<u8> {
        let mut t = b"desc\0\0\0\0".to_vec();
        t.extend_from_slice(&(name.len() as u32 + 1).to_be_bytes());
        t.extend_from_slice(name.as_bytes());
        t.push(0);
        t
    }

    /// The bytes of a profile of `space` with `tags`.
    pub(crate) fn assemble(space: &[u8; 4], tags: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut p = vec![0u8; 128];
        p[8] = 4;
        p[12..16].copy_from_slice(b"mntr");
        p[16..20].copy_from_slice(space);
        p[20..24].copy_from_slice(b"XYZ ");
        p[36..40].copy_from_slice(b"acsp");
        p.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        let mut body = Vec::new();
        let start = 128 + 4 + 12 * tags.len();
        for (sig, data) in tags {
            p.extend_from_slice(sig);
            p.extend_from_slice(&((start + body.len()) as u32).to_be_bytes());
            p.extend_from_slice(&(data.len() as u32).to_be_bytes());
            body.extend_from_slice(data);
            body.resize(body.len().next_multiple_of(4), 0);
        }
        p.extend_from_slice(&body);
        let n = p.len() as u32;
        p[0..4].copy_from_slice(&n.to_be_bytes());
        p
    }

    /// A matrix/curve profile (version 4) of `rgb` and `white`, adapted to D50 by Bradford as
    /// profile makers do, with the parametric curve `curve` on each channel.
    pub(crate) fn profile(
        name: &str,
        rgb: [(f64, f64); 3],
        white: (f64, f64),
        curve: &[f64],
    ) -> Vec<u8> {
        let mut tags = colorants(rgb, white);
        for sig in [b"rTRC", b"gTRC", b"bTRC"] {
            tags.push((*sig, para(curve)));
        }
        tags.push((*b"desc", desc(name)));
        assemble(b"RGB ", &tags)
    }

    pub(crate) const SRGB_CURVE: [f64; 5] = [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045];
    pub(crate) const P3: [(f64, f64); 3] = [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)];
    pub(crate) const D65: (f64, f64) = D65_XY;

    #[test]
    fn display_p3_converts_exactly_and_clips() {
        let c = Colour::from_icc(&profile("Display P3", P3, D65, &SRGB_CURVE)).unwrap();
        assert_eq!(c.name.as_deref(), Some("Display P3"));
        let t = c.transform().expect("P3 is not sRGB");
        // Pure P3 red is outside sRGB: clipped per channel. Alpha is kept.
        let mut px = [1.0f32, 0.0, 0.0, 0.5, 0.5, 0.5, 0.5, 0.5];
        t.apply(&mut px, 4);
        assert!(
            (px[0] - 1.0).abs() < 1e-6 && px[1] == 0.0 && px[2] == 0.0,
            "{px:?}"
        );
        assert_eq!(px[3], 0.5);
        // Grey stays grey: both whites are D65.
        assert!(
            (px[4] - 0.5).abs() < 2e-4 && (px[5] - 0.5).abs() < 2e-4,
            "{px:?}"
        );
        // A colour inside sRGB: as the published P3 to sRGB matrix gives it.
        let mut q = [0.5f32, 0.4, 0.3];
        t.apply(&mut q, 3);
        let m = [
            [1.224_940_2, -0.224_940_2, 0.0],
            [-0.042_056_9, 1.042_056_9, 0.0],
            [-0.019_637_6, -0.078_636_1, 1.098_273_6],
        ];
        let want = apply(&m, [0.5, 0.4, 0.3].map(srgb_to_linear)).map(linear_to_srgb);
        for i in 0..3 {
            assert!(
                (f64::from(q[i]) - want[i]).abs() * 255.0 < 0.05,
                "{q:?} {want:?}"
            );
        }
    }

    /// A curve as a table of 1,024 entries, as Apple's and HP's sRGB profiles have it.
    fn table(f: impl Fn(f64) -> f64) -> Vec<u8> {
        let mut curv = b"curv\0\0\0\0".to_vec();
        curv.extend_from_slice(&1024u32.to_be_bytes());
        for i in 0..1024u32 {
            let v = f(f64::from(i) / 1023.0);
            curv.extend_from_slice(&((v * 65_535.0).round() as u16).to_be_bytes());
        }
        curv
    }

    /// A profile of the colorants `cols` (red, green, blue; D50, as stated) and `curve` on each
    /// channel.
    fn stated(cols: [[f64; 3]; 3], curve: &[u8]) -> Vec<u8> {
        let mut tags: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        for (sig, c) in [b"rXYZ", b"gXYZ", b"bXYZ"].into_iter().zip(cols) {
            let mut t = b"XYZ \0\0\0\0".to_vec();
            c.iter().for_each(|&v| t.extend_from_slice(&fixed(v)));
            tags.push((*sig, t));
        }
        for sig in [b"rTRC", b"gTRC", b"bTRC"] {
            tags.push((*sig, curve.to_vec()));
        }
        assemble(b"RGB ", &tags)
    }

    /// The colorants of HP's "sRGB IEC61966-2.1" (4 places), which most JPEGs carry.
    pub(crate) const SRGB_4_PLACES: [[f64; 3]; 3] = [
        [0.4361, 0.2225, 0.0139],
        [0.3851, 0.7169, 0.0971],
        [0.1431, 0.0606, 0.7141],
    ];

    #[test]
    fn srgb_profiles_of_any_maker_keep_values() {
        let c = Colour::from_icc(&profile("sRGB IEC61966-2.1", SRGB_XY, D65, &SRGB_CURVE)).unwrap();
        assert!(c.is_srgb() && c.transform().is_none());
        let mut tags = colorants(SRGB_XY, D65);
        for sig in [b"rTRC", b"gTRC", b"bTRC"] {
            tags.push((*sig, table(srgb_to_linear)));
        }
        let c = Colour::from_icc(&assemble(b"RGB ", &tags)).unwrap();
        assert!(c.is_srgb(), "{}", c.difference_from_srgb());
        assert_eq!(c.name.as_deref(), Some("unnamed profile"));
        // Colorants of 4 and 7 places, with the curve as a table and as parameters: their pure
        // colours are a third of a level from sRGB's near black, and they are sRGB.
        let seven = [
            [0.436_074_7, 0.222_504_5, 0.013_932_2],
            [0.385_064_9, 0.716_878_6, 0.097_104_5],
            [0.143_080_4, 0.060_616_9, 0.714_173_3],
        ];
        for (cols, places) in [(SRGB_4_PLACES, 4), (seven, 7)] {
            for curve in [table(srgb_to_linear), para(&SRGB_CURVE)] {
                let c = Colour::from_icc(&stated(cols, &curve)).unwrap();
                let d = c.difference_from_srgb();
                assert!(
                    c.is_srgb() && c.transform().is_none(),
                    "{places} places: {d}"
                );
                assert!((0.3..0.4).contains(&d), "{places} places: {d}");
            }
        }
        // The nearest descriptions that are not sRGB stay far out.
        let bt709 = |v: f64| {
            if v < 0.081 {
                v / 4.5
            } else {
                ((v + 0.099) / 1.099).powf(1.0 / 0.45)
            }
        };
        let display_p3 = profile("Display P3", P3, D65, &SRGB_CURVE);
        for (what, c, least) in [
            ("gamma 2.2", stated(SRGB_4_PLACES, &para(&[2.2])), 8.0),
            ("BT.709's curve", stated(SRGB_4_PLACES, &table(bt709)), 15.0),
            ("Display P3", display_p3, 100.0),
        ] {
            let c = Colour::from_icc(&c).unwrap();
            let d = c.difference_from_srgb();
            assert!(!c.is_srgb() && d > least, "{what}: {d}");
        }
        assert!(Colour::adobe_rgb().difference_from_srgb() > 100.0);
        // A PNG's gamma of 1/2.2 is sRGB, alone or with sRGB's primaries (within 1 %); with
        // Adobe RGB's it is the power stated. Other gammas are what they say.
        let srgb_xy = [
            31_270, 32_900, 64_000, 33_000, 30_000, 60_000, 15_000, 6_000,
        ];
        let adobe_xy = [
            31_270, 32_900, 64_000, 33_000, 21_000, 71_000, 15_000, 6_000,
        ];
        for g in [45_455, 45_100, 45_800] {
            for chrm in [None, Some(srgb_xy)] {
                let c = Colour::from_png(Some(g), chrm);
                assert!(c.is_srgb() && c.transform().is_none(), "{g} {chrm:?}");
            }
        }
        let a = Colour::from_png(Some(45_455), Some(adobe_xy));
        assert_eq!(a.name.as_deref(), Some("gamma 2.20, PNG chromaticities"));
        assert!(
            a.curves
                .iter()
                .all(|k| *k == Curve::Gamma(100_000.0 / 45_455.0))
        );
        assert!(a.difference_from_srgb() > 100.0);
        for (g, name) in [
            (44_900, "gamma 2.23"),
            (45_000, "gamma 2.22"),
            (46_000, "gamma 2.17"),
            (50_994, "gamma 1.96"),
            (55_556, "gamma 1.80"),
            (100_000, "gamma 1.00"),
        ] {
            let c = Colour::from_png(Some(g), None);
            assert!(!c.is_srgb(), "{g}: {}", c.difference_from_srgb());
            assert_eq!(c.name.as_deref(), Some(name));
        }
        // sRGB's chromaticities with sRGB's curve are sRGB.
        let s = Colour::from_png(
            None,
            Some([
                31_270, 32_900, 64_000, 33_000, 30_000, 60_000, 15_000, 6_000,
            ]),
        );
        assert!(s.is_srgb());
    }

    #[test]
    fn video_descriptions() {
        let n = |primaries, transfer| Nclx {
            primaries,
            transfer,
            matrix: 6,
            full_range: true,
        };
        for (p, t) in [(1, 1), (1, 13), (2, 2), (1, 6), (2, 14), (6, 6), (5, 1)] {
            let c = Colour::from_nclx(&n(p, t), None);
            assert!(c.is_srgb() && c.name.is_none(), "{p} {t}");
        }
        let p3 = Colour::from_nclx(&n(12, 13), None);
        assert_eq!(p3.name.as_deref(), Some("Display P3"));
        assert!(!p3.is_srgb());
        // The description and the profile say the same, within what s15.16 numbers hold.
        let icc = Colour::from_icc(&profile("Display P3", P3, D65, &SRGB_CURVE)).unwrap();
        let (a, b) = (p3.transform().unwrap(), icc.transform().unwrap());
        for v in [[0.2f32, 0.5, 0.9], [0.9, 0.1, 0.4]] {
            let (mut x, mut y) = (v, v);
            a.apply(&mut x, 3);
            b.apply(&mut y, 3);
            for i in 0..3 {
                assert!((x[i] - y[i]).abs() * 255.0 < 0.05, "{x:?} {y:?}");
            }
        }
        assert_eq!(
            Colour::from_nclx(&n(9, 16), Some(1000.0)).name.as_deref(),
            Some("BT.2020 PQ")
        );
        assert_eq!(
            Colour::from_nclx(&n(2, 4), None).name.as_deref(),
            Some("gamma 2.2")
        );
    }

    #[test]
    fn hdr_black_white_and_grey() {
        for transfer in [16, 18] {
            let c = Colour::from_nclx(
                &Nclx {
                    primaries: 9,
                    transfer,
                    matrix: 9,
                    full_range: false,
                },
                None,
            );
            let t = c.transform().unwrap();
            let mut px = [0.0f32, 0.0, 0.0, 1.0, 1.0, 1.0];
            t.apply(&mut px, 3);
            assert!(px[..3].iter().all(|&v| v < 1e-3), "{transfer}: {px:?}");
            assert!(px[3..].iter().all(|&v| v > 0.98), "{transfer}: {px:?}");
            // Reference white (203 cd/m², BT.2408) is a light grey, as footage shows it.
            let w = if transfer == 16 { 0.58 } else { 0.75 };
            let mut g = [w as f32; 3];
            t.apply(&mut g, 3);
            assert!(
                g[0] > 0.45 && g[0] < 0.9 && (g[0] - g[2]).abs() < 1e-3,
                "{g:?}"
            );
        }
    }

    #[test]
    fn hostile_profiles_end_in_an_error_or_srgb() {
        let good = profile("Display P3", P3, D65, &SRGB_CURVE);
        for cut in 0..good.len() {
            let _ = Colour::from_icc(&good[..cut]);
        }
        for i in 0..good.len() {
            for v in [0u8, 0x7F, 0xFF] {
                let mut b = good.clone();
                b[i] = v;
                // The exact arithmetic the tables are made from (tables of every changed
                // profile would take long in a debug build).
                if let Ok(c) = Colour::from_icc(&b)
                    && let Some(t) = c.exact()
                {
                    for v in [[0.3, 0.6, 0.9], [0.0; 3], [1.0; 3]] {
                        let o = t.convert(v);
                        assert!(o.iter().all(|v| (0.0..=1.0).contains(v)), "{o:?}");
                    }
                }
            }
        }
        let mut b = good.clone();
        b[128..132].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(Colour::from_icc(&b).is_err());
        // A curve whose count is far beyond its bytes.
        let mut huge = b"curv\0\0\0\0".to_vec();
        huge.extend_from_slice(&u32::MAX.to_be_bytes());
        let c = Colour::from_icc(&assemble(
            b"GRAY",
            &[(*b"kTRC", huge), (*b"desc", desc("Grey"))],
        ))
        .unwrap();
        assert!(c.approximate && c.is_srgb());
        assert_eq!(
            c.name.as_deref(),
            Some("Grey (a profile of tables, read as sRGB)")
        );
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(
            clean_name("  Display\nP3\u{7}  "),
            Some("Display P3".into())
        );
        assert_eq!(clean_name("\n\t"), None);
        assert_eq!(clean_name(&"x".repeat(500)).unwrap().len(), MAX_NAME);
    }

    #[test]
    fn grey_profiles() {
        let mut curv = b"curv\0\0\0\0\0\0\0\x01".to_vec();
        curv.extend_from_slice(&[0x02, 0x33, 0, 0]);
        let c = Colour::from_icc(&assemble(b"GRAY", &[(*b"kTRC", curv)])).unwrap();
        let t = c.transform().unwrap();
        let mut px = [0.5f32, 0.5, 0.5];
        t.apply(&mut px, 3);
        let want = linear_to_srgb(pow(0.5, 563.0 / 256.0));
        assert!((f64::from(px[0]) - want).abs() < 1e-4 && px[0] == px[1] && px[1] == px[2]);
    }

    #[test]
    fn luma_of_matrices() {
        assert_eq!(luma_weights(1, 1), Some((0.2126, 0.0722)));
        assert_eq!(luma_weights(2, 2), Some((0.299, 0.114)));
        assert_eq!(luma_weights(0, 1), None);
        // Derived from BT.709's primaries: BT.709's own weights.
        let (kr, kb) = luma_weights(12, 1).unwrap();
        assert!(
            (kr - 0.2126).abs() < 2e-4 && (kb - 0.0722).abs() < 2e-4,
            "{kr} {kb}"
        );
    }

    #[test]
    fn tables_follow_the_exact_curves() {
        let c = Colour::from_icc(&profile("Display P3", P3, D65, &SRGB_CURVE)).unwrap();
        let (t, e) = (c.transform().unwrap(), c.exact().unwrap());
        let mut worst: f64 = 0.0;
        for k in 0..=1000 {
            let v = [
                k as f64 / 1000.0,
                (1000 - k) as f64 / 1000.0,
                (k * 7 % 1001) as f64 / 1000.0,
            ];
            let mut p = v.map(|x| x as f32);
            t.apply(&mut p, 3);
            let x = e.convert(v);
            for i in 0..3 {
                worst = worst.max((f64::from(p[i]) - x[i]).abs() * 255.0);
            }
        }
        assert!(worst < 0.001, "{worst} levels");
        // HDR: through tone mapping, within a twentieth of a level.
        for nclx in [(9, 16), (9, 18)] {
            let c = Colour::from_nclx(
                &Nclx {
                    primaries: nclx.0,
                    transfer: nclx.1,
                    matrix: 9,
                    full_range: false,
                },
                None,
            );
            let (t, e) = (c.transform().unwrap(), c.exact().unwrap());
            let mut worst: f64 = 0.0;
            for k in 0..=1000 {
                let v = [
                    k as f64 / 1000.0,
                    (1000 - k) as f64 / 1000.0,
                    (k * 7 % 1001) as f64 / 1000.0,
                ];
                let mut p = v.map(|x| x as f32);
                t.apply(&mut p, 3);
                let x = e.convert(v);
                for i in 0..3 {
                    worst = worst.max((f64::from(p[i]) - x[i]).abs() * 255.0);
                }
            }
            assert!(worst < 0.05, "{nclx:?}: {worst} levels");
        }
    }
}
