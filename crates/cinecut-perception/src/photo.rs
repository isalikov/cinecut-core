//! From decoded pictures to what Cinecut shows: YCbCr or RGB samples of 8 to 16 bits, cropped,
//! converted to sRGB, scaled down and turned upright, as 8-bit RGBA with straight alpha.
//!
//! Chroma is interpolated (bilinear) at the place each format puts it, over the whole picture,
//! so tiles that were coded apart join without a seam. Scaling down uses Catmull-Rom's cubic,
//! widened by the factor so nothing aliases, on premultiplied colour so transparent pixels do
//! not darken their neighbours; a picture that keeps its size keeps its values exactly.
//! Rows are made on several threads; each row is computed the same way whatever the threads,
//! so the bytes do not depend on them.

use crate::exif::Orientation;
use crate::icc::Transform;

/// Samples of one plane, row after row without padding.
#[derive(Debug, Clone, PartialEq)]
pub enum Samples {
    U8(Vec<u8>),
    U16(Vec<u16>),
    /// 16-bit samples as a decoder gives them: two bytes each, big-endian (PNG) or
    /// little-endian (FFmpeg's `le` formats); read in place, not copied.
    Bytes16 {
        data: Vec<u8>,
        big_endian: bool,
    },
}

impl Samples {
    #[inline]
    fn get(&self, i: usize) -> f32 {
        match self {
            Samples::U8(v) => f32::from(v[i]),
            Samples::U16(v) => f32::from(v[i]),
            Samples::Bytes16 { data, big_endian } => {
                let b = [data[2 * i], data[2 * i + 1]];
                f32::from(if *big_endian {
                    u16::from_be_bytes(b)
                } else {
                    u16::from_le_bytes(b)
                })
            }
        }
    }

    fn len(&self) -> usize {
        match self {
            Samples::U8(v) => v.len(),
            Samples::U16(v) => v.len(),
            Samples::Bytes16 { data, .. } => data.len() / 2,
        }
    }

    /// `n` zero samples, 8 or 16 bits; an error instead of an abort when memory is short.
    pub fn zeros(n: usize, wide: bool) -> Result<Samples, String> {
        let short = |_| format!("not enough memory for {n} samples");
        Ok(if wide {
            let mut v = Vec::new();
            v.try_reserve_exact(n).map_err(short)?;
            v.resize(n, 0u16);
            Samples::U16(v)
        } else {
            let mut v = Vec::new();
            v.try_reserve_exact(n).map_err(short)?;
            v.resize(n, 0u8);
            Samples::U8(v)
        })
    }
}

/// One plane of samples.
#[derive(Debug, Clone, PartialEq)]
pub struct Plane {
    pub width: u32,
    pub height: u32,
    pub data: Samples,
}

impl Plane {
    #[inline]
    fn at(&self, x: u32, y: u32) -> f32 {
        self.data.get(y as usize * self.width as usize + x as usize)
    }
}

/// Where the first chroma sample lies, in luma samples from the first luma sample (where chroma
/// is halved; the offsets of H.273's chroma sample location types).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Siting {
    pub x: f32,
    pub y: f32,
}

impl Siting {
    /// With the left column, between the two rows (MPEG-2, H.264 and HEVC by default).
    pub const LEFT: Siting = Siting { x: 0.0, y: 0.5 };
    /// In the middle (JPEG, WebP).
    pub const CENTER: Siting = Siting { x: 0.5, y: 0.5 };
    /// With the top left sample.
    pub const TOP_LEFT: Siting = Siting { x: 0.0, y: 0.0 };

    /// H.273's chroma sample location type `n` (0 to 5).
    pub fn of_type(n: u32) -> Siting {
        let (x, y) = match n {
            1 => (0.5, 0.5),
            2 => (0.0, 0.0),
            3 => (0.5, 0.0),
            4 => (0.0, 1.0),
            5 => (0.5, 1.0),
            _ => (0.0, 0.5),
        };
        Siting { x, y }
    }
}

/// How the three planes give red, green and blue (H.273 matrix coefficients).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Matrix {
    /// Y, Cb and Cr with the weights of red and blue in luma.
    Ycbcr {
        kr: f32,
        kb: f32,
    },
    /// The planes are green, blue and red.
    Gbr,
    YCgCo,
}

/// A picture coded as YCbCr (or GBR, YCgCo): planes of the same bit depth.
#[derive(Debug, Clone, PartialEq)]
pub struct Yuv {
    pub y: Plane,
    /// Cb and Cr; none for a grey picture.
    pub chroma: Option<(Plane, Plane)>,
    pub bits: u8,
    pub full_range: bool,
    pub matrix: Matrix,
    /// Chroma has half the columns, half the rows.
    pub halved: (bool, bool),
    pub siting: Siting,
}

