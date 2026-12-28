//! Pictures (photos, logos) read as stills: what they are, their pixels upright in sRGB, and a
//! prepared copy that FFmpeg and the painters read.
//!
//! PNG and JPEG are decoded here (`png`, `zune-jpeg`). HEIC, HEIF and AVIF are taken apart here
//! ([`cinecut_perception::heif`]) and only their coded tiles go to FFmpeg's HEVC and AV1
//! decoders, which every FFmpeg since 6.0 has (FFmpeg's own reading of these files differs by
//! version: 6.1 refuses HEIC, 8.0 shows the first tile of a grid). WebP and TIFF are decoded by
//! FFmpeg, their headers read here. Every decoder gives its samples as stored, never turned or
//! converted (`-noautorotate`, no `-pix_fmt` where the native format is read), and the rest is
//! done once, in [`cinecut_perception::photo`]: YCbCr to RGB at the range and matrix the file
//! states, chroma at its place, the crop, the colour to sRGB (an ICC profile, `nclx`, PNG's
//! `cICP`, `gAMA` and `cHRM`, EXIF's Adobe RGB), scaling down, and the orientation (EXIF 1 to 8
//! in JPEG, PNG, TIFF and WebP; `irot`, `imir` and `clap` in HEIF and AVIF, where EXIF does not
//! count).
//!
//! What is not read is refused with its reason: CMYK, animated WebP, other HEIF kinds. The
//! first page of a TIFF and the first picture of an animated PNG are read.

use crate::backend::Backend;
use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use crate::tmp::TempDir;
use cinecut_perception::exif::{self, Orientation};
use cinecut_perception::heif::{self, Codec, Coded, Heif};
use cinecut_perception::icc::{self, Colour, Nclx};
use cinecut_perception::photo::{
    self, Alpha, Matrix, Picture, Plane, Samples, Siting, Source, Yuv,
};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

/// What a picture file is, read from its headers only (no pixels decoded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StillInfo {
    /// png, jpeg, heic, avif, webp, tiff.
    pub codec: String,
    /// Upright.
    pub width: u32,
    pub height: u32,
    pub alpha: bool,
    /// The name of the colour profile when it is not sRGB, or of one read as sRGB though it
    /// says otherwise (with the reason).
    pub profile: Option<String>,
    /// The pixels as the file stores them are the picture `read` gives: upright, and their values
    /// need no conversion to sRGB. False for a turned file, and for one whose profile, cICP, gAMA,
    /// cHRM or EXIF colour space changes its values. True also when `profile` names one read as
    /// sRGB anyway (nothing changes). False too where a plain decoder of the file gives other
    /// values than `read`: 16 bits (rounded to 8 here), premultiplied alpha, a crop (HEIF's
    /// `clap`), and pictures stored as YCbCr that `read` converts by its own rules (HEIC, AVIF,
    /// lossy WebP).
    pub as_stored: bool,
}

/// An upright picture: straight alpha, 8 bits a channel, sRGB values (what `resvg` and the
/// renders of drawings take as BT.709 values, D46).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Still {
    pub width: u32,
    pub height: u32,
    pub alpha: bool,
    /// RGBA, rows top first.
    pub rgba: Vec<u8>,
}

/// Extensions of the picture files read as stills.
pub const STILL_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "heic", "heif", "avif", "webp", "tif", "tiff",
];

/// Pixels of the largest picture read, and of the coded tiles of one.
const MAX_PIXELS: u64 = 200_000_000;
/// Bytes of a JPEG, HEIF, AVIF or WebP file, read whole (PNG and TIFF are read in pieces).
const MAX_FILE: u64 = 1 << 30;
/// How long a decoder may take.
const DECODE_SECS: u64 = 300;

/// True for a file whose extension says it is a picture.
pub fn is_still(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    STILL_EXTENSIONS.contains(&ext.as_str())
}

/// What the picture at `path` is. Reads its headers only; FFmpeg is not run.
pub fn info(
    _backend: &Backend,
    path: &Path,
    cancel: &CancelToken,
) -> Result<StillInfo, MediaError> {
    if cancel.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    Ok(head(path)?.0.info())
}

/// The size `(w, h)` scaled down (never up), keeping its proportions, to at most `within`.
pub fn within_size((w, h): (u32, u32), within: Option<(u32, u32)>) -> (u32, u32) {
    let Some((mw, mh)) = within else {
        return (w, h);
    };
    if w <= mw && h <= mh {
        return (w, h);
    }
    let (w64, h64) = (u64::from(w), u64::from(h));
    // The smaller of the two ratios, rounded to nearest, at least one pixel.
    let by_w = (u64::from(mw), (h64 * u64::from(mw) + w64 / 2) / w64);
    let by_h = ((w64 * u64::from(mh) + h64 / 2) / h64, u64::from(mh));
    let (a, b) = if by_w.1 <= u64::from(mh) { by_w } else { by_h };
    (a.max(1) as u32, b.max(1) as u32)
}

