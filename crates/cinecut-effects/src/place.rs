//! Footage laid into the frame at any size and place, not rounded to pixels: a zoom or a move
//! with keys, on V1 and on overlay tracks (`Paint::placed` of footage without effects).
//!
//! Each plane of the source's 4:2:0 frame is resampled by itself into the frame's, so colours
//! stay as they are (no round trip through RGB) and the picture keeps the detail of the source
//! it is decoded at. The kernel is Catmull-Rom, widened by the factor where the picture shrinks,
//! so a picture made smaller is filtered and not aliased; at a scale of 1 on whole pixels it
//! copies the source exactly. Weights are integers, so the bytes are the same on every machine
//! and for any number of threads. Where the picture covers part of a pixel at its edge, that
//! part of the pixel is the picture and the rest black (or, with alpha, transparent).

use crate::yuv::Planes;

/// Bits of a weight: weights of one output sample add up to `1 << BITS`.
const BITS: u32 = 14;
const ONE: i64 = 1 << BITS;

/// The most source pixels one pixel of the frame may gather on a side (a kernel of four times
/// as many taps): far below what a transform can ask for with the source decoded at the size its
/// largest scale shows.
pub const MAX_SHRINK: f64 = 1024.0;

/// Where the source lands in the frame: source pixel `u` (from the source's left edge, in its
/// pixels) lies at frame pixel `x + u * kx` (and `y + v * ky` down), continuous coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Map {
    pub x: f64,
    pub y: f64,
    pub kx: f64,
    pub ky: f64,
}

/// Lays `src` into `out`, a frame of `(w, h)`: yuv420p, or yuva420p with straight alpha when
/// `alpha`: transparent where the picture is not, and as much as the source is (its alpha plane,
/// when it has one, is resampled like luma). Outside the picture: black, or transparent.
pub fn place(
    src: &Planes,
    out: &mut [u8],
    (w, h): (u32, u32),
    alpha: bool,
    m: Map,
) -> Result<(), String> {
    let (sw, sh) = (src.w as usize, src.h as usize);
    let (fw, fh) = (w as usize, h as usize);
    let need = crate::yuv::frame_len(w, h, alpha);
    if out.len() != need {
        return Err(format!(
            "a frame of {w}x{h} needs {need} bytes, not {}",
            out.len()
        ));
    }
    if src.data.len() < crate::yuv::frame_len(src.w, src.h, src.alpha) || sw == 0 || sh == 0 {
        return Err(format!("a source frame of {}x{} is short", src.w, src.h));
    }
    if !(m.kx.is_finite()
        && m.ky.is_finite()
        && m.kx > 0.0
        && m.ky > 0.0
        && m.x.is_finite()
        && m.y.is_finite())
    {
        return Err("the picture has no size".into());
    }
    let (scw, sch) = (sw.div_ceil(2), sh.div_ceil(2));
    let (fcw, fch) = (fw.div_ceil(2), fh.div_ceil(2));
    let (y_src, rest) = src.data.split_at(sw * sh);
    let (u_src, rest) = rest.split_at(scw * sch);
    let (v_src, rest) = rest.split_at(scw * sch);
    let a_src = src.alpha.then(|| &rest[..sw * sh]);
    let (y_out, rest) = out.split_at_mut(fw * fh);
    let (u_out, rest) = rest.split_at_mut(fcw * fch);
    let (v_out, a_out) = rest.split_at_mut(fcw * fch);
    // The picture's extent in the frame.
    let (x0, x1) = (m.x, m.x + sw as f64 * m.kx);
    let (y0, y1) = (m.y, m.y + sh as f64 * m.ky);
    // Luma: output pixel o (centre o + 0.5) samples source position (o + 0.5 - x) / k, whose
    // pixel centres lie at i + 0.5.
    if 1.0 / m.kx > MAX_SHRINK || 1.0 / m.ky > MAX_SHRINK {
        return Err(format!(
            "a picture shrunk more than {MAX_SHRINK} times cannot be placed"
        ));
    }
    let luma_x = Axis::new(fw, sw, 1.0 / m.kx, (0.5 - m.x) / m.kx - 0.5, (x0, x1));
    let luma_y = Axis::new(fh, sh, 1.0 / m.ky, (0.5 - m.y) / m.ky - 0.5, (y0, y1));
    // Chroma sited left: sample o lies at luma column 2o + 0.5 and between rows 2o and 2o + 1.
    let chroma_x = Axis::new(
        fcw,
        scw,
        1.0 / m.kx,
        (0.5 - m.x) / (2.0 * m.kx) - 0.25,
        (x0 / 2.0, x1 / 2.0),
    );
    let chroma_y = Axis::new(
        fch,
        sch,
        1.0 / m.ky,
        (1.0 - m.y) / (2.0 * m.ky) - 0.5,
        (y0 / 2.0, y1 / 2.0),
    );
    let mut tmp = Vec::new();
    resample(y_src, sw, y_out, fw, &luma_x, &luma_y, 16, &mut tmp, alpha);
    resample(
        u_src, scw, u_out, fcw, &chroma_x, &chroma_y, 128, &mut tmp, alpha,
    );
    resample(
        v_src, scw, v_out, fcw, &chroma_x, &chroma_y, 128, &mut tmp, alpha,
    );
    if alpha {
        // The source's own alpha first, then the part of each pixel the picture covers.
        match a_src {
            Some(a) => resample(a, sw, a_out, fw, &luma_x, &luma_y, 0, &mut tmp, true),
            None => a_out.fill(255),
        }
        for (oy, row) in a_out.chunks_exact_mut(fw).enumerate() {
            let cy = luma_y.cover[oy];
            for (ox, a) in row.iter_mut().enumerate() {
                let cover = i64::from(luma_x.cover[ox]) * i64::from(cy);
                *a = ((cover * i64::from(*a) + (1 << 15)) >> 16) as u8;
            }
        }
    }
    Ok(())
}