impl Yuv {
    /// Empty planes of a picture of `width` x `height` (`chroma` with its halving).
    pub fn new(
        width: u32,
        height: u32,
        bits: u8,
        chroma: Option<(bool, bool)>,
    ) -> Result<Yuv, String> {
        if !(8..=16).contains(&bits) || width == 0 || height == 0 {
            return Err(format!("a picture of {width}x{height} at {bits} bits"));
        }
        let wide = bits > 8;
        let plane = |w: u32, h: u32| -> Result<Plane, String> {
            Ok(Plane {
                width: w,
                height: h,
                data: Samples::zeros(w as usize * h as usize, wide)?,
            })
        };
        let (hx, hy) = chroma.unwrap_or((false, false));
        let (cw, ch) = (
            width.div_ceil(1 << u32::from(hx)),
            height.div_ceil(1 << u32::from(hy)),
        );
        Ok(Yuv {
            y: plane(width, height)?,
            chroma: match chroma {
                Some(_) => Some((plane(cw, ch)?, plane(cw, ch)?)),
                None => None,
            },
            bits,
            full_range: true,
            matrix: Matrix::Ycbcr {
                kr: 0.299,
                kb: 0.114,
            },
            halved: (hx, hy),
            siting: Siting::LEFT,
        })
    }

    /// Bytes of a decoded frame of `w` x `h` in FFmpeg's planar layout of these planes (16-bit
    /// little-endian samples above 8 bits).
    pub fn frame_len(&self, w: u32, h: u32) -> usize {
        let bps = if self.bits > 8 { 2 } else { 1 };
        let luma = w as usize * h as usize;
        let chroma = match self.chroma {
            Some(_) => {
                let cw = w.div_ceil(1 << u32::from(self.halved.0)) as usize;
                let ch = h.div_ceil(1 << u32::from(self.halved.1)) as usize;
                2 * cw * ch
            }
            None => 0,
        };
        (luma + chroma) * bps
    }

    /// Puts a decoded frame of `w` x `h` (layout of [`Yuv::frame_len`]) with its top left at
    /// `(x, y)`; what falls outside the picture is left out. `x` and `y` must be on a chroma
    /// sample (even where chroma is halved).
    pub fn put(&mut self, frame: &[u8], x: u32, y: u32, w: u32, h: u32) -> Result<(), String> {
        if frame.len() != self.frame_len(w, h) {
            return Err("a decoded tile of the wrong size".into());
        }
        let (hx, hy) = (u32::from(self.halved.0), u32::from(self.halved.1));
        if !x.is_multiple_of(1 << hx) || !y.is_multiple_of(1 << hy) {
            return Err("a tile that does not start on a chroma sample".into());
        }
        let bps = if self.bits > 8 { 2 } else { 1 };
        let mut at = 0;
        let mut copy = |p: &mut Plane, x: u32, y: u32, w: u32, h: u32| {
            let n = w as usize * h as usize * bps;
            let src = &frame[at..at + n];
            at += n;
            if x >= p.width || y >= p.height {
                return;
            }
            let cols = (p.width - x).min(w) as usize;
            for r in 0..(p.height - y).min(h) as usize {
                let s = &src[r * w as usize * bps..];
                let d = (y as usize + r) * p.width as usize + x as usize;
                match &mut p.data {
                    Samples::U8(v) => v[d..d + cols].copy_from_slice(&s[..cols]),
                    Samples::U16(v) => {
                        for (o, b) in v[d..d + cols].iter_mut().zip(s.as_chunks::<2>().0) {
                            *o = u16::from_le_bytes([b[0], b[1]]);
                        }
                    }
                    Samples::Bytes16 { data, big_endian } => {
                        let o = &mut data[2 * d..2 * (d + cols)];
                        o.copy_from_slice(&s[..2 * cols]);
                        if *big_endian {
                            for b in o.as_chunks_mut::<2>().0 {
                                b.swap(0, 1);
                            }
                        }
                    }
                }
            }
        };
        copy(&mut self.y, x, y, w, h);
        if let Some((cb, cr)) = &mut self.chroma {
            let (cw, ch) = (w.div_ceil(1 << hx), h.div_ceil(1 << hy));
            copy(cb, x >> hx, y >> hy, cw, ch);
            copy(cr, x >> hx, y >> hy, cw, ch);
        }
        Ok(())
    }

