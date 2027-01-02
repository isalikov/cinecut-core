//! Colour grading of pictures: a grade (white balance, exposure, contrast, wheels, curves,
//! saturation) and an optional `.cube` LUT, on a clip or on the whole frame. The model only; the
//! arithmetic is in `cinecut-perception::look`, applied by renders in SDR BT.709 after the
//! conversions of the source (see `plan::SourcePicture`). What of a look is an ASC CDL, for
//! exchange files: [`Look::cdl`].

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

    /// A stable key of what the look does (grade values, LUT content and mix). Wheels and
    /// curves add to it only when they are set, so the keys of older looks stay as they were.
    pub fn key(&self) -> String {
        let g = &self.grade;
        let mut key = format!(
            "e{}c{}s{}t{}n{}",
            g.exposure, g.contrast, g.saturation, g.temp, g.tint
        );
        if g.has_wheels_or_curves() {
            key.push_str(&format!("l{:?}g{:?}a{:?}", g.lift, g.gamma, g.gain));
            for (name, c) in g.curves() {
                if !c.is_empty() {
                    key.push_str(&format!("{name}{c:?}"));
                }
            }
        }
        key.push('|');
        if let Some(l) = &self.lut {
            key.push_str(&format!("{}@{}", l.fingerprint, l.mix));
        }
        key
    }
}

/// Grade controls; the neutral grade changes nothing. Applied in this order: white balance
/// (`temp`, `tint`) and exposure on linear light, then on the BT.709-encoded values contrast,
/// the wheels (`lift`, `gamma`, `gain`), the curves (`curve`, then `curve_r`/`_g`/`_b`) and
/// saturation. Wheels and curves are written only when set, so older files keep their bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Where black goes, per channel (red, green, blue).
    #[serde(default, skip_serializing_if = "is_zeros")]
    pub lift: [f64; 3],
    /// Bends the middle: the power 1/gamma (above 1 lighter).
    #[serde(default = "ones", skip_serializing_if = "is_ones")]
    pub gamma: [f64; 3],
    /// Where white goes.
    #[serde(default = "ones", skip_serializing_if = "is_ones")]
    pub gain: [f64; 3],
    /// Points `[x, y]` of a curve for all three channels, as given (see [`Grade::points`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub curve: Vec<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub curve_r: Vec<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub curve_g: Vec<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub curve_b: Vec<[f64; 2]>,
}

fn one() -> f64 {
    1.0
}

fn ones() -> [f64; 3] {
    [1.0; 3]
}

fn is_zeros(v: &[f64; 3]) -> bool {
    *v == [0.0; 3]
}

fn is_ones(v: &[f64; 3]) -> bool {
    *v == [1.0; 3]
}

/// Most points a curve takes (besides the implied ends).
pub const MAX_CURVE_POINTS: usize = 16;

impl Default for Grade {
    fn default() -> Self {
        Grade {
            exposure: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            temp: 0.0,
            tint: 0.0,
            lift: [0.0; 3],
            gamma: [1.0; 3],
            gain: [1.0; 3],
            curve: Vec::new(),
            curve_r: Vec::new(),
            curve_g: Vec::new(),
            curve_b: Vec::new(),
        }
    }
}

impl Grade {
    pub fn is_neutral(&self) -> bool {
        *self == Grade::default()
    }

    /// Whether a wheel or a curve is set: such a grade needs format version 6.
    pub fn has_wheels_or_curves(&self) -> bool {
        !is_zeros(&self.lift)
            || !is_ones(&self.gamma)
            || !is_ones(&self.gain)
            || self.curves().iter().any(|(_, c)| !c.is_empty())
    }

