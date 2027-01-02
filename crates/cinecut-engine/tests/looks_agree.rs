//! The three places that apply a look agree with the exact arithmetic
//! (`perception::look::look_rgb`): FFmpeg's `lut1d`/`lut3d` filters as renders run them on 16-bit
//! RGB, the painter's look of a clip it draws, and `grade(...)` on a layer of an effect. Every
//! look is baked in stages and is within 1 level of 255 everywhere, steep curves, strong gammas
//! and strong contrast and saturation included. A rising ramp stays rising.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_effects::{paint_grade, paint_look};
use cinecut_media::render::{LookFiles, bake_look, look_luts};
use cinecut_model::look::{Grade, Look, Lut};
use cinecut_perception::look::{Cube, look_rgb, parse_cube};
use std::path::Path;
use std::process::Command;

/// Every 17th value of each channel, and every grey.
fn colours() -> Vec<[u8; 3]> {
    let mut out = Vec::new();
    for r in (0..=255u8).step_by(17) {
        for g in (0..=255u8).step_by(17) {
            for b in (0..=255u8).step_by(17) {
                out.push([r, g, b]);
            }
        }
    }
    out.extend((0..=255u8).map(|v| [v, v, v]));
    out
}

/// A LUT with curvature and cross-talk, as film looks have: an S-curve per channel, warmer
/// highlights and cooler shadows, a little of each channel in the others.
fn film(n: usize) -> String {
    let m = (n - 1) as f64;
    let mut s = format!("LUT_3D_SIZE {n}\n");
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let c = [r, g, b].map(|k| {
                    let v = k as f64 / m;
                    0.6 * v * v * (3.0 - 2.0 * v) + 0.4 * v.powf(0.8)
                });
                let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2] - 0.45;
                let o = [
                    0.9 * c[0] + 0.08 * c[1] + 0.02 * c[2] + 0.06 * y,
                    0.05 * c[0] + 0.9 * c[1] + 0.05 * c[2] + 0.01 * y,
                    0.02 * c[0] + 0.1 * c[1] + 0.88 * c[2] - 0.07 * y,
                ];
                let o = o.map(|v| v.clamp(0.0, 1.0));
                s.push_str(&format!("{:.6} {:.6} {:.6}\n", o[0], o[1], o[2]));
            }
        }
    }
    s
}