/// The picture at `path`, upright, in sRGB, scaled down to `within`.
pub fn read(
    backend: &Backend,
    path: &Path,
    within: Option<(u32, u32)>,
    cancel: &CancelToken,
) -> Result<Still, MediaError> {
    Ok(read_with_head(backend, path, within, cancel)?.1)
}

/// The picture at `path` as a PNG file `out` (upright, sRGB, scaled down to `within`; RGB, or
/// RGBA when the picture has alpha; no colour chunks), written beside it and renamed into place;
/// what FFmpeg and the painters read afterwards. Its info, at the size written.
pub fn prepare(
    backend: &Backend,
    path: &Path,
    within: Option<(u32, u32)>,
    out: &Path,
    cancel: &CancelToken,
) -> Result<StillInfo, MediaError> {
    let (head, still) = read_with_head(backend, path, within, cancel)?;
    write_png(&still, out)?;
    Ok(StillInfo {
        width: still.width,
        height: still.height,
        ..head.info()
    })
}

fn read_with_head(
    backend: &Backend,
    path: &Path,
    within: Option<(u32, u32)>,
    cancel: &CancelToken,
) -> Result<(Head, Still), MediaError> {
    if cancel.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    let (head, bytes) = head(path)?;
    let pic = match &head.kind {
        Kind::Png => png_picture(path)?,
        Kind::Jpeg => jpeg_picture(bytes.as_deref().unwrap_or_default())?,
        Kind::Heif(h) => heif_picture(backend, bytes.as_deref().unwrap_or_default(), h, cancel)?,
        Kind::Webp(w) => webp_picture(backend, path, w, head.size, cancel)?,
        Kind::Tiff { associated } => {
            tiff_picture(backend, path, head.size, head.alpha, *associated, cancel)?
        }
    };
    drop(bytes);
    if pic.source.size() != head.size {
        return Err(MediaError::Unsupported(format!(
            "the decoder gave a picture of {}x{} for one of {}x{}",
            pic.source.size().0,
            pic.source.size().1,
            head.size.0,
            head.size.1
        )));
    }
    if cancel.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    let still = head.render(&pic, within)?;
    Ok((head, still))
}

/// What a picture file is and how it is read, from its headers.
struct Head {
    codec: &'static str,
    /// The decoded picture's size.
    size: (u32, u32),
    /// The part of it shown (x, y, width, height), and how that part is turned.
    crop: (u32, u32, u32, u32),
    orientation: Orientation,
    alpha: bool,
    colour: Colour,
    /// A plain decoder of the file gives the values `read` starts from: 8-bit RGB or grey with
    /// straight alpha, not samples that `read` converts by its own rules.
    plain: bool,
    kind: Kind,
}

enum Kind {
    Png,
    Jpeg,
    Heif(Box<Heif>),
    Webp(Webp),
    /// `associated`: the colour is premultiplied by alpha.
    Tiff {
        associated: bool,
    },
}

struct Webp {
    lossless: bool,
    alpha: bool,
}

impl Head {
    fn info(&self) -> StillInfo {
        let (width, height) = self.upright();
        // The test that `read` makes too: no transform for what is sRGB.
        let srgb = self.colour.is_srgb();
        StillInfo {
            codec: self.codec.into(),
            width,
            height,
            alpha: self.alpha,
            profile: profile_name(&self.colour, srgb),
            as_stored: self.plain
                && srgb
                && self.orientation == Orientation::UPRIGHT
                && self.crop == (0, 0, self.size.0, self.size.1),
        }
    }

    fn upright(&self) -> (u32, u32) {
        self.orientation.seen((self.crop.2, self.crop.3))
    }

    fn render(&self, pic: &Picture, within: Option<(u32, u32)>) -> Result<Still, MediaError> {
        let size = within_size(self.upright(), within);
        let transform = self.colour.transform();
        let rgba = photo::render(pic, self.crop, self.orientation, size, transform.as_ref())
            .map_err(MediaError::Unsupported)?;
        Ok(Still {
            width: size.0,
            height: size.1,
            alpha: self.alpha,
            rgba,
        })
    }
}

/// What `StillInfo::profile` says of a description of colour (`srgb`: [`Colour::is_srgb`]).
fn profile_name(c: &Colour, srgb: bool) -> Option<String> {
    if c.approximate || !srgb {
        Some(
            c.name
                .clone()
                .unwrap_or_else(|| "an unnamed colour profile".into()),
        )
    } else {
        None
    }
}

fn icc_colour(profile: &[u8]) -> Colour {
    Colour::from_icc(profile).unwrap_or_else(|e| {
        Colour::srgb_named(format!(
            "a colour profile that cannot be read ({e}), read as sRGB"
        ))
    })
}

fn io(path: &Path, e: std::io::Error) -> MediaError {
    MediaError::Io(format!("cannot read '{}': {e}", path.display()))
}