    fn size(&self) -> (u32, u32) {
        (self.y.width, self.y.height)
    }
}

/// A plane of alpha, as large as the picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Alpha {
    pub plane: Plane,
    pub bits: u8,
    pub full_range: bool,
}

/// A decoded picture.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Yuv(Yuv),
    /// Interleaved samples: 1 (grey), 2 (grey, alpha), 3 (RGB) or 4 (RGBA) a pixel, of which
    /// `max` is the largest value.
    Packed {
        width: u32,
        height: u32,
        channels: u8,
        max: u32,
        data: Samples,
    },
}

impl Source {
    pub fn size(&self) -> (u32, u32) {
        match self {
            Source::Yuv(y) => y.size(),
            Source::Packed { width, height, .. } => (*width, *height),
        }
    }
}

/// A decoded picture with its alpha.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub source: Source,
    /// A separate plane of alpha (packed sources with alpha carry it inside).
    pub alpha: Option<Alpha>,
    /// The colour is premultiplied by alpha.
    pub premultiplied: bool,
}

impl Picture {
    pub fn has_alpha(&self) -> bool {
        self.alpha.is_some()
            || matches!(
                self.source,
                Source::Packed {
                    channels: 2 | 4,
                    ..
                }
            )
    }

    /// Checks that the planes are as large as they say.
    fn check(&self) -> Result<(), String> {
        let (w, h) = self.source.size();
        let n = w as usize * h as usize;
        let bad = |what: &str| Err(format!("{what} of the wrong size"));
        match &self.source {
            Source::Yuv(y) => {
                if y.y.data.len() != n {
                    return bad("a luma plane");
                }
                if let Some((cb, cr)) = &y.chroma {
                    let cw = w.div_ceil(1 << u32::from(y.halved.0));
                    let ch = h.div_ceil(1 << u32::from(y.halved.1));
                    for p in [cb, cr] {
                        if (p.width, p.height) != (cw, ch)
                            || p.data.len() != cw as usize * ch as usize
                        {
                            return bad("a chroma plane");
                        }
                    }
                }
            }
            Source::Packed { channels, data, .. } => {
                if !(1..=4).contains(channels) || data.len() != n * usize::from(*channels) {
                    return bad("packed samples");
                }
            }
        }
        if let Some(a) = &self.alpha
            && ((a.plane.width, a.plane.height) != (w, h) || a.plane.data.len() != n)
        {
            return bad("an alpha plane");
        }
        Ok(())
    }
}

/// How a sample becomes 0..1: `(v - offset) * scale`.
#[derive(Debug, Clone, Copy)]
struct Norm {
    offset: f32,
    scale: f32,
}

fn luma_norm(bits: u8, full: bool) -> Norm {
    let k = f32::from(1u16 << (bits - 8));
    if full {
        Norm {
            offset: 0.0,
            scale: 1.0 / ((1u32 << bits) - 1) as f32,
        }
    } else {
        Norm {
            offset: 16.0 * k,
            scale: 1.0 / (219.0 * k),
        }
    }
}

fn chroma_norm(bits: u8, full: bool) -> Norm {
    let k = f32::from(1u16 << (bits - 8));
    let mid = (1u32 << (bits - 1)) as f32;
    if full {
        Norm {
            offset: mid,
            scale: 1.0 / ((1u32 << bits) - 1) as f32,
        }
    } else {
        Norm {
            offset: mid,
            scale: 1.0 / (224.0 * k),
        }
    }
}

/// For each column of a row: the two chroma samples around it and the weight of the second.
fn chroma_taps(x0: u32, w: u32, halved: bool, siting: Siting, cw: u32) -> Vec<(u32, u32, f32)> {
    (x0..x0 + w)
        .map(|x| {
            let c = if halved {
                (x as f32 - siting.x) / 2.0
            } else {
                x as f32
            };
            tap(c, cw)
        })
        .collect()
}

/// The samples at `c` (a position in samples) of a line of `n`: the two around it, clamped at
/// the ends, and the weight of the second.
fn tap(c: f32, n: u32) -> (u32, u32, f32) {
    let last = n.saturating_sub(1) as f32;
    let c = c.clamp(0.0, last);
    let i = c.floor();
    let f = c - i;
    let i = i as u32;
    (i, (i + 1).min(n.saturating_sub(1)), f)
}