/// The colours through the look's filters in FFmpeg, as 16-bit values over 65535 * 255.
fn ffmpeg(dir: &Path, look: &Look, files: &mut LookFiles, colours: &[[u8; 3]]) -> Vec<[f64; 3]> {
    bake_look(look, dir, files).unwrap();
    let luts = look_luts(look, files).unwrap();
    let n = colours.len();
    let mut raw = Vec::with_capacity(n * 6);
    // gbrp16le: green, blue, red planes.
    for plane in [1, 2, 0] {
        for c in colours {
            raw.extend_from_slice(&(u16::from(c[plane]) * 257).to_le_bytes());
        }
    }
    let (input, output) = (dir.join("in.raw"), dir.join("out.raw"));
    std::fs::write(&input, raw).unwrap();
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gbrp16le",
            "-s",
            &format!("{n}x1"),
        ])
        .arg("-i")
        .arg(&input)
        .args([
            "-vf",
            &format!("format=gbrp16le,{}", luts.trim_end_matches(',')),
        ])
        .args(["-f", "rawvideo", "-pix_fmt", "gbrp16le"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = std::fs::read(&output).unwrap();
    assert_eq!(out.len(), n * 6);
    let at = |plane: usize, i: usize| {
        let k = 2 * (plane * n + i);
        f64::from(u16::from_le_bytes([out[k], out[k + 1]])) / 65_535.0 * 255.0
    };
    (0..n).map(|i| [at(2, i), at(0, i), at(1, i)]).collect()
}

/// A case: its name, the grade, and the LUT (index into the files, mix) that follows it.
type Case = (&'static str, Grade, Option<(usize, f64)>);

/// The largest difference, in levels of 255.
fn worst(a: &[[f64; 3]], b: &[[f64; 3]]) -> f64 {
    a.iter()
        .zip(b)
        .flat_map(|(x, y)| (0..3).map(move |i| (x[i] - y[i]).abs()))
        .fold(0.0, f64::max)
}

fn levels(c: &[[u8; 3]]) -> Vec<[f64; 3]> {
    c.iter().map(|v| v.map(f64::from)).collect()
}

#[test]
fn ffmpeg_the_painter_and_layers_give_the_colours_of_the_arithmetic() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("looks-agree");
    let colours = colours();
    let mut files = LookFiles::new();
    let mut luts = Vec::new();
    for (name, n) in [("film33.cube", 33), ("film65.cube", 65)] {
        std::fs::write(dir.join(name), film(n)).unwrap();
        luts.push((dir.join(name), parse_cube(&film(n)).unwrap()));
    }
    let with = |f: fn(&mut Grade)| {
        let mut g = Grade::default();
        f(&mut g);
        g
    };
    let wheels = with(|g| {
        g.lift = [-0.03, 0.0, 0.04];
        g.gamma = [1.1, 1.0, 0.9];
        g.gain = [1.08, 1.0, 0.92];
        g.saturation = 1.3;
    });
    let cases: Vec<Case> = vec![
        (
            "steep curve",
            with(|g| g.curve = vec![[0.4, 0.1], [0.45, 0.9]]),
            None,
        ),
        ("gamma 4", with(|g| g.gamma = [4.0; 3]), None),
        ("gamma 0.25", with(|g| g.gamma = [0.25; 3]), None),
        ("wheels per channel, saturation 1.3", wheels.clone(), None),
        (
            "contrast 2, gain 1.2, steep red curve, saturation 0.6",
            with(|g| {
                g.contrast = 2.0;
                g.gain = [1.2; 3];
                g.curve_r = vec![[0.3, 0.1], [0.35, 0.8]];
                g.saturation = 0.6;
            }),
            None,
        ),
        (
            "exposure, white balance, lift",
            with(|g| {
                g.exposure = 1.0;
                g.temp = 0.4;
                g.tint = -0.3;
                g.lift = [0.02; 3];
            }),
            None,
        ),
        (
            "wheels and a 33-point LUT at 0.7",
            wheels.clone(),
            Some((0, 0.7)),
        ),
        ("wheels and a 65-point LUT", wheels, Some((1, 1.0))),
        (
            "an ordinary grade",
            with(|g| {
                g.exposure = 0.3;
                g.contrast = 1.1;
                g.saturation = 1.2;
                g.temp = 0.2;
            }),
            None,
        ),
        (
            "contrast 4, saturation 4",
            with(|g| {
                g.contrast = 4.0;
                g.saturation = 4.0;
            }),
            None,
        ),
        ("saturation 0 alone", with(|g| g.saturation = 0.0), None),
        (
            "a 33-point LUT alone at 0.7",
            Grade::default(),
            Some((0, 0.7)),
        ),
    ];
    let mut report = Vec::new();
    for (name, grade, lut) in cases {
        let cube: Option<(&Cube, f64)> = lut.map(|(i, mix)| (&luts[i].1, mix));
        let look = Look {
            grade: grade.clone(),
            lut: lut.map(|(i, mix)| Lut {
                path: luts[i].0.to_string_lossy().into_owned(),
                fingerprint: format!("film{i}"),
                mix,
            }),
        };
        let exact: Vec<[f64; 3]> = colours
            .iter()
            .map(|c| look_rgb(&grade, cube, c.map(|v| f64::from(v) / 255.0)).map(|v| v * 255.0))
            .collect();
        let ff = ffmpeg(&dir, &look, &mut files, &colours);
        let painter = levels(&paint_look(&grade, cube, &colours));
        let (e_ff, e_painter) = (worst(&ff, &exact), worst(&painter, &exact));
        assert!(
            worst(&ff, &painter) <= 1.0,
            "{name}: FFmpeg and the painter are {} apart",
            worst(&ff, &painter)
        );
        // The greys at the end, a ramp, stay a rising ramp: every grade here rises.
        let ramp = colours.len() - 256;
        for out in [&ff, &painter] {
            for k in ramp + 1..colours.len() {
                for i in 0..3 {
                    assert!(
                        out[k][i] >= out[k - 1][i],
                        "{name}: the ramp falls at grey {}",
                        k - ramp
                    );
                }
            }
        }
        let mut line = format!("{name}: FFmpeg {e_ff:.2}, painter {e_painter:.2}");
        if lut.is_none() {
            let layer = worst(&levels(&paint_grade(&grade, &colours)), &exact);
            line.push_str(&format!(", layer {layer:.2}"));
            assert!(layer <= 0.5 + 1e-9, "{line}");
        }
        assert!(e_ff <= 1.0 && e_painter <= 1.0, "{line}");
        report.push(line);
    }
    eprintln!("largest difference from the arithmetic, in levels of 255:");
    for line in report {
        eprintln!("  {line}");
    }
}