/// A file that is damaged or of a kind not read, with what the parser said.
fn bad(m: String) -> MediaError {
    match m.strip_prefix("unsupported: ") {
        Some(rest) => MediaError::Unsupported(rest.to_string()),
        None => MediaError::Unsupported(m),
    }
}

fn os(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// A buffer of `n` zero bytes, or an error when memory is short.
fn zeros(n: usize) -> Result<Vec<u8>, MediaError> {
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| MediaError::TooLarge(format!("no memory for {n} bytes of a picture")))?;
    v.resize(n, 0);
    Ok(v)
}

fn check_pixels(w: u32, h: u32) -> Result<(), MediaError> {
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(MediaError::Unsupported(format!(
            "a picture of {w}x{h} pixels (at most {MAX_PIXELS} are read)"
        )));
    }
    Ok(())
}

/// What the file at `path` is; the whole file for the kinds read whole.
fn head(path: &Path) -> Result<(Head, Option<Vec<u8>>), MediaError> {
    let mut f = File::open(path).map_err(|e| io(path, e))?;
    let mut magic = [0u8; 16];
    let mut n = 0;
    while n < magic.len() {
        match f.read(&mut magic[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io(path, e)),
        }
    }
    let m = &magic[..n];
    let tiff = [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"]
        .iter()
        .any(|t| m.starts_with(&t[..]));
    let (head, bytes) = if m.starts_with(b"\x89PNG\r\n\x1a\n") {
        (png_head(path)?, None)
    } else if tiff {
        (tiff_head(path, f)?, None)
    } else if m.starts_with(&[0xFF, 0xD8, 0xFF])
        || m.get(4..8) == Some(b"ftyp")
        || (m.starts_with(b"RIFF") && m.get(8..12) == Some(b"WEBP"))
    {
        let len = f.metadata().map_err(|e| io(path, e))?.len();
        if len > MAX_FILE {
            return Err(MediaError::Unsupported(format!(
                "a picture file of {len} bytes (at most {MAX_FILE} are read)"
            )));
        }
        f.seek(SeekFrom::Start(0)).map_err(|e| io(path, e))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len as usize)
            .map_err(|_| MediaError::TooLarge(format!("no memory for a file of {len} bytes")))?;
        f.take(MAX_FILE)
            .read_to_end(&mut bytes)
            .map_err(|e| io(path, e))?;
        let head = if m.starts_with(&[0xFF, 0xD8, 0xFF]) {
            jpeg_head(&bytes)?
        } else if m.starts_with(b"RIFF") {
            webp_head(&bytes)?
        } else {
            heif_head(&bytes)?
        };
        (head, Some(bytes))
    } else {
        return Err(MediaError::Unsupported(
            "not a picture of a kind read here (PNG, JPEG, HEIC, HEIF, AVIF, WebP, TIFF)".into(),
        ));
    };
    check_pixels(head.size.0, head.size.1)?;
    Ok((head, bytes))
}

// ------------------------------------------------------------------------------------- PNG

fn png_decoder(path: &Path) -> Result<png::Reader<BufReader<File>>, MediaError> {
    let f = File::open(path).map_err(|e| io(path, e))?;
    let mut d = png::Decoder::new(BufReader::new(f));
    // Palettes and fewer than 8 bits to 8 bits, tRNS to alpha; 16 bits stay.
    d.set_transformations(png::Transformations::EXPAND);
    d.set_ignore_text_chunk(true);
    d.read_info().map_err(png_error)
}

fn png_error(e: png::DecodingError) -> MediaError {
    MediaError::Unsupported(format!("a damaged or unsupported PNG file: {e}"))
}

fn png_head(path: &Path) -> Result<Head, MediaError> {
    let r = png_decoder(path)?;
    let i = r.info();
    let (w, h) = (i.width, i.height);
    let alpha = matches!(
        i.color_type,
        png::ColorType::GrayscaleAlpha | png::ColorType::Rgba
    ) || i.trns.is_some();
    let orientation = i
        .exif_metadata
        .as_deref()
        .and_then(exif::orientation)
        .map_or(Orientation::UPRIGHT, Orientation::exif);
    Ok(Head {
        codec: "png",
        size: (w, h),
        crop: (0, 0, w, h),
        orientation,
        alpha,
        colour: png_colour(i),
        // 16 bits are rounded to 8 here; plain decoders keep the high byte.
        plain: i.bit_depth != png::BitDepth::Sixteen,
        kind: Kind::Png,
    })
}

