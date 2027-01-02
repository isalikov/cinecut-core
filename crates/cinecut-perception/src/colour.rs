//! Numbers to judge colour by (D72): for one frame, the mean red, green and blue of its darkest
//! tenth, its middle tenth and its brightest tenth by luma, and the share of pixels at either end
//! of each channel. A model reads small casts poorly from a picture; these are measured, not
//! judged: nothing here says what a frame should look like.

use crate::image::Image;
use serde::Serialize;

/// The tones of one frame, in 8-bit levels (0..255) of its R'G'B' values.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tones {
    /// Mean R, G, B of the tenth of the pixels with the lowest luma.
    pub dark: [f64; 3],
    /// Of the tenth around the median luma.
    pub mid: [f64; 3],
    /// Of the tenth with the highest luma.
    pub bright: [f64; 3],
    /// The share of pixels (0..1) whose red, green or blue is 0.
    pub clipped_low: [f64; 3],
    /// ... is 255.
    pub clipped_high: [f64; 3],
}

/// BT.709 luma of 8-bit R'G'B', times 10,000: an integer, so that ties rank the same on every
/// machine.
fn luma(p: &[u8; 3]) -> u32 {
    2126 * p[0] as u32 + 7152 * p[1] as u32 + 722 * p[2] as u32
}

/// Rounded to a tenth of a level (means) or a ten-thousandth (shares): more is noise.
fn round(v: f64, step: f64) -> f64 {
    (v / step).round() * step
}

/// The tones of `img`; `None` for an image without pixels.
pub fn measure(img: &Image) -> Option<Tones> {
    let px = img.px.as_chunks::<3>().0;
    let n = px.len();
    if n == 0 {
        return None;
    }
    // Pixels by luma, ties in their order in the image.
    let mut order: Vec<u32> = (0..n as u32).collect();
    order.sort_by_key(|&i| luma(&px[i as usize]));
    let tenth = (n / 10).max(1);
    let mean = |from: usize| {
        let mut sum = [0u64; 3];
        for &i in &order[from..from + tenth] {
            for (s, v) in sum.iter_mut().zip(px[i as usize]) {
                *s += v as u64;
            }
        }
        sum.map(|s| round(s as f64 / tenth as f64, 0.1))
    };
    let (mut low, mut high) = ([0usize; 3], [0usize; 3]);
    for p in px {
        for c in 0..3 {
            low[c] += usize::from(p[c] == 0);
            high[c] += usize::from(p[c] == 255);
        }
    }
    let share = |k: [usize; 3]| k.map(|k| round(k as f64 / n as f64, 0.0001));
    Some(Tones {
        dark: mean(0),
        mid: mean((n - tenth) / 2),
        bright: mean(n - tenth),
        clipped_low: share(low),
        clipped_high: share(high),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenths_are_taken_by_luma() {
        // 100 pixels: ten of each grey from 0 to 225 in steps of 25, then one row tinted.
        let mut px = Vec::new();
        for k in 0..10u8 {
            for _ in 0..10 {
                px.extend_from_slice(&[k * 25, k * 25, k * 25]);
            }
        }
        let img = Image::from_rgb(10, 10, px.clone()).unwrap();
        let t = measure(&img).unwrap();
        assert_eq!(t.dark, [0.0; 3]);
        assert_eq!(
            t.mid, [112.5; 3],
            "the middle tenth: five of 100 and five of 125"
        );
        assert_eq!(t.bright, [225.0; 3]);
        assert_eq!(t.clipped_low, [0.1; 3]);
        assert_eq!(t.clipped_high, [0.0; 3]);
        // A cool cast in the darks and a warm one in the lights are told apart.
        for p in px.as_chunks_mut::<3>().0.iter_mut() {
            if p[0] == 0 {
                *p = [0, 2, 12];
            } else if p[0] == 225 {
                *p = [255, 224, 180];
            }
        }
        let t = measure(&Image::from_rgb(10, 10, px).unwrap()).unwrap();
        assert_eq!(t.dark, [0.0, 2.0, 12.0]);
        assert_eq!(t.bright, [255.0, 224.0, 180.0]);
        assert_eq!(t.clipped_low, [0.1, 0.0, 0.0]);
        assert_eq!(t.clipped_high, [0.1, 0.0, 0.0]);
    }

    #[test]
    fn small_and_empty_images() {
        let one = Image::from_rgb(1, 1, vec![10, 20, 30]).unwrap();
        let t = measure(&one).unwrap();
        assert_eq!(
            (t.dark, t.mid, t.bright),
            ([10.0, 20.0, 30.0], [10.0, 20.0, 30.0], [10.0, 20.0, 30.0])
        );
        let none = Image {
            w: 0,
            h: 0,
            px: Vec::new(),
        };
        assert_eq!(measure(&none), None);
    }
}