    /// The four curves with their names, the master first.
    pub fn curves(&self) -> [(&'static str, &Vec<[f64; 2]>); 4] {
        [
            ("curve", &self.curve),
            ("curve_r", &self.curve_r),
            ("curve_g", &self.curve_g),
            ("curve_b", &self.curve_b),
        ]
    }

    /// The points of a curve with its implied ends: `(0, 0)` when no point lies at 0, `(1, 1)`
    /// when none lies at 1. Empty for no curve.
    pub fn points(curve: &[[f64; 2]]) -> Vec<[f64; 2]> {
        if curve.is_empty() {
            return Vec::new();
        }
        let mut p = Vec::with_capacity(curve.len() + 2);
        if curve[0][0] > 0.0 {
            p.push([0.0, 0.0]);
        }
        p.extend_from_slice(curve);
        if curve[curve.len() - 1][0] < 1.0 {
            p.push([1.0, 1.0]);
        }
        p
    }

    /// The first value outside its range, as `(name, value, range)`.
    pub fn invalid(&self) -> Option<(&'static str, f64, &'static str)> {
        let wheels = |name, v: &[f64; 3], lo, hi, range| v.map(|v| (name, v, lo, hi, range));
        [
            ("exposure", self.exposure, -5.0, 5.0, "-5..5 stops"),
            ("contrast", self.contrast, 0.0, 4.0, "0..4"),
            ("saturation", self.saturation, 0.0, 4.0, "0..4"),
            ("temp", self.temp, -1.0, 1.0, "-1..1"),
            ("tint", self.tint, -1.0, 1.0, "-1..1"),
        ]
        .into_iter()
        .chain(wheels("lift", &self.lift, -0.5, 0.5, "-0.5..0.5"))
        .chain(wheels("gamma", &self.gamma, 0.25, 4.0, "0.25..4"))
        .chain(wheels("gain", &self.gain, 0.0, 4.0, "0..4"))
        .find(|&(_, v, lo, hi, _)| !(lo..=hi).contains(&v))
        .map(|(n, v, _, _, r)| (n, v, r))
    }

    /// What else is wrong, after [`Grade::invalid`]: a gain not above its lift (the picture
    /// would turn upside down), or a curve that is not points of BT.709 values with x rising.
    /// As `(name, message)`.
    pub fn fault(&self) -> Option<(&'static str, String)> {
        let channel = ["red", "green", "blue"];
        for i in 0..3 {
            if self.gain[i] <= self.lift[i] {
                let which = if self.lift.iter().all(|&l| l == self.lift[0])
                    && self.gain.iter().all(|&g| g == self.gain[0])
                {
                    String::new()
                } else {
                    format!(" ({})", channel[i])
                };
                return Some((
                    "gain",
                    format!(
                        "gain {} must be above lift {}{which}",
                        self.gain[i], self.lift[i]
                    ),
                ));
            }
        }
        for (name, c) in self.curves() {
            if c.len() > MAX_CURVE_POINTS {
                return Some((
                    name,
                    format!("{name} has {} points, at most {MAX_CURVE_POINTS}", c.len()),
                ));
            }
            for (k, &[x, y]) in c.iter().enumerate() {
                if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                    return Some((
                        name,
                        format!("{name} point ({x}, {y}) must lie within 0..1 on both axes"),
                    ));
                }
                if k > 0 && x <= c[k - 1][0] {
                    return Some((
                        name,
                        format!(
                            "{name}: x must rise from point to point, {x} comes after {}",
                            c[k - 1][0]
                        ),
                    ));
                }
            }
        }
        None
    }
}

/// The BT.709-encoded value of 18 % grey, which contrast turns around
/// (`cinecut_perception::look::mid_grey`, checked equal there).
pub const MID_GREY: f64 = 0.4090077288641504;

/// An ASC CDL: per channel `(v * slope + offset) ^ power` (the power only where the value is
/// above 0), then saturation around BT.709 luma (ASC's weights).
#[derive(Debug, Clone, PartialEq)]
pub struct Cdl {
    pub slope: [f64; 3],
    pub offset: [f64; 3],
    pub power: [f64; 3],
    pub saturation: f64,
}