/// PNG's description of colour: `cICP` first, then `iCCP`, `sRGB`, `gAMA` and `cHRM`.
fn png_colour(i: &png::Info) -> Colour {
    if let Some(c) = &i.coding_independent_code_points {
        // Content light level in units of 0.0001 cd/m².
        let peak = (i.content_light_level)
            .map(|l| f64::from(l.max_content_light_level) / 10_000.0)
            .filter(|&p| p > 0.0);
        let n = Nclx {
            primaries: c.color_primaries.into(),
            transfer: c.transfer_function.into(),
            matrix: c.matrix_coefficients.into(),
            full_range: c.is_video_full_range_image,
        };
        return Colour::from_nclx(&n, peak);
    }
    if let Some(p) = &i.icc_profile {
        return icc_colour(p);
    }
    if i.srgb.is_some() {
        return Colour::srgb();
    }
    let gama = i.gama_chunk.map(png::ScaledFloat::into_scaled);
    let chrm = i.chrm_chunk.map(|c| {
        [c.white, c.red, c.green, c.blue]
            .map(|(x, y)| [x.into_scaled(), y.into_scaled()])
            .concat()
    });
    let chrm = chrm.and_then(|v| <[u32; 8]>::try_from(v).ok());
    Colour::from_png(gama, chrm)
}

fn png_picture(path: &Path) -> Result<Picture, MediaError> {
    let mut r = png_decoder(path)?;
    let (color, depth) = r.output_color_type();
    let channels = match color {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => {
            return Err(MediaError::Unsupported(
                "a PNG palette left unexpanded".into(),
            ));
        }
    };
    let n = r
        .output_buffer_size()
        .ok_or_else(|| MediaError::TooLarge("a PNG picture too large for memory".into()))?;
    let mut buf = zeros(n)?;
    let out = r.next_frame(&mut buf).map_err(png_error)?;
    let wide = depth == png::BitDepth::Sixteen;
    let row = out.width as usize * channels * if wide { 2 } else { 1 };
    if out.line_size != row {
        return Err(MediaError::Unsupported(
            "a PNG of rows of an unexpected size".into(),
        ));
    }
    buf.truncate(row * out.height as usize);
    Ok(Picture {
        source: Source::Packed {
            width: out.width,
            height: out.height,
            channels: channels as u8,
            max: if wide { 65_535 } else { 255 },
            data: if wide {
                Samples::Bytes16 {
                    data: buf,
                    big_endian: true,
                }
            } else {
                Samples::U8(buf)
            },
        },
        alpha: None,
        premultiplied: false,
    })
}

// ------------------------------------------------------------------------------------ JPEG

fn jpeg_options(out: ColorSpace) -> DecoderOptions {
    // Scalar code only: the same bytes on every machine.
    DecoderOptions::default()
        .jpeg_set_out_colorspace(out)
        .set_max_width(65_535)
        .set_max_height(65_535)
        .set_use_unsafe(false)
}

fn jpeg_error(e: zune_jpeg::errors::DecodeErrors) -> MediaError {
    MediaError::Unsupported(format!("a damaged or unsupported JPEG file: {e}"))
}

fn jpeg_head(bytes: &[u8]) -> Result<Head, MediaError> {
    let mut d = JpegDecoder::new_with_options(Cursor::new(bytes), jpeg_options(ColorSpace::RGB));
    d.decode_headers().map_err(jpeg_error)?;
    if matches!(
        d.input_colorspace(),
        Some(ColorSpace::CMYK | ColorSpace::YCCK)
    ) {
        return Err(MediaError::Unsupported(
            "a CMYK JPEG, which is not read (save it as RGB)".into(),
        ));
    }
    let i = d
        .info()
        .ok_or_else(|| MediaError::Unsupported("a JPEG file without a picture".into()))?;
    let (w, h) = (u32::from(i.width), u32::from(i.height));
    let exif = d.exif().cloned();
    let colour = match d.icc_profile() {
        Some(p) => icc_colour(&p),
        None if exif.as_deref().is_some_and(exif::adobe_rgb) => Colour::adobe_rgb(),
        None => Colour::srgb(),
    };
    let orientation = exif
        .as_deref()
        .and_then(exif::orientation)
        .map_or(Orientation::UPRIGHT, Orientation::exif);
    Ok(Head {
        codec: "jpeg",
        size: (w, h),
        crop: (0, 0, w, h),
        orientation,
        alpha: false,
        colour,
        plain: true,
        kind: Kind::Jpeg,
    })
}

fn jpeg_picture(bytes: &[u8]) -> Result<Picture, MediaError> {
    let mut d = JpegDecoder::new_with_options(Cursor::new(bytes), jpeg_options(ColorSpace::RGB));
    d.decode_headers().map_err(jpeg_error)?;
    let grey = d.input_colorspace() == Some(ColorSpace::Luma);
    if grey {
        d = JpegDecoder::new_with_options(Cursor::new(bytes), jpeg_options(ColorSpace::Luma));
    }
    let px = d.decode().map_err(jpeg_error)?;
    let i = d
        .info()
        .ok_or_else(|| MediaError::Unsupported("a JPEG file without a picture".into()))?;
    Ok(Picture {
        source: Source::Packed {
            width: u32::from(i.width),
            height: u32::from(i.height),
            channels: if grey { 1 } else { 3 },
            max: 255,
            data: Samples::U8(px),
        },
        alpha: None,
        premultiplied: false,
    })
}