/// Makes rows of a picture: red, green, blue and alpha, each 0..1 (straight alpha), in sRGB.
struct Rows<'a> {
    pic: &'a Picture,
    transform: Option<&'a Transform>,
    /// Columns made: the crop's.
    x0: u32,
    w: u32,
    /// Per column: chroma taps (YCbCr with halved columns).
    taps: Vec<(u32, u32, f32)>,
}

impl<'a> Rows<'a> {
    fn new(pic: &'a Picture, transform: Option<&'a Transform>, x0: u32, w: u32) -> Rows<'a> {
        let taps = match &pic.source {
            Source::Yuv(y) => match &y.chroma {
                Some((cb, _)) => chroma_taps(x0, w, y.halved.0, y.siting, cb.width),
                None => Vec::new(),
            },
            Source::Packed { .. } => Vec::new(),
        };
        Rows {
            pic,
            transform,
            x0,
            w,
            taps,
        }
    }

    /// Row `y` (of the whole picture) into `out` (4 values a pixel), and `chroma` as scratch.
    fn make(&self, y: u32, out: &mut [f32], scratch: &mut Vec<f32>) {
        let (x0, w) = (self.x0 as usize, self.w as usize);
        match &self.pic.source {
            Source::Packed {
                width,
                channels,
                max,
                data,
                ..
            } => {
                let k = 1.0 / *max as f32;
                let ch = usize::from(*channels);
                let base = (y as usize * *width as usize + x0) * ch;
                for (i, p) in out.as_chunks_mut::<4>().0.iter_mut().take(w).enumerate() {
                    let s = base + i * ch;
                    let v = |j: usize| data.get(s + j) * k;
                    *p = match ch {
                        1 => [v(0), v(0), v(0), 1.0],
                        2 => [v(0), v(0), v(0), v(1)],
                        3 => [v(0), v(1), v(2), 1.0],
                        _ => [v(0), v(1), v(2), v(3)],
                    };
                }
            }
            Source::Yuv(yuv) => self.yuv_row(yuv, y, out, scratch),
        }
        if let Some(a) = &self.pic.alpha {
            let n = luma_norm(a.bits, a.full_range);
            for (i, p) in out.as_chunks_mut::<4>().0.iter_mut().take(w).enumerate() {
                p[3] = ((a.plane.at(self.x0 + i as u32, y) - n.offset) * n.scale).clamp(0.0, 1.0);
            }
        }
        if self.pic.premultiplied {
            for p in out.as_chunks_mut::<4>().0.iter_mut().take(w) {
                let a = p[3];
                for c in &mut p[..3] {
                    *c = if a > 0.0 { (*c / a).min(1.0) } else { 0.0 };
                }
            }
        }
        for p in out.as_chunks_mut::<4>().0.iter_mut().take(w) {
            for c in &mut p[..3] {
                *c = c.clamp(0.0, 1.0);
            }
        }
        if let Some(t) = self.transform {
            t.apply(&mut out[..w * 4], 4);
        }
    }

    fn yuv_row(&self, yuv: &Yuv, y: u32, out: &mut [f32], scratch: &mut Vec<f32>) {
        let (x0, w) = (self.x0, self.w as usize);
        let gbr = yuv.matrix == Matrix::Gbr;
        let ln = luma_norm(yuv.bits, yuv.full_range);
        let Some((cb, cr)) = &yuv.chroma else {
            for (i, p) in out.as_chunks_mut::<4>().0.iter_mut().take(w).enumerate() {
                let v = (yuv.y.at(x0 + i as u32, y) - ln.offset) * ln.scale;
                *p = [v, v, v, 1.0];
            }
            return;
        };
        // Chroma of this row at the chroma plane's columns: the two rows around it blended.
        let cy = if yuv.halved.1 {
            (y as f32 - yuv.siting.y) / 2.0
        } else {
            y as f32
        };
        let (r0, r1, f) = tap(cy, cb.height);
        let cw = cb.width as usize;
        scratch.clear();
        scratch.resize(2 * cw, 0.0);
        let cn = if gbr {
            ln
        } else {
            chroma_norm(yuv.bits, yuv.full_range)
        };
        for (k, plane) in [cb, cr].into_iter().enumerate() {
            for cx in 0..cw {
                let a = plane.at(cx as u32, r0);
                let b = plane.at(cx as u32, r1);
                scratch[k * cw + cx] = ((a + (b - a) * f) - cn.offset) * cn.scale;
            }
        }
        let (u, v) = scratch.split_at(cw);
        for (i, p) in out.as_chunks_mut::<4>().0.iter_mut().take(w).enumerate() {
            let x = x0 + i as u32;
            let yv = (yuv.y.at(x, y) - ln.offset) * ln.scale;
            let (a, b, t) = if yuv.halved.0 {
                self.taps[i]
            } else {
                (x, x, 0.0)
            };
            let (a, b) = (a as usize, b as usize);
            let c1 = u[a] + (u[b] - u[a]) * t;
            let c2 = v[a] + (v[b] - v[a]) * t;
            *p = match yuv.matrix {
                Matrix::Ycbcr { kr, kb } => {
                    let r = yv + (2.0 - 2.0 * kr) * c2;
                    let b = yv + (2.0 - 2.0 * kb) * c1;
                    let g = (yv - kr * r - kb * b) / (1.0 - kr - kb);
                    [r, g, b, 1.0]
                }
                Matrix::Gbr => [c2, yv, c1, 1.0],
                Matrix::YCgCo => {
                    let t = yv - c1;
                    [t + c2, yv + c1, t - c2, 1.0]
                }
            };
        }
    }
}

