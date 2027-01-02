//! Footage of a modelled camera: a scene in linear light, lamps that pulse, a shutter that
//! integrates their light, a sensor read line by line, a tone curve, noise.

use super::*;

#[derive(Clone, Copy)]
struct Shot {
    fps: f64,
    frames: usize,
    /// Pulses a second and how deep they are in linear light (0..1).
    hz: f64,
    deep: f64,
    /// Share of the light that is on mains, at the left and the right of the frame.
    mains: [f64; 2],
    shutter: f64,
    /// Seconds from the first line to the last.
    readout: f64,
    /// Frame widths a second the scene moves.
    pan: f64,
    noise: f64,
    /// A short pulse instead of a sine (an LED).
    pulsed: bool,
    across: bool,
    log: bool,
}

const SHOT: Shot = Shot {
    fps: 30000.0 / 1001.0,
    frames: 240,
    hz: 100.0,
    deep: 0.35,
    mains: [1.0, 1.0],
    shutter: 1.0 / 240.0,
    readout: 0.016,
    pan: 0.0,
    noise: 0.004,
    pulsed: false,
    across: false,
    log: false,
};

/// The light of a lamp, its mean over the shutter.
fn lamp(s: &Shot, t: f64) -> f64 {
    let n = 12;
    (0..n)
        .map(|i| {
            let p = (s.hz * (t + s.shutter * (i as f64 + 0.5) / n as f64) + 0.13).fract();
            match s.pulsed {
                true => 1.0 - s.deep + if p < 0.5 { 2.0 * s.deep } else { 0.0 },
                false => 1.0 + s.deep * (TAU * p).cos(),
            }
        })
        .sum::<f64>()
        / n as f64
}

fn scene(x: f64, y: f64) -> [f64; 3] {
    let a = 0.5 + 0.5 * (x * 9.0).sin() * (y * 7.0 + 1.0).cos();
    let b = if ((x * 3.0).floor() + (y * 4.0).floor()).rem_euclid(2.0) < 1.0 {
        0.25
    } else {
        0.08
    };
    [0.03 + 0.3 * a + b, 0.05 + 0.25 * a + b, 0.04 + 0.12 * a + b]
}

fn encode(s: &Shot, v: f64) -> f64 {
    let v = v.clamp(0.0, 1.0);
    match s.log {
        true => (0.25 * (v * 60.0 + 1.0).log10() + 0.09).min(1.0),
        false if v < 0.018 => 4.5 * v,
        false => 1.099 * v.powf(0.45) - 0.099,
    }
}

/// Frame `n`, and the same without flicker.
fn frame(
    s: &Shot,
    n: usize,
    seed: &mut u64,
    extra: &dyn Fn(usize, f64, f64) -> f64,
) -> [Vec<f64>; 2] {
    let t = n as f64 / s.fps;
    let mut out = [vec![0.0; SIDE * SIDE * 3], vec![0.0; SIDE * SIDE * 3]];
    for line in 0..SIDE {
        let light = lamp(s, t + s.readout * line as f64 / SIDE as f64);
        for k in 0..SIDE {
            let (x, y) = (k as f64 / SIDE as f64, line as f64 / SIDE as f64);
            let (sx, sy) = if s.across { (y, x) } else { (x, y) };
            let share = s.mains[0] + (s.mains[1] - s.mains[0]) * x;
            let gain = 1.0 - share + share * light;
            let c = scene(sx + s.pan * t, sy);
            let i = if s.across {
                k * SIDE + line
            } else {
                line * SIDE + k
            };
            let more = extra(n, sx, sy);
            for ch in 0..3 {
                *seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let z = ((*seed >> 11) as f64 / (1u64 << 52) as f64 - 1.0) * s.noise;
                out[0][i * 3 + ch] = (encode(s, c[ch] * gain * more) + z).clamp(0.0, 1.0);
                out[1][i * 3 + ch] = encode(s, c[ch] * more);
            }
        }
    }
    out
}

struct Seen {
    flicker: Option<Flicker>,
    /// Mean difference between frames and the picture without flicker, each frame's own level
    /// kept: before and after the correction.
    before: f64,
    after: f64,
}

fn run(s: &Shot, extra: &dyn Fn(usize, f64, f64) -> f64) -> Seen {
    let mut an = Analyzer::new();
    let mut seed = 7;
    let mut film = Vec::new();
    for n in 0..s.frames {
        let [a, b] = frame(s, n, &mut seed, extra);
        let px: Vec<u16> = a.iter().map(|v| (v * 65535.0).round() as u16).collect();
        an.push(n as f64 / s.fps, &px);
        film.push([a, b]);
    }
    let mut gains = vec![1.0f32; s.frames * GAINS];
    let flicker = an.finish(None, &mut |n, g| {
        gains[n * GAINS..][..GAINS].copy_from_slice(g)
    });
    // Against the steady picture, as a mean over lines: noise goes, what rolls stays.
    let (lift, across) = flicker
        .as_ref()
        .map_or((0.1, s.across), |f| (f.lift, f.axis == Axis::Across));
    let mut errs = [0.0f64; 2];
    // The steady level of each line over time is not flicker.
    let mut off = [vec![Vec::new(); SIDE * 3], vec![Vec::new(); SIDE * 3]];
    for (n, [a, b]) in film.iter().enumerate() {
        for line in 0..SIDE {
            for c in 0..3 {
                let mut d = [0.0f64; 2];
                for k in 0..SIDE {
                    let i = if s.across {
                        k * SIDE + line
                    } else {
                        line * SIDE + k
                    };
                    let (l, p) = match across == s.across {
                        true => (line, k),
                        false => (k, line),
                    };
                    let g = f64::from(gains[(n * SIDE + l) * PARTS * 3 + p * PARTS / SIDE * 3 + c]);
                    let fixed = (a[i * 3 + c] + lift) * g - lift;
                    d[0] += (a[i * 3 + c] - b[i * 3 + c]) / SIDE as f64;
                    d[1] += (fixed - b[i * 3 + c]) / SIDE as f64;
                }
                for (o, d) in off.iter_mut().zip(d) {
                    o[line * 3 + c].push(d);
                }
            }
        }
    }
    for (e, o) in errs.iter_mut().zip(&off) {
        let var: f64 = o
            .iter()
            .map(|v| {
                let m = v.iter().sum::<f64>() / v.len() as f64;
                v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / v.len() as f64
            })
            .sum();
        *e = (var / o.len() as f64).sqrt();
    }
    Seen {
        flicker,
        before: errs[0],
        after: errs[1],
    }
}