// ---------------------------------------------------------------------------- HEIF and AVIF

fn heif_head(bytes: &[u8]) -> Result<Head, MediaError> {
    let h = heif::parse(bytes).map_err(bad)?;
    for c in std::iter::once(&h.picture).chain(h.alpha.as_ref()) {
        let tile = u64::from(c.tile_width) * u64::from(c.tile_height);
        if tile > MAX_PIXELS || tile * c.tiles.len() as u64 > 2 * MAX_PIXELS {
            return Err(MediaError::Unsupported(format!(
                "a picture coded in {} tiles of {}x{}",
                c.tiles.len(),
                c.tile_width,
                c.tile_height
            )));
        }
    }
    let n = described(&h);
    yuv_matrix(&n)?;
    let colour = match h.icc.as_ref().and_then(|r| bytes.get(r.clone())) {
        Some(p) => icc_colour(p),
        None => Colour::from_nclx(&n, h.peak),
    };
    Ok(Head {
        codec: match h.picture.codec {
            Codec::Hevc => "heic",
            Codec::Av1 => "avif",
        },
        size: (h.picture.width, h.picture.height),
        crop: h.crop,
        orientation: h.orientation,
        alpha: h.alpha.is_some(),
        colour,
        // Tiles of YCbCr, converted here by the rules of `described` and `photo`.
        plain: false,
        kind: Kind::Heif(Box::new(h)),
    })
}

/// A HEIF picture's description of colour: the file's (`colr nclx`), and what that leaves
/// unspecified from the coded stream's; the range from the file's when it has one.
fn described(h: &Heif) -> Nclx {
    let (file, stream) = (h.nclx, h.picture.coding.nclx);
    let pick = |f: fn(&Nclx) -> u16| {
        (file.as_ref().map(f).filter(|&v| v != 2))
            .or_else(|| stream.as_ref().map(f).filter(|&v| v != 2))
            .unwrap_or(2)
    };
    Nclx {
        primaries: pick(|n| n.primaries),
        transfer: pick(|n| n.transfer),
        matrix: pick(|n| n.matrix),
        full_range: file.map_or(h.picture.coding.full_range, |n| n.full_range),
    }
}

/// The matrix of YCbCr samples described by `n` (H.273's codes; unspecified ones are BT.601's).
fn yuv_matrix(n: &Nclx) -> Result<Matrix, MediaError> {
    match n.matrix {
        0 => Ok(Matrix::Gbr),
        8 => Ok(Matrix::YCgCo),
        11 | 14.. => Err(MediaError::Unsupported(format!(
            "a picture coded with matrix {} (H.273), which is not read",
            n.matrix
        ))),
        m => {
            let (kr, kb) = icc::luma_weights(m, n.primaries).unwrap_or((0.299, 0.114));
            Ok(Matrix::Ycbcr {
                kr: kr as f32,
                kb: kb as f32,
            })
        }
    }
}

fn heif_picture(
    backend: &Backend,
    bytes: &[u8],
    h: &Heif,
    cancel: &CancelToken,
) -> Result<Picture, MediaError> {
    let dir = TempDir::new("still")?;
    let n = described(h);
    let mut yuv = decode_tiles(backend, bytes, &h.picture, &dir, "picture", cancel)?;
    yuv.full_range = n.full_range;
    yuv.matrix = yuv_matrix(&n)?;
    yuv.siting = h.picture.coding.siting();
    let alpha = match &h.alpha {
        Some(a) => {
            let y = decode_tiles(backend, bytes, a, &dir, "alpha", cancel)?;
            // Alpha is full range, as libheif and libavif read it.
            Some(Alpha {
                plane: y.y,
                bits: y.bits,
                full_range: true,
            })
        }
        None => None,
    };
    Ok(Picture {
        source: Source::Yuv(yuv),
        alpha,
        premultiplied: h.premultiplied,
    })
}

/// FFmpeg's arguments that decode `input` (as `format`) to raw frames on stdout, as decoded:
/// no turn by FFmpeg, no conversion unless `pix_fmt` asks for one.
fn decode_args(
    input: &Path,
    format: &str,
    frames: Option<u32>,
    pix_fmt: Option<&str>,
) -> Vec<OsString> {
    let mut a = os(&[
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-noautorotate",
        "-protocol_whitelist",
        "file",
        "-f",
        format,
        "-i",
    ]);
    a.push(Backend::input(input));
    a.extend(os(&["-map", "0:v:0"]));
    if let Some(n) = frames {
        a.extend(os(&["-frames:v", &n.to_string()]));
    }
    a.extend(os(&["-fps_mode", "passthrough"]));
    if let Some(p) = pix_fmt {
        a.extend(os(&["-pix_fmt", p]));
    }
    a.extend(os(&["-f", "rawvideo", "pipe:1"]));
    a
}