/// The weights of one side: for each output sample, the first source sample and the weights
/// from it, and how much of it the picture covers (0..=256).
struct Axis {
    taps: Vec<(usize, Vec<i32>)>,
    cover: Vec<u16>,
}

impl Axis {
    /// `n_out` samples from `n_in`: output sample o reads source position `a * o + b` (in
    /// source samples, centres at whole numbers). `extent`: the picture's start and end in
    /// output samples.
    fn new(n_out: usize, n_in: usize, a: f64, b: f64, extent: (f64, f64)) -> Axis {
        let wide = a.max(1.0);
        let reach = 2.0 * wide;
        let last = n_in as i64 - 1;
        let mut taps = Vec::with_capacity(n_out);
        let mut cover = Vec::with_capacity(n_out);
        for o in 0..n_out {
            let lo = o as f64;
            let c = ((extent.1.min(lo + 1.0) - extent.0.max(lo)).clamp(0.0, 1.0) * 256.0).round();
            cover.push(c as u16);
            if c == 0.0 {
                taps.push((0, Vec::new()));
                continue;
            }
            let s = a * lo + b;
            let first = (s - reach).floor() as i64 + 1;
            let end = (s + reach).ceil() as i64;
            let raw: Vec<f64> = (first..end)
                .map(|i| catmull_rom((i as f64 - s) / wide))
                .collect();
            let sum: f64 = raw.iter().sum();
            // Folded onto the source's edges: beyond them its edge goes on.
            let (from, to) = (first.clamp(0, last), (end - 1).clamp(0, last));
            let mut w = vec![0i64; (to - from + 1) as usize];
            for (k, v) in raw.iter().enumerate() {
                let i = (first + k as i64).clamp(0, last);
                w[(i - from) as usize] += (v / sum * ONE as f64).round() as i64;
            }
            // Exactly one in all, the rest on the largest weight.
            let total: i64 = w.iter().sum();
            if let Some(big) = (0..w.len()).max_by_key(|&k| w[k]) {
                w[big] += ONE - total;
            }
            taps.push((from as usize, w.into_iter().map(|v| v as i32).collect()));
        }
        Axis { taps, cover }
    }

    /// The source samples any output sample reads: `[first, end)`.
    fn span(&self) -> Option<(usize, usize)> {
        let used = self.taps.iter().filter(|(_, w)| !w.is_empty());
        let first = used.clone().map(|(f, _)| *f).min()?;
        let end = used.map(|(f, w)| f + w.len()).max()?;
        Some((first, end))
    }
}

fn catmull_rom(x: f64) -> f64 {
    let x = x.abs();
    if x < 1.0 {
        1.5 * x * x * x - 2.5 * x * x + 1.0
    } else if x < 2.0 {
        -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
    } else {
        0.0
    }
}