const STILL: &dyn Fn(usize, f64, f64) -> f64 = &|_, _, _| 1.0;

#[test]
fn light_on_mains_is_evened_out() {
    let base = SHOT;
    let fps60 = 60000.0 / 1001.0;
    let mut bad = Vec::new();
    for (name, s, least) in [
        ("30 fps", base, 10.0),
        (
            "60 fps",
            Shot {
                fps: fps60,
                readout: 0.008,
                ..base
            },
            10.0,
        ),
        ("24 fps", Shot { fps: 24.0, ..base }, 10.0),
        (
            "25 fps, 120 Hz",
            Shot {
                fps: 25.0,
                hz: 120.0,
                ..base
            },
            10.0,
        ),
        (
            "50 fps, 120 Hz",
            Shot {
                fps: 50.0,
                hz: 120.0,
                ..base
            },
            10.0,
        ),
        (
            "whole frame",
            Shot {
                readout: 0.0,
                ..base
            },
            10.0,
        ),
        ("faint", Shot { deep: 0.04, ..base }, 4.0),
        ("deep", Shot { deep: 0.6, ..base }, 6.0),
        (
            "LED",
            Shot {
                pulsed: true,
                readout: 0.022,
                ..base
            },
            4.0,
        ),
        (
            "upright",
            Shot {
                across: true,
                ..base
            },
            10.0,
        ),
        ("log", Shot { log: true, ..base }, 8.0),
        (
            "lamp at one side",
            Shot {
                mains: [0.9, 0.1],
                ..base
            },
            5.0,
        ),
        ("pan", Shot { pan: 0.25, ..base }, 5.0),
        ("fast pan", Shot { pan: 1.0, ..base }, 3.0),
        ("two seconds", Shot { frames: 60, ..base }, 6.0),
        ("a second and a half", Shot { frames: 45, ..base }, 4.0),
        (
            "half a minute",
            Shot {
                frames: 900,
                ..base
            },
            10.0,
        ),
    ] {
        let r = run(&s, STILL);
        println!(
            "{name:18} {:.4} -> {:.4} ({:.1}x) {:?}",
            r.before,
            r.after,
            r.before / r.after,
            r.flicker
        );
        if r.flicker.is_none() || r.after * least > r.before {
            bad.push(name);
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

#[test]
fn what_is_no_flicker_is_left_alone() {
    let calm = Shot { deep: 0.0, ..SHOT };
    type Extra = Box<dyn Fn(usize, f64, f64) -> f64>;
    let cases: Vec<(&str, Shot, Extra)> = vec![
        ("still", calm, Box::new(|_, _, _| 1.0)),
        ("pan", Shot { pan: 0.4, ..calm }, Box::new(|_, _, _| 1.0)),
        (
            "fast pan",
            Shot { pan: 1.7, ..calm },
            Box::new(|_, _, _| 1.0),
        ),
        (
            "lamp on",
            calm,
            Box::new(|n, _, _| if n < 100 { 0.3 } else { 1.0 }),
        ),
        ("fade", calm, Box::new(|n, _, _| n as f64 / 240.0)),
        (
            "lightning",
            calm,
            Box::new(|n, _, _| if n % 37 < 2 { 2.0 } else { 1.0 }),
        ),
        (
            "strobe",
            calm,
            Box::new(|n, _, _| if n % 12 < 6 { 0.4 } else { 1.0 }),
        ),
        (
            "ball",
            calm,
            Box::new(|n, x, y| {
                let p = (n as f64 * 0.021).fract();
                if (x - p).hypot(y - 0.5) < 0.15 {
                    2.5
                } else {
                    1.0
                }
            }),
        ),
        (
            "fan",
            calm,
            Box::new(|n, x, y| {
                let a = (y - 0.5).atan2(x - 0.5) + n as f64 * 0.7;
                if (x - 0.5).hypot(y - 0.5) < 0.4 && (3.0 * a).sin() > 0.0 {
                    0.5
                } else {
                    1.0
                }
            }),
        ),
        (
            "shake",
            calm,
            Box::new(|n, x, _| 1.0 + 0.3 * (40.0 * (x + 0.01 * (n as f64 * 2.1).sin())).sin()),
        ),
        (
            "steady at 25",
            Shot {
                deep: 0.35,
                fps: 25.0,
                ..SHOT
            },
            Box::new(|_, _, _| 1.0),
        ),
    ];
    let mut bad = Vec::new();
    for (name, s, extra) in cases {
        let r = run(&s, &extra);
        println!("{name:14} {:?}", r.flicker);
        if r.flicker.is_some() {
            bad.push(name);
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}