/// Catmull-Rom's cubic.
fn cubic(t: f64) -> f64 {
    let t = t.abs();
    if t < 1.0 {
        1.5 * t * t * t - 2.5 * t * t + 1.0
    } else if t < 2.0 {
        -0.5 * t * t * t + 2.5 * t * t - 4.0 * t + 2.0
    } else {
        0.0
    }
}

/// For each output index of `n_out` taken from `n_in` (larger): the first input index and the
/// weights from it on.
fn weights(n_in: u32, n_out: u32) -> Vec<(u32, Vec<f32>)> {
    let scale = f64::from(n_in) / f64::from(n_out);
    let support = 2.0 * scale;
    (0..n_out)
        .map(|o| {
            let centre = (f64::from(o) + 0.5) * scale - 0.5;
            let lo = ((centre - support).ceil().max(0.0)) as u32;
            let hi = ((centre + support).floor() as u32).min(n_in - 1);
            let mut w: Vec<f64> = (lo..=hi)
                .map(|i| cubic((f64::from(i) - centre) / scale))
                .collect();
            let sum: f64 = w.iter().sum();
            for v in &mut w {
                *v /= sum;
            }
            (lo, w.into_iter().map(|v| v as f32).collect())
        })
        .collect()
}

/// Threads to make rows on.
fn threads_for(pixels: u64) -> usize {
    if pixels < 1 << 20 {
        return 1;
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8)
}

#[inline]
fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// The picture's rectangle `crop` (stored as decoded: x, y, width, height), turned by
/// `orientation`, scaled down to `size` (upright; never larger than the crop seen upright) and
/// converted by `transform`: 8-bit RGBA, straight alpha, rows top first.
pub fn render(
    pic: &Picture,
    crop: (u32, u32, u32, u32),
    orientation: Orientation,
    size: (u32, u32),
    transform: Option<&Transform>,
) -> Result<Vec<u8>, String> {
    let threads = threads_for(u64::from(size.0) * u64::from(size.1));
    render_on(pic, crop, orientation, size, transform, threads)
}