/// The planes of coded picture `c`: its tiles decoded by FFmpeg in their native format, put
/// together here.
fn decode_tiles(
    backend: &Backend,
    file: &[u8],
    c: &Coded,
    dir: &TempDir,
    name: &str,
    cancel: &CancelToken,
) -> Result<Yuv, MediaError> {
    let (stream, format) = heif::stream(file, c).map_err(bad)?;
    let input = dir.path().join(format!("{name}.{format}"));
    std::fs::write(&input, &stream)
        .map_err(|e| MediaError::Io(format!("cannot write '{}': {e}", input.display())))?;
    drop(stream);
    let mut yuv = Yuv::new(c.width, c.height, c.coding.bits, c.coding.chroma)
        .map_err(MediaError::TooLarge)?;
    let frame = yuv.frame_len(c.tile_width, c.tile_height);
    let args = decode_args(&input, format, None, None);
    let mut done = 0usize;
    let mut failed = None;
    let fin = process::run_stream(
        &backend.ffmpeg,
        &args,
        Limits::secs(DECODE_SECS),
        cancel,
        frame,
        |_| None,
        &mut |b| {
            if b.len() != frame || done >= c.tiles.len() {
                failed = Some(format!(
                    "the decoder gave more or other than {} tiles of {}x{} at {} bits",
                    c.tiles.len(),
                    c.tile_width,
                    c.tile_height,
                    c.coding.bits
                ));
                return false;
            }
            let (col, row) = (done as u32 % c.columns, done as u32 / c.columns);
            if let Err(e) = yuv.put(
                b,
                col * c.tile_width,
                row * c.tile_height,
                c.tile_width,
                c.tile_height,
            ) {
                failed = Some(e);
                return false;
            }
            done += 1;
            true
        },
    )?;
    if let Some(e) = failed {
        return Err(MediaError::Unsupported(e));
    }
    process::check(&fin, "ffmpeg (picture tiles)")?;
    if done != c.tiles.len() {
        return Err(MediaError::Unsupported(format!(
            "the decoder gave {done} of {} tiles",
            c.tiles.len()
        )));
    }
    Ok(yuv)
}

// ------------------------------------------------------------------------------------ WebP

fn le16(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn le24(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(3)?)?;
    Some(u32::from(s[0]) | u32::from(s[1]) << 8 | u32::from(s[2]) << 16)
}

fn webp_head(bytes: &[u8]) -> Result<Head, MediaError> {
    let damaged = || MediaError::Unsupported("a damaged WebP file".into());
    let end = (le32(bytes, 4).ok_or_else(damaged)? as usize)
        .saturating_add(8)
        .min(bytes.len());
    let mut at = 12;
    let (mut flags, mut canvas, mut icc, mut exif) = (0u8, None, None, None);
    let (mut alph, mut animated, mut image) = (false, false, None);
    while at + 8 <= end {
        let kind = &bytes[at..at + 4];
        let n = le32(bytes, at + 4).ok_or_else(damaged)? as usize;
        let body = (at + 8)
            .checked_add(n)
            .and_then(|e| bytes.get(at + 8..e.min(end)))
            .ok_or_else(damaged)?;
        match kind {
            b"VP8X" => {
                flags = *body.first().ok_or_else(damaged)?;
                canvas = Some((
                    le24(body, 4).ok_or_else(damaged)? + 1,
                    le24(body, 7).ok_or_else(damaged)? + 1,
                ));
            }
            b"ANIM" | b"ANMF" => animated = true,
            b"ICCP" => icc = Some(body),
            b"EXIF" => exif = Some(body),
            b"ALPH" => alph = true,
            b"VP8 " if image.is_none() => {
                // A key frame: its tag, start code, then width and height of 14 bits each.
                if body.get(3..6) != Some(&[0x9D, 0x01, 0x2A][..]) {
                    return Err(damaged());
                }
                let w = u32::from(le16(body, 6).ok_or_else(damaged)? & 0x3FFF);
                let h = u32::from(le16(body, 8).ok_or_else(damaged)? & 0x3FFF);
                image = Some((false, w, h, false));
            }
            b"VP8L" if image.is_none() => {
                if body.first() != Some(&0x2F) {
                    return Err(damaged());
                }
                let v = le32(body, 1).ok_or_else(damaged)?;
                image = Some((
                    true,
                    (v & 0x3FFF) + 1,
                    ((v >> 14) & 0x3FFF) + 1,
                    v >> 28 & 1 == 1,
                ));
            }
            _ => {}
        }
        at = at.saturating_add(8).saturating_add(n).saturating_add(n & 1);
    }
    if animated || flags & 0x02 != 0 {
        return Err(MediaError::Unsupported(
            "an animated WebP, which is not read (only still pictures are)".into(),
        ));
    }
    let (lossless, w, h, used) = image.ok_or_else(damaged)?;
    if canvas.is_some_and(|c| c != (w, h)) {
        return Err(damaged());
    }
    let alpha = if lossless {
        used || flags & 0x10 != 0
    } else {
        alph
    };
    let orientation = exif
        .and_then(exif::orientation)
        .map_or(Orientation::UPRIGHT, Orientation::exif);
    Ok(Head {
        codec: "webp",
        size: (w, h),
        crop: (0, 0, w, h),
        orientation,
        alpha,
        colour: icc.map_or_else(Colour::srgb, icc_colour),
        // Lossless: ARGB as stored. Lossy: YCbCr, converted here.
        plain: lossless,
        kind: Kind::Webp(Webp { lossless, alpha }),
    })
}