/// One plane: across (`ax`) then down (`ay`); where the picture covers part of a sample it is
/// mixed with `black` (with `alpha`, the alpha plane says it and the colour is the picture's).
#[allow(clippy::too_many_arguments)]
fn resample(
    src: &[u8],
    stride: usize,
    out: &mut [u8],
    out_w: usize,
    ax: &Axis,
    ay: &Axis,
    black: u8,
    tmp: &mut Vec<i32>,
    alpha: bool,
) {
    out.fill(black);
    let Some((r0, r1)) = ay.span() else {
        return;
    };
    // Across, for the rows the picture's samples read: values times ONE.
    tmp.clear();
    tmp.resize((r1 - r0) * out_w, 0);
    for (r, row) in tmp.chunks_exact_mut(out_w).enumerate() {
        let line = &src[(r0 + r) * stride..(r0 + r + 1) * stride];
        for (o, (first, w)) in ax.taps.iter().enumerate() {
            let mut acc = 0i64;
            for (k, wk) in w.iter().enumerate() {
                acc += i64::from(*wk) * i64::from(line[first + k]);
            }
            row[o] = acc as i32;
        }
    }
    let half = 1i64 << (2 * BITS - 1);
    for (oy, (first, w)) in ay.taps.iter().enumerate() {
        if w.is_empty() {
            continue;
        }
        let cy = i64::from(ay.cover[oy]);
        let line = &mut out[oy * out_w..(oy + 1) * out_w];
        for (ox, v) in line.iter_mut().enumerate() {
            let cx = i64::from(ax.cover[ox]);
            if cx == 0 {
                continue;
            }
            let mut acc = 0i64;
            for (k, wk) in w.iter().enumerate() {
                acc += i64::from(*wk) * i64::from(tmp[(first + k - r0) * out_w + ox]);
            }
            let value = ((acc + half) >> (2 * BITS)).clamp(0, 255);
            let c = cx * cy; // 0..=65536
            *v = if alpha || c == 65536 {
                value as u8
            } else {
                ((value * c + i64::from(black) * (65536 - c) + 32768) >> 16) as u8
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, f: impl Fn(usize, usize) -> u8) -> Vec<u8> {
        let (wu, hu) = (w as usize, h as usize);
        let mut v = Vec::new();
        for y in 0..hu {
            for x in 0..wu {
                v.push(f(x, y));
            }
        }
        let c = wu.div_ceil(2) * hu.div_ceil(2);
        v.extend((0..c).map(|i| (60 + i % 7) as u8));
        v.extend((0..c).map(|i| (190 - i % 5) as u8));
        v
    }

    #[test]
    fn a_scale_of_one_on_whole_pixels_copies_the_source() {
        let src = frame(64, 36, |x, y| ((x * 7 + y * 13) % 220 + 16) as u8);
        let planes = Planes {
            w: 64,
            h: 36,
            data: &src,
            alpha: false,
        };
        let mut out = vec![0; crate::yuv::frame_len(64, 36, false)];
        let m = Map {
            x: 0.0,
            y: 0.0,
            kx: 1.0,
            ky: 1.0,
        };
        place(&planes, &mut out, (64, 36), false, m).unwrap();
        assert_eq!(out, src);
    }

    #[test]
    fn a_moved_spot_lands_where_the_map_says() {
        // A bright spot at source (20.5, 10.5), shown twice as large at (3.25, 1.75).
        let src = frame(40, 24, |x, y| if (x, y) == (20, 10) { 235 } else { 16 });
        let planes = Planes {
            w: 40,
            h: 24,
            data: &src,
            alpha: false,
        };
        let (w, h) = (96u32, 54u32);
        let mut out = vec![0; crate::yuv::frame_len(w, h, false)];
        let m = Map {
            x: 3.25,
            y: 1.75,
            kx: 2.0,
            ky: 2.0,
        };
        place(&planes, &mut out, (w, h), false, m).unwrap();
        let (mut sx, mut sy, mut sum) = (0.0, 0.0, 0.0);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let v = f64::from(out[y * w as usize + x]) - 16.0;
                sx += v * (x as f64 + 0.5);
                sy += v * (y as f64 + 0.5);
                sum += v;
            }
        }
        let (cx, cy) = (sx / sum, sy / sum);
        assert!((cx - (3.25 + 20.5 * 2.0)).abs() < 0.01, "{cx}");
        assert!((cy - (1.75 + 10.5 * 2.0)).abs() < 0.01, "{cy}");
    }

    #[test]
    fn outside_the_picture_is_black_or_transparent() {
        let src = frame(8, 8, |_, _| 200);
        let planes = Planes {
            w: 8,
            h: 8,
            data: &src,
            alpha: false,
        };
        let mut out = vec![0; crate::yuv::frame_len(32, 16, false)];
        let m = Map {
            x: 10.5,
            y: 4.0,
            kx: 1.0,
            ky: 1.0,
        };
        place(&planes, &mut out, (32, 16), false, m).unwrap();
        assert_eq!(out[5 * 32 + 2], 16, "black to the left");
        assert_eq!(out[5 * 32 + 14], 200, "the picture");
        assert_eq!(
            out[5 * 32 + 10],
            108,
            "half of the edge pixel is the picture"
        );
        let mut out = vec![0; crate::yuv::frame_len(32, 16, true)];
        place(&planes, &mut out, (32, 16), true, m).unwrap();
        let a = &out[32 * 16 + 2 * 16 * 8..];
        assert_eq!(
            (a[5 * 32 + 2], a[5 * 32 + 10], a[5 * 32 + 14]),
            (0, 128, 255)
        );
    }

    #[test]
    fn hostile_maps_are_refused() {
        let src = frame(8, 8, |_, _| 100);
        let planes = Planes {
            w: 8,
            h: 8,
            data: &src,
            alpha: false,
        };
        let mut out = vec![0; crate::yuv::frame_len(8, 8, false)];
        for m in [
            Map {
                x: f64::NAN,
                y: 0.0,
                kx: 1.0,
                ky: 1.0,
            },
            Map {
                x: 0.0,
                y: 0.0,
                kx: 0.0,
                ky: 1.0,
            },
            Map {
                x: 0.0,
                y: 0.0,
                kx: f64::INFINITY,
                ky: 1.0,
            },
        ] {
            assert!(place(&planes, &mut out, (8, 8), false, m).is_err());
        }
        // Far away: all black.
        let m = Map {
            x: 1e9,
            y: -1e9,
            kx: 1.0,
            ky: 1.0,
        };
        place(&planes, &mut out, (8, 8), false, m).unwrap();
        assert!(out[..64].iter().all(|v| *v == 16));
    }
}