fn render_on(
    pic: &Picture,
    crop: (u32, u32, u32, u32),
    orientation: Orientation,
    size: (u32, u32),
    transform: Option<&Transform>,
    threads: usize,
) -> Result<Vec<u8>, String> {
    pic.check()?;
    let (w, h) = pic.source.size();
    let (cx, cy, cw, ch) = crop;
    if cw == 0
        || ch == 0
        || cx.checked_add(cw).is_none_or(|e| e > w)
        || cy.checked_add(ch).is_none_or(|e| e > h)
    {
        return Err(format!(
            "a crop {cw}x{ch}+{cx}+{cy} outside the picture of {w}x{h}"
        ));
    }
    // The size in stored orientation.
    let (sw, sh) = orientation.seen(size);
    if sw == 0 || sh == 0 || sw > cw || sh > ch {
        return Err(format!("{}x{} is not within {cw}x{ch}", size.0, size.1));
    }
    let n = sw as usize * sh as usize * 4;
    let mut stored = Vec::new();
    stored
        .try_reserve_exact(n)
        .map_err(|_| format!("not enough memory for a picture of {sw}x{sh}"))?;
    stored.resize(n, 0u8);
    let rows = Rows::new(pic, transform, cx, cw);
    let band = (sh as usize).div_ceil(threads).max(1);
    if (sw, sh) == (cw, ch) {
        // Same size: each row converted and stored.
        std::thread::scope(|s| {
            for (k, chunk) in stored.chunks_mut(band * sw as usize * 4).enumerate() {
                let rows = &rows;
                s.spawn(move || {
                    let mut line = vec![0.0f32; cw as usize * 4];
                    let mut scratch = Vec::new();
                    for (r, out) in chunk.chunks_exact_mut(sw as usize * 4).enumerate() {
                        let y = cy + (k * band + r) as u32;
                        rows.make(y, &mut line, &mut scratch);
                        for (o, v) in out.iter_mut().zip(&line) {
                            *o = byte(*v);
                        }
                    }
                });
            }
        });
    } else {
        let wx = weights(cw, sw);
        let wy = weights(ch, sh);
        std::thread::scope(|s| {
            for (k, chunk) in stored.chunks_mut(band * sw as usize * 4).enumerate() {
                let (rows, wx, wy) = (&rows, &wx, &wy);
                s.spawn(move || {
                    let mut line = vec![0.0f32; cw as usize * 4];
                    let mut scratch = Vec::new();
                    // Rows scaled across, by the row of the crop they come from.
                    let mut done: std::collections::VecDeque<(u32, Vec<f32>)> = Default::default();
                    let mut acc = vec![0.0f32; sw as usize * 4];
                    for (r, out) in chunk.chunks_exact_mut(sw as usize * 4).enumerate() {
                        let (lo, ws) = &wy[k * band + r];
                        while done.front().is_some_and(|(i, _)| i < lo) {
                            done.pop_front();
                        }
                        acc.iter_mut().for_each(|v| *v = 0.0);
                        for (j, &wgt) in ws.iter().enumerate() {
                            let i = lo + j as u32;
                            if !done.iter().any(|(d, _)| *d == i) {
                                rows.make(cy + i, &mut line, &mut scratch);
                                for p in line.as_chunks_mut::<4>().0.iter_mut() {
                                    let a = p[3];
                                    p[0] *= a;
                                    p[1] *= a;
                                    p[2] *= a;
                                }
                                let mut across = vec![0.0f32; sw as usize * 4];
                                for (o, (x0, xs)) in wx.iter().enumerate() {
                                    let mut px = [0.0f32; 4];
                                    for (t, &v) in xs.iter().enumerate() {
                                        let src = (*x0 as usize + t) * 4;
                                        for c in 0..4 {
                                            px[c] += line[src + c] * v;
                                        }
                                    }
                                    across[o * 4..o * 4 + 4].copy_from_slice(&px);
                                }
                                done.push_back((i, across));
                            }
                            let Some((_, row)) = done.iter().find(|(d, _)| *d == i) else {
                                continue;
                            };
                            for (a, v) in acc.iter_mut().zip(row) {
                                *a += v * wgt;
                            }
                        }
                        for (o, p) in out
                            .as_chunks_mut::<4>()
                            .0
                            .iter_mut()
                            .zip(acc.as_chunks::<4>().0.iter())
                        {
                            let a = p[3].clamp(0.0, 1.0);
                            let un = |c: f32| if a > 0.0 { c / a } else { 0.0 };
                            *o = [byte(un(p[0])), byte(un(p[1])), byte(un(p[2])), byte(a)];
                        }
                    }
                });
            }
        });
    }
    Ok(turn(stored, (sw, sh), orientation))
}