impl Look {
    /// The look as an ASC CDL when it is exactly one (D73): contrast (a line around mid grey on
    /// the same encoded values, before the wheels) folds into slope and offset, the wheels are
    /// slope, offset and power, saturation is ASC's. Otherwise what has no place in a CDL,
    /// by name: exposure and white balance work on linear light, curves lie between the wheels and
    /// saturation, a LUT after it.
    pub fn cdl(&self) -> Result<Cdl, Vec<&'static str>> {
        let g = &self.grade;
        let mut not: Vec<&'static str> = [
            ("exposure", g.exposure != 0.0),
            ("temp", g.temp != 0.0),
            ("tint", g.tint != 0.0),
        ]
        .into_iter()
        .filter_map(|(n, set)| set.then_some(n))
        .collect();
        not.extend(
            g.curves()
                .iter()
                .filter(|(_, c)| !c.is_empty())
                .map(|(n, _)| *n),
        );
        if self.lut.is_some() {
            not.push("lut");
        }
        if !not.is_empty() {
            return Err(not);
        }
        let c = g.contrast;
        let slope = [0, 1, 2].map(|i| (g.gain[i] - g.lift[i]) * c);
        let offset = [0, 1, 2].map(|i| g.lift[i] + (g.gain[i] - g.lift[i]) * MID_GREY * (1.0 - c));
        Ok(Cdl {
            slope,
            offset,
            power: g.gamma.map(|v| 1.0 / v),
            saturation: g.saturation,
        })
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

    /// The grade's own arithmetic of one channel before saturation, as `cinecut-perception`
    /// does it on encoded values of 0..1 (white balance and exposure neutral).
    fn wheels_after_contrast(g: &Grade, i: usize, v: f64) -> f64 {
        let c = MID_GREY + (v - MID_GREY) * g.contrast;
        let c = g.lift[i] + (g.gain[i] - g.lift[i]) * c;
        if c > 0.0 { c.powf(1.0 / g.gamma[i]) } else { c }
    }

    #[test]
    fn a_look_of_contrast_wheels_and_saturation_is_a_cdl() {
        let look = Look {
            grade: Grade {
                contrast: 1.2,
                saturation: 0.8,
                lift: [0.02, 0.0, -0.03],
                gamma: [1.0, 1.25, 0.8],
                gain: [1.1, 1.0, 0.9],
                ..Grade::default()
            },
            lut: None,
        };
        let cdl = look.cdl().unwrap();
        assert_eq!(cdl.saturation, 0.8);
        for i in 0..3 {
            for k in 0..=20 {
                let v = k as f64 / 20.0;
                let sop = v * cdl.slope[i] + cdl.offset[i];
                let sop = if sop > 0.0 {
                    sop.powf(cdl.power[i])
                } else {
                    sop
                };
                let ours = wheels_after_contrast(&look.grade, i, v);
                assert!(
                    (sop - ours).abs() < 1e-12,
                    "channel {i} at {v}: {sop} {ours}"
                );
            }
        }
        // Saturation alone: slope 1, offset 0, power 1.
        let sat = Look {
            grade: Grade {
                saturation: 0.0,
                ..Grade::default()
            },
            lut: None,
        };
        assert_eq!(
            sat.cdl().unwrap(),
            Cdl {
                slope: [1.0; 3],
                offset: [0.0; 3],
                power: [1.0; 3],
                saturation: 0.0
            }
        );
    }

    #[test]
    fn what_a_cdl_cannot_carry_is_named() {
        let look = Look {
            grade: Grade {
                exposure: 0.5,
                tint: 0.1,
                lift: [0.1; 3],
                curve_g: vec![[0.5, 0.6]],
                ..Grade::default()
            },
            lut: Some(Lut {
                path: "/l.cube".into(),
                fingerprint: "f".into(),
                mix: 1.0,
            }),
        };
        assert_eq!(look.cdl(), Err(vec!["exposure", "tint", "curve_g", "lut"]));
    }

    #[test]
    fn neutral_looks_are_not_stored() {
        assert!(Look::default().non_neutral().is_none());
        let g = Grade {
            saturation: 1.2,
            ..Grade::default()
        };
        let look = Look {
            grade: g.clone(),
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
            Grade {
                temp: 2.0,
                ..g.clone()
            }
            .invalid()
            .map(|x| x.0),
            Some("temp")
        );
        assert!(g.invalid().is_none());
        // Older looks keep their keys.
        assert_eq!(look.key(), "e0c1s1.2t0n0|");
    }

    #[test]
    fn wheels_and_curves_are_written_only_when_set() {
        let g = Grade {
            lift: [0.0, 0.0, 0.03],
            curve: vec![[0.5, 0.6]],
            ..Grade::default()
        };
        assert!(g.has_wheels_or_curves() && !Grade::default().has_wheels_or_curves());
        let json = serde_json::to_string(&g).unwrap();
        assert_eq!(
            json,
            r#"{"exposure":0.0,"contrast":1.0,"saturation":1.0,"temp":0.0,"tint":0.0,"lift":[0.0,0.0,0.03],"curve":[[0.5,0.6]]}"#
        );
        assert_eq!(serde_json::from_str::<Grade>(&json).unwrap(), g);
        let look = Look {
            grade: g.clone(),
            lut: None,
        };
        assert_eq!(
            look.key(),
            "e0c1s1t0n0l[0.0, 0.0, 0.03]g[1.0, 1.0, 1.0]a[1.0, 1.0, 1.0]curve[[0.5, 0.6]]|"
        );
        // The ends are implied where no point lies.
        assert_eq!(
            Grade::points(&g.curve),
            vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]
        );
        assert_eq!(Grade::points(&[[0.0, 0.1], [1.0, 0.9]]).len(), 2);
    }

    #[test]
    fn faults_of_wheels_and_curves_are_named() {
        let with = |f: fn(&mut Grade)| {
            let mut g = Grade::default();
            f(&mut g);
            g
        };
        assert_eq!(
            with(|g| g.gamma = [1.0, 5.0, 1.0]).invalid(),
            Some(("gamma", 5.0, "0.25..4"))
        );
        assert_eq!(
            with(|g| g.lift[0] = f64::NAN).invalid().map(|x| x.0),
            Some("lift")
        );
        let fault = |g: Grade| g.fault().map(|(n, m)| format!("{n}: {m}"));
        assert_eq!(
            fault(with(|g| (g.lift, g.gain) = ([0.3; 3], [0.2; 3]))).as_deref(),
            Some("gain: gain 0.2 must be above lift 0.3")
        );
        assert_eq!(
            fault(with(|g| g.gain = [1.0, 1.0, 0.0])).as_deref(),
            Some("gain: gain 0 must be above lift 0 (blue)")
        );
        assert_eq!(
            fault(with(|g| g.curve_r = vec![[0.5, 0.5], [0.5, 0.6]])).as_deref(),
            Some("curve_r: curve_r: x must rise from point to point, 0.5 comes after 0.5")
        );
        assert_eq!(
            fault(with(|g| g.curve = vec![[0.5, 1.2]])).as_deref(),
            Some("curve: curve point (0.5, 1.2) must lie within 0..1 on both axes")
        );
        assert!(
            fault(with(|g| g.curve_b = vec![[0.5, f64::NAN]]))
                .is_some_and(|m| m.contains("within 0..1"))
        );
        assert!(
            fault(with(|g| g.curve = vec![[0.5, 0.5]; 17]))
                .is_some_and(|m| m.contains("at most 16"))
        );
        assert!(
            with(|g| g.curve = vec![[0.1, 0.0], [0.9, 1.0]])
                .fault()
                .is_none()
        );
    }
}