fn webp_picture(
    backend: &Backend,
    path: &Path,
    webp: &Webp,
    (w, h): (u32, u32),
    cancel: &CancelToken,
) -> Result<Picture, MediaError> {
    let args = decode_args(path, "webp_pipe", Some(1), None);
    let px = w as usize * h as usize;
    let mut yuv = Yuv::new(w, h, 8, Some((true, true))).map_err(MediaError::TooLarge)?;
    let planes = yuv.frame_len(w, h);
    // FFmpeg's decoder: ARGB when lossless; YUV 4:2:0, with an alpha plane when there is one.
    let n = match (webp.lossless, webp.alpha) {
        (true, _) => px * 4,
        (false, true) => planes + px,
        (false, false) => planes,
    };
    let limits = Limits {
        max_stdout: n + 1,
        ..Limits::secs(DECODE_SECS)
    };
    let (mut out, fin) = process::run(&backend.ffmpeg, &args, limits, cancel)?;
    process::check(&fin, "ffmpeg (WebP picture)")?;
    if out.len() != n {
        return Err(MediaError::Unsupported(format!(
            "the WebP decoder gave {} bytes for {w}x{h}",
            out.len()
        )));
    }
    if webp.lossless {
        for p in out.as_chunks_mut::<4>().0 {
            p.rotate_left(1);
        }
        return Ok(Picture {
            source: Source::Packed {
                width: w,
                height: h,
                channels: 4,
                max: 255,
                data: Samples::U8(out),
            },
            alpha: None,
            premultiplied: false,
        });
    }
    // VP8: BT.601, limited range, chroma in the middle as in JPEG.
    yuv.put(&out[..planes], 0, 0, w, h)
        .map_err(MediaError::Unsupported)?;
    yuv.full_range = false;
    yuv.siting = Siting::CENTER;
    let alpha = webp.alpha.then(|| Alpha {
        plane: Plane {
            width: w,
            height: h,
            data: Samples::U8(out.split_off(planes)),
        },
        bits: 8,
        full_range: true,
    });
    Ok(Picture {
        source: Source::Yuv(yuv),
        alpha,
        premultiplied: false,
    })
}

// ------------------------------------------------------------------------------------ TIFF

fn tiff_head(path: &Path, mut f: File) -> Result<Head, MediaError> {
    let len = f.metadata().map_err(|e| io(path, e))?.len();
    let mut read = |off: u64, n: usize| -> Option<Vec<u8>> {
        if off.checked_add(n as u64)? > len {
            return None;
        }
        f.seek(SeekFrom::Start(off)).ok()?;
        let mut v = vec![0; n];
        f.read_exact(&mut v).ok()?;
        Some(v)
    };
    let page = exif::tiff_page(&mut read).map_err(bad)?;
    match page.photometric {
        5 => {
            return Err(MediaError::Unsupported(
                "a CMYK TIFF, which is not read (save it as RGB)".into(),
            ));
        }
        8..=10 => {
            return Err(MediaError::Unsupported(
                "a CIELab TIFF, which is not read (save it as RGB)".into(),
            ));
        }
        _ => {}
    }
    Ok(Head {
        codec: "tiff",
        size: (page.width, page.height),
        crop: (0, 0, page.width, page.height),
        orientation: Orientation::exif(page.orientation),
        alpha: page.alpha,
        colour: page.icc.as_deref().map_or_else(Colour::srgb, icc_colour),
        // Grey (black is zero) or RGB of 8 bits, alpha not premultiplied.
        plain: page.bits == 8 && matches!(page.photometric, 1 | 2) && !page.associated,
        kind: Kind::Tiff {
            associated: page.associated,
        },
    })
}

/// The pixel format FFmpeg's decoder gives for the picture at `path`.
fn probe_pix_fmt(
    backend: &Backend,
    path: &Path,
    format: &str,
    cancel: &CancelToken,
) -> Result<String, MediaError> {
    let mut args = os(&[
        "-v",
        "error",
        "-hide_banner",
        "-protocol_whitelist",
        "file",
        "-f",
        format,
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=pix_fmt",
        "-of",
        "json",
    ]);
    args.push(Backend::input(path));
    let (out, fin) = process::run(&backend.ffprobe, &args, Limits::secs(60), cancel)?;
    process::check(&fin, "ffprobe (picture)")?;
    let v: serde_json::Value = serde_json::from_slice(&out)
        .map_err(|e| MediaError::Parse(format!("ffprobe output: {e}")))?;
    Ok(v["streams"][0]["pix_fmt"]
        .as_str()
        .unwrap_or_default()
        .to_string())
}