/// The stored picture `px` of `size` turned by `o`.
fn turn(mut px: Vec<u8>, (w, h): (u32, u32), o: Orientation) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    if !o.swap {
        if o.flip_y {
            for y in 0..h / 2 {
                let (top, bottom) = px.split_at_mut((h - 1 - y) * w * 4);
                top[y * w * 4..(y + 1) * w * 4].swap_with_slice(&mut bottom[..w * 4]);
            }
        }
        if o.flip_x {
            for row in px.chunks_exact_mut(w * 4) {
                for x in 0..w / 2 {
                    for c in 0..4 {
                        row.swap(x * 4 + c, (w - 1 - x) * 4 + c);
                    }
                }
            }
        }
        return px;
    }
    // Seen: h x w. Seen (u, v) shows stored (x, y) with x = v or w-1-v, y = u or h-1-u.
    let mut out = vec![0u8; px.len()];
    for (v, row) in out.chunks_exact_mut(h * 4).enumerate() {
        let x = if o.flip_x { w - 1 - v } else { v };
        for u in 0..h {
            let y = if o.flip_y { h - 1 - u } else { u };
            row[u * 4..u * 4 + 4].copy_from_slice(&px[(y * w + x) * 4..(y * w + x) * 4 + 4]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(w: u32, h: u32, channels: u8, f: impl Fn(u32, u32, usize) -> u8) -> Picture {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                for c in 0..usize::from(channels) {
                    data.push(f(x, y, c));
                }
            }
        }
        Picture {
            source: Source::Packed {
                width: w,
                height: h,
                channels,
                max: 255,
                data: Samples::U8(data),
            },
            alpha: None,
            premultiplied: false,
        }
    }

    #[test]
    fn same_size_keeps_every_value() {
        let pic = packed(7, 5, 4, |x, y, c| (x * 37 + y * 11 + c as u32 * 5) as u8);
        let out = render(&pic, (0, 0, 7, 5), Orientation::UPRIGHT, (7, 5), None).unwrap();
        let Source::Packed {
            data: Samples::U8(want),
            ..
        } = &pic.source
        else {
            unreachable!()
        };
        assert_eq!(&out, want);
    }

    #[test]
    fn every_orientation_puts_pixels_where_exif_says() {
        let pic = packed(5, 3, 3, |x, y, c| (x * 10 + y * 50 + c as u32) as u8);
        for n in 1..=8u16 {
            let o = Orientation::exif(n);
            let (sw, sh) = o.seen((5, 3));
            let out = render(&pic, (0, 0, 5, 3), o, (sw, sh), None).unwrap();
            for v in 0..sh {
                for u in 0..sw {
                    let (x, y, _, _) = o.stored_rect((5, 3), (u, v, 1, 1));
                    let i = ((v * sw + u) * 4) as usize;
                    assert_eq!(
                        out[i],
                        (x * 10 + y * 50) as u8,
                        "orientation {n} at {u},{v}"
                    );
                    assert_eq!(out[i + 3], 255);
                }
            }
        }
    }

    #[test]
    fn crop_then_turn() {
        let pic = packed(6, 4, 1, |x, y, _| (x + 10 * y) as u8);
        // Columns 1..4, rows 2..4, turned a quarter clockwise: 2 wide, 3 high.
        let out = render(&pic, (1, 2, 3, 2), Orientation::exif(6), (2, 3), None).unwrap();
        let grey: Vec<u8> = out.chunks(4).map(|p| p[0]).collect();
        assert_eq!(grey, vec![31, 21, 32, 22, 33, 23]);
    }

    fn yuv420(w: u32, h: u32, f: impl Fn(u32, u32) -> (u8, u8, u8)) -> Yuv {
        let mut p = Yuv::new(w, h, 8, Some((true, true))).unwrap();
        let mut frame = Vec::new();
        for y in 0..h {
            for x in 0..w {
                frame.push(f(x, y).0);
            }
        }
        for k in [1, 2] {
            for y in 0..h.div_ceil(2) {
                for x in 0..w.div_ceil(2) {
                    let (_, u, v) = f(2 * x, 2 * y);
                    frame.push(if k == 1 { u } else { v });
                }
            }
        }
        p.put(&frame, 0, 0, w, h).unwrap();
        p
    }

    #[test]
    fn full_and_limited_range_white_black_and_grey() {
        for full in [true, false] {
            let (lo, hi) = if full { (0, 255) } else { (16, 235) };
            let mut p = yuv420(4, 2, |x, _| (if x < 2 { lo } else { hi }, 128, 128));
            p.full_range = full;
            let pic = Picture {
                source: Source::Yuv(p),
                alpha: None,
                premultiplied: false,
            };
            let out = render(&pic, (0, 0, 4, 2), Orientation::UPRIGHT, (4, 2), None).unwrap();
            assert_eq!(&out[..4], &[0, 0, 0, 255], "{full}");
            assert_eq!(&out[8..12], &[255, 255, 255, 255], "{full}");
        }
    }

    #[test]
    fn bt601_red_of_ffmpeg() {
        // Limited range BT.601 red as FFmpeg codes sRGB (255, 0, 0): Y 81, Cb 90, Cr 240.
        let mut p = yuv420(2, 2, |_, _| (81, 90, 240));
        p.full_range = false;
        let pic = Picture {
            source: Source::Yuv(p),
            alpha: None,
            premultiplied: false,
        };
        let out = render(&pic, (0, 0, 2, 2), Orientation::UPRIGHT, (2, 2), None).unwrap();
        assert!(
            out[0] >= 253 && out[1] <= 2 && out[2] <= 2,
            "{:?}",
            &out[..4]
        );
    }

    #[test]
    fn tiles_join_without_a_seam() {
        // Chroma that changes smoothly, put as two tiles: the same as put whole.
        let f = |x: u32, y: u32| {
            (
                100 + (x % 50) as u8,
                (60 + 3 * x) as u8,
                (200 - 2 * y) as u8,
            )
        };
        let whole = yuv420(16, 8, f);
        let mut tiled = Yuv::new(16, 8, 8, Some((true, true))).unwrap();
        for tx in 0..2 {
            let mut frame = Vec::new();
            for y in 0..8 {
                for x in 0..8 {
                    frame.push(f(tx * 8 + x, y).0);
                }
            }
            for k in [1, 2] {
                for y in 0..4 {
                    for x in 0..4 {
                        let (_, u, v) = f(tx * 8 + 2 * x, 2 * y);
                        frame.push(if k == 1 { u } else { v });
                    }
                }
            }
            tiled.put(&frame, tx * 8, 0, 8, 8).unwrap();
        }
        assert_eq!(whole, tiled);
        let pic = |p: Yuv| Picture {
            source: Source::Yuv(p),
            alpha: None,
            premultiplied: false,
        };
        let a = render(
            &pic(whole),
            (0, 0, 16, 8),
            Orientation::UPRIGHT,
            (16, 8),
            None,
        )
        .unwrap();
        let b = render(
            &pic(tiled),
            (0, 0, 16, 8),
            Orientation::UPRIGHT,
            (16, 8),
            None,
        )
        .unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn scaling_down_averages_and_keeps_flat_areas() {
        let pic = packed(64, 32, 3, |x, _, _| if x < 32 { 40 } else { 200 });
        let out = render(&pic, (0, 0, 64, 32), Orientation::UPRIGHT, (16, 8), None).unwrap();
        assert_eq!(&out[..4], &[40, 40, 40, 255]);
        assert_eq!(&out[out.len() - 4..], &[200, 200, 200, 255]);
        // A one-pixel checkerboard averages to its mean, without aliasing.
        let pic = packed(64, 64, 1, |x, y, _| if (x + y) % 2 == 0 { 0 } else { 254 });
        let out = render(&pic, (0, 0, 64, 64), Orientation::UPRIGHT, (13, 13), None).unwrap();
        for p in out.chunks(4) {
            assert!((p[0] as i32 - 127).abs() <= 3, "{}", p[0]);
        }
    }

    #[test]
    fn transparent_pixels_do_not_darken_their_neighbours() {
        // Red where opaque, black where transparent.
        let pic = packed(8, 2, 4, |x, _, c| match (x < 4, c) {
            (true, 0) | (true, 3) => 255,
            _ => 0,
        });
        let out = render(&pic, (0, 0, 8, 2), Orientation::UPRIGHT, (4, 1), None).unwrap();
        for p in out.chunks(4).filter(|p| p[3] > 0) {
            assert_eq!(&p[..3], &[255, 0, 0], "{p:?}");
        }
    }

    #[test]
    fn the_same_bytes_whatever_the_threads() {
        let pic = packed(300, 160, 4, |x, y, c| {
            ((x * 7 + y * 13 + c as u32 * 29) % 251) as u8
        });
        for (size, o) in [
            ((150, 78), Orientation::UPRIGHT),
            ((70, 133), Orientation::exif(7)),
            ((297, 150), Orientation::exif(3)),
        ] {
            let (sw, sh) = o.seen(size);
            let crop = (3, 5, 297.min(sw.max(150)), 150);
            let crop = (crop.0, crop.1, crop.2.max(sw), crop.3.max(sh));
            let one = render_on(&pic, crop, o, size, None, 1).unwrap();
            for threads in [2, 3, 8] {
                assert_eq!(
                    one,
                    render_on(&pic, crop, o, size, None, threads).unwrap(),
                    "{threads}"
                );
            }
        }
    }

    #[test]
    fn bad_planes_and_crops_are_errors() {
        let pic = packed(4, 4, 3, |_, _, _| 0);
        assert!(render(&pic, (2, 0, 3, 4), Orientation::UPRIGHT, (3, 4), None).is_err());
        assert!(render(&pic, (0, 0, 4, 4), Orientation::UPRIGHT, (5, 4), None).is_err());
        let mut short = pic.clone();
        if let Source::Packed {
            data: Samples::U8(v),
            ..
        } = &mut short.source
        {
            v.pop();
        }
        assert!(render(&short, (0, 0, 4, 4), Orientation::UPRIGHT, (4, 4), None).is_err());
        let mut y = Yuv::new(4, 4, 8, Some((true, true))).unwrap();
        assert!(y.put(&[0; 10], 0, 0, 4, 4).is_err());
        assert!(y.put(&[0; 6], 1, 0, 2, 2).is_err());
    }
}