fn tiff_picture(
    backend: &Backend,
    path: &Path,
    (w, h): (u32, u32),
    alpha: bool,
    associated: bool,
    cancel: &CancelToken,
) -> Result<Picture, MediaError> {
    let native = probe_pix_fmt(backend, path, "tiff_pipe", cancel)?;
    // Packed formats are read as decoded; others are converted to 16-bit RGB(A) by FFmpeg
    // (planar, palette, bilevel, YCbCr, floating point).
    let (fmt, channels, wide, big_endian) = match native.as_str() {
        "gray" => ("gray", 1, false, false),
        "ya8" => ("ya8", 2, false, false),
        "rgb24" => ("rgb24", 3, false, false),
        "rgba" => ("rgba", 4, false, false),
        "gray16le" => ("gray16le", 1, true, false),
        "gray16be" => ("gray16be", 1, true, true),
        "ya16le" => ("ya16le", 2, true, false),
        "ya16be" => ("ya16be", 2, true, true),
        "rgb48le" => ("rgb48le", 3, true, false),
        "rgb48be" => ("rgb48be", 3, true, true),
        "rgba64le" => ("rgba64le", 4, true, false),
        "rgba64be" => ("rgba64be", 4, true, true),
        _ if alpha => ("rgba64le", 4, true, false),
        _ => ("rgb48le", 3, true, false),
    };
    let convert = (fmt != native).then_some(fmt);
    let args = decode_args(path, "tiff_pipe", Some(1), convert);
    let n = w as usize * h as usize * channels * if wide { 2 } else { 1 };
    let limits = Limits {
        max_stdout: n + 1,
        ..Limits::secs(DECODE_SECS)
    };
    let (out, fin) = process::run(&backend.ffmpeg, &args, limits, cancel)?;
    process::check(&fin, "ffmpeg (TIFF picture)")?;
    if out.len() != n {
        return Err(MediaError::Unsupported(format!(
            "the TIFF decoder gave {} bytes for {w}x{h} in {fmt}",
            out.len()
        )));
    }
    Ok(Picture {
        source: Source::Packed {
            width: w,
            height: h,
            channels: channels as u8,
            max: if wide { 65_535 } else { 255 },
            data: if wide {
                Samples::Bytes16 {
                    data: out,
                    big_endian,
                }
            } else {
                Samples::U8(out)
            },
        },
        alpha: None,
        premultiplied: associated && matches!(channels, 2 | 4),
    })
}

// ----------------------------------------------------------------------------- the copy

/// Writes `still` as a PNG file at `out`: beside it first, then renamed into place.
fn write_png(still: &Still, out: &Path) -> Result<(), MediaError> {
    let tmp = temp_beside(out);
    let written = encode_png(still, &tmp).and_then(|()| std::fs::rename(&tmp, out));
    written.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        MediaError::Io(format!("cannot write '{}': {e}", out.display()))
    })
}

fn encode_png(still: &Still, path: &Path) -> std::io::Result<()> {
    let f = BufWriter::new(File::create(path)?);
    let mut enc = png::Encoder::new(f, still.width, still.height);
    enc.set_color(if still.alpha {
        png::ColorType::Rgba
    } else {
        png::ColorType::Rgb
    });
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let other = |e: png::EncodingError| std::io::Error::other(e.to_string());
    let mut w = enc.write_header().map_err(other)?;
    {
        let mut s = w.stream_writer().map_err(other)?;
        if still.alpha {
            s.write_all(&still.rgba)?;
        } else {
            let width = still.width as usize;
            let mut row = Vec::with_capacity(width * 3);
            for line in still.rgba.chunks_exact(width * 4) {
                row.clear();
                for p in line.as_chunks::<4>().0 {
                    row.extend_from_slice(&p[..3]);
                }
                s.write_all(&row)?;
            }
        }
        s.finish().map_err(other)?;
    }
    w.finish().map_err(other)
}

/// A name beside `out` that no other writer uses: copies are prepared by several threads at
/// once, the same picture too.
fn temp_beside(out: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "still.png".into());
    out.with_file_name(format!(".{name}.{}.{n}.tmp.png", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_files_have_names_of_their_own() {
        let out = Path::new("/some/where/a.png");
        let (a, b) = (temp_beside(out), temp_beside(out));
        assert_ne!(a, b);
        assert_eq!(a.parent(), out.parent());
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with(".a.png.") && name.ends_with(".tmp.png"),
            "{name}"
        );
    }
}
