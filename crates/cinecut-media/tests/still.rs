//! `still`, pictures read as stills through real FFmpeg: upright and in sRGB whatever the file
//! states and whatever FFmpeg would do by itself. HEIC files (a grid of tiles, every orientation,
//! alpha, 10 bits, Display P3, grey) were made by macOS's sips (`data/stills/make.py`, which
//! makes the colour profiles too); JPEG, PNG, TIFF, WebP and AVIF files are made here. What is
//! not read (CMYK, animated WebP) is refused with its reason, damaged files are errors, any cut
//! or changed byte never panics, `prepare` writes a plain PNG.

use cinecut_media::still::{self, Still};
use cinecut_media::{Backend, CancelToken, MediaError};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

/// The colours of the test pictures' quarters as stored: top left, top right, bottom left, bottom
/// right.
const QUAD: [[u8; 3]; 4] = [[220, 40, 40], [40, 200, 60], [40, 60, 220], [230, 230, 230]];

fn backend() -> Option<Backend> {
    match Backend::detect() {
        Ok(b) => Some(b),
        Err(e) if std::env::var_os("CINECUT_REQUIRE_FFMPEG").is_some() => {
            panic!("CINECUT_REQUIRE_FFMPEG is set but FFmpeg is not usable: {e}")
        }
        Err(e) => {
            eprintln!("SKIPPED: {e} (set CINECUT_REQUIRE_FFMPEG=1 to fail instead)");
            None
        }
    }
}

/// Whether FFmpeg has encoder `name` to make test pictures of `what` with; with
/// `CINECUT_EXPECT_ENCODERS=1` a missing one fails instead.
fn has_encoder(name: &str, what: &str) -> bool {
    static LIST: OnceLock<String> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        let out = Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output()
            .expect("spawn ffmpeg");
        String::from_utf8_lossy(&out.stdout).into_owned()
    });
    if (list.lines()).any(|l| l.split_whitespace().nth(1) == Some(name)) {
        return true;
    }
    if std::env::var("CINECUT_EXPECT_ENCODERS").is_ok_and(|v| v == "1") {
        panic!("CINECUT_EXPECT_ENCODERS=1 but FFmpeg has no encoder {name} for {what}");
    }
    eprintln!(
        "SKIPPED {what}: FFmpeg has no encoder {name} (set CINECUT_EXPECT_ENCODERS=1 to fail instead)"
    );
    false
}

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .expect("spawn ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/stills")
        .join(name)
}

fn workdir(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("still-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a work folder");
    dir
}

fn s(p: &Path) -> &str {
    p.to_str().expect("a UTF-8 path")
}

fn at(s: &Still, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * s.width + x) * 4) as usize;
    [s.rgba[i], s.rgba[i + 1], s.rgba[i + 2], s.rgba[i + 3]]
}

fn rgb(p: [u8; 4]) -> [u8; 3] {
    [p[0], p[1], p[2]]
}

fn near(a: [u8; 3], b: [u8; 3], tolerance: u8) -> bool {
    a.iter().zip(b).all(|(&x, y)| x.abs_diff(y) <= tolerance)
}

/// The middles of the quarters of `s`: top left, top right, bottom left, bottom right.
fn quarters(s: &Still) -> [[u8; 4]; 4] {
    let (w, h) = (s.width, s.height);
    [
        (w / 4, h / 4),
        (3 * w / 4, h / 4),
        (w / 4, 3 * h / 4),
        (3 * w / 4, 3 * h / 4),
    ]
    .map(|(x, y)| at(s, x, y))
}

/// Which stored quarter (0 1 / 2 3) is seen top left, top right, bottom left and bottom right
/// under EXIF orientation `n`, by TIFF 6.0's words: where the 0th row and the 0th column go.
fn seen(n: u16) -> [usize; 4] {
    match n {
        1 => [0, 1, 2, 3], // 0th row top, 0th column left
        2 => [1, 0, 3, 2], // top, right
        3 => [3, 2, 1, 0], // bottom, right
        4 => [2, 3, 0, 1], // bottom, left
        5 => [0, 2, 1, 3], // left, top
        6 => [2, 0, 3, 1], // right, top
        7 => [3, 1, 2, 0], // right, bottom
        8 => [1, 3, 0, 2], // left, bottom
        _ => panic!("no orientation {n}"),
    }
}

/// `s` shows the quarters `colours` as orientation `n` turns them.
fn assert_seen(s: &Still, n: u16, colours: &[[u8; 3]; 4], tolerance: u8, what: &str) {
    let got = quarters(s);
    for (k, &q) in seen(n).iter().enumerate() {
        assert!(
            near(rgb(got[k]), colours[q], tolerance),
            "{what}: quarter {k} is {:?}, not {:?} (orientation {n})",
            got[k],
            colours[q]
        );
    }
}

/// Samples of a picture of quarters: `channels` of each colour.
fn quads(w: u32, h: u32, colours: &[[u8; 4]; 4], channels: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h) as usize * channels);
    for y in 0..h {
        for x in 0..w {
            let q = usize::from(x >= w / 2) + 2 * usize::from(y >= h / 2);
            v.extend_from_slice(&colours[q][..channels]);
        }
    }
    v
}

fn opaque(c: [[u8; 3]; 4]) -> [[u8; 4]; 4] {
    c.map(|[r, g, b]| [r, g, b, 255])
}

/// A PNG file: `chunks` written after the header, before the samples.
fn png_file(
    path: &Path,
    (w, h): (u32, u32),
    (color, depth): (png::ColorType, png::BitDepth),
    samples: &[u8],
    chunks: &[(&[u8; 4], Vec<u8>)],
) {
    let f = std::io::BufWriter::new(std::fs::File::create(path).expect("create"));
    let mut e = png::Encoder::new(f, w, h);
    e.set_color(color);
    e.set_depth(depth);
    let mut wr = e.write_header().expect("header");
    for (name, body) in chunks {
        (wr.write_chunk(png::chunk::ChunkType(**name), body)).expect("chunk");
    }
    wr.write_image_data(samples).expect("samples");
    wr.finish().expect("finish");
}

fn rgb8() -> (png::ColorType, png::BitDepth) {
    (png::ColorType::Rgb, png::BitDepth::Eight)
}

/// A flat PNG of one colour with `chunks`, read: its middle pixel and info's profile.
fn flat_png(
    b: &Backend,
    path: &Path,
    colour: [u8; 3],
    chunks: &[(&[u8; 4], Vec<u8>)],
) -> ([u8; 3], Option<String>) {
    png_file(path, (8, 8), rgb8(), &colour.repeat(64), chunks);
    let c = CancelToken::new();
    let info = still::info(b, path, &c).expect("info");
    let px = still::read(b, path, None, &c).expect("read");
    (rgb(at(&px, 4, 4)), info.profile)
}

/// EXIF data (a TIFF header, big-endian) stating orientation `n`.
fn exif_orientation(n: u16) -> Vec<u8> {
    let mut t = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
    t.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1]);
    t.extend_from_slice(&n.to_be_bytes());
    t.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    t
}

/// EXIF data of a camera that took the picture in Adobe RGB without a profile (DCF):
/// `ColorSpace` uncalibrated, interoperability index `R03`.
fn exif_adobe_rgb() -> Vec<u8> {
    fn entry(t: &mut Vec<u8>, tag: u16, kind: u16, value: [u8; 4], count: u32) {
        t.extend_from_slice(&tag.to_be_bytes());
        t.extend_from_slice(&kind.to_be_bytes());
        t.extend_from_slice(&count.to_be_bytes());
        t.extend_from_slice(&value);
    }
    let mut t = b"MM\0\x2a\0\0\0\x08".to_vec();
    // IFD0 at 8: the Exif IFD at 26.
    t.extend_from_slice(&1u16.to_be_bytes());
    entry(&mut t, 0x8769, 4, 26u32.to_be_bytes(), 1);
    t.extend_from_slice(&[0; 4]);
    // The Exif IFD at 26: ColorSpace 0xFFFF, the interoperability IFD at 56.
    t.extend_from_slice(&2u16.to_be_bytes());
    entry(&mut t, 0xA001, 3, [0xFF, 0xFF, 0, 0], 1);
    entry(&mut t, 0xA005, 4, 56u32.to_be_bytes(), 1);
    t.extend_from_slice(&[0; 4]);
    t.extend_from_slice(&1u16.to_be_bytes());
    entry(&mut t, 0x0001, 2, *b"R03\0", 4);
    t.extend_from_slice(&[0; 4]);
    t
}

/// sRGB's colorants as most of its ICC profiles state them (D50, 4 places: HP's "sRGB
/// IEC61966-2.1"), a third of a level from sRGB's at their most.
const SRGB_D50: [[f64; 3]; 3] = [
    [0.4361, 0.2225, 0.0139],
    [0.3851, 0.7169, 0.0971],
    [0.1431, 0.0606, 0.7141],
];

/// Display P3's colorants (D50), as Apple's profile and `data/stills/make.py` state them.
const P3_D50: [[f64; 3]; 3] = [
    [0.515_12, 0.241_20, -0.001_05],
    [0.291_98, 0.692_25, 0.041_89],
    [0.157_10, 0.066_57, 0.784_07],
];

/// A curve of an ICC profile: a power of `gamma`.
fn gamma(gamma: f64) -> Vec<u8> {
    let mut curv = b"curv\0\0\0\0\0\0\0\x01".to_vec();
    curv.extend_from_slice(&((gamma * 256.0).round() as u16).to_be_bytes());
    curv
}

/// sRGB's curve as a table of 1,024 entries, as Apple's and HP's profiles have it.
fn srgb_table() -> Vec<u8> {
    let mut curv = b"curv\0\0\0\0".to_vec();
    curv.extend_from_slice(&1024u32.to_be_bytes());
    for i in 0..1024u32 {
        let v = srgb_decode(f64::from(i) / 1023.0);
        curv.extend_from_slice(&((v * 65_535.0).round() as u16).to_be_bytes());
    }
    curv
}

/// sRGB's curve as parameters (`para` of type 3).
fn srgb_para() -> Vec<u8> {
    let mut para = b"para\0\0\0\0\0\x03\0\0".to_vec();
    for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.040_45] {
        para.extend_from_slice(&((v * 65_536.0f64).round() as i32).to_be_bytes());
    }
    para
}

/// An ICC profile (version 2.1, RGB, matrix and curves) named `name`: colorants `xyz` (red,
/// green, blue; D50) and `curve` for the three channels.
fn icc_profile(name: &str, xyz: [[f64; 3]; 3], curve: &[u8]) -> Vec<u8> {
    let s15 = |v: f64| ((v * 65536.0).round() as i32).to_be_bytes();
    let xyz_tag = |v: [f64; 3]| {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        v.iter().for_each(|&c| t.extend_from_slice(&s15(c)));
        t
    };
    let mut desc = b"desc\0\0\0\0".to_vec();
    desc.extend_from_slice(&(name.len() as u32 + 1).to_be_bytes());
    desc.extend_from_slice(name.as_bytes());
    desc.push(0);
    desc.extend_from_slice(&[0; 4 + 4 + 2 + 1 + 67]);
    let tags = [
        (*b"desc", desc),
        (*b"wtpt", xyz_tag([0.9642, 1.0, 0.8249])),
        (*b"rXYZ", xyz_tag(xyz[0])),
        (*b"gXYZ", xyz_tag(xyz[1])),
        (*b"bXYZ", xyz_tag(xyz[2])),
        (*b"rTRC", curve.to_vec()),
        (*b"gTRC", curve.to_vec()),
        (*b"bTRC", curve.to_vec()),
    ];
    let first = 132 + 12 * tags.len();
    let (mut table, mut body) = (Vec::new(), Vec::new());
    for (sig, t) in &tags {
        table.extend_from_slice(sig);
        table.extend_from_slice(&((first + body.len()) as u32).to_be_bytes());
        table.extend_from_slice(&(t.len() as u32).to_be_bytes());
        body.extend_from_slice(t);
        body.resize(body.len().next_multiple_of(4), 0);
    }
    let mut p = ((first + body.len()) as u32).to_be_bytes().to_vec();
    p.extend_from_slice(&[0; 4]);
    p.extend_from_slice(&[2, 0x10, 0, 0]);
    p.extend_from_slice(b"mntrRGB XYZ ");
    p.extend_from_slice(&[0; 12]);
    p.extend_from_slice(b"acsp");
    p.extend_from_slice(&[0; 28]);
    for v in [0.9642, 1.0, 0.8249] {
        p.extend_from_slice(&s15(v));
    }
    p.extend_from_slice(&[0; 48]);
    assert_eq!(p.len(), 128);
    p.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    p.extend_from_slice(&table);
    p.extend_from_slice(&body);
    p
}

fn srgb_encode(v: f64) -> f64 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_decode(v: f64) -> f64 {
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Linear values of RGB primaries `to_xyz` (D65) as sRGB values, 8 bits.
fn to_srgb(linear: [f64; 3], to_xyz: [[f64; 3]; 3]) -> [u8; 3] {
    // XYZ (D65) to linear sRGB.
    const FROM_XYZ: [[f64; 3]; 3] = [
        [3.240_454_2, -1.537_138_5, -0.498_531_4],
        [-0.969_266_0, 1.876_010_8, 0.041_556_0],
        [0.055_643_4, -0.204_025_9, 1.057_225_2],
    ];
    let xyz = to_xyz.map(|row| (0..3).map(|i| row[i] * linear[i]).sum::<f64>());
    FROM_XYZ.map(|row| {
        let l = (0..3).map(|i| row[i] * xyz[i]).sum::<f64>();
        (srgb_encode(l) * 255.0).round() as u8
    })
}

fn level(v: u8) -> f64 {
    f64::from(v) / 255.0
}

// ------------------------------------------------------------------------------------- HEIC

#[test]
fn a_heic_grid_is_read_whole() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let path = data("grid.heic");
    let info = still::info(&b, &path, &c).expect("info");
    assert_eq!(
        (info.codec.as_str(), info.width, info.height, info.alpha),
        ("heic", 1100, 600, false)
    );
    assert_eq!(info.profile, None);
    // Six tiles of 512x512 (the last column and row cut): the whole picture, not its first tile.
    let px = still::read(&b, &path, None, &c).expect("read");
    assert_eq!((px.width, px.height, px.alpha), (1100, 600, false));
    assert_eq!(px.rgba.len(), 1100 * 600 * 4);
    assert_seen(&px, 1, &QUAD, 4, "grid.heic");
    for ((x, y), q) in [
        ((10, 10), 0),
        ((1090, 10), 1),
        ((10, 590), 2),
        ((1090, 590), 3),
    ] {
        assert!(
            near(rgb(at(&px, x, y)), QUAD[q], 4),
            "({x},{y}) {:?}",
            at(&px, x, y)
        );
    }
    assert!(px.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));

    // Data after the last box, as some cameras and tools append: the same picture.
    let dir = workdir("tail");
    let tail = dir.join("tail.heic");
    let rubbish: Vec<u8> = (0..100u32).map(|i| (i * 37 % 251) as u8).collect();
    let file = std::fs::read(&path).expect("grid.heic");
    std::fs::write(&tail, [file, rubbish].concat()).expect("write");
    let longer = still::read(&b, &tail, None, &c).expect("read with a tail");
    assert!(longer == px, "the same picture");
}

#[test]
fn heic_in_every_orientation_turned_once() {
    // Made from JPEGs of EXIF orientation 1..8: sips wrote irot and imir and kept the EXIF, which
    // HEIF says does not count; turning by both would show these wrong.
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    for n in 1..=8u16 {
        let path = data(&format!("o{n}.heic"));
        let size = if n >= 5 { (64, 96) } else { (96, 64) };
        let info = still::info(&b, &path, &c).expect("info");
        assert_eq!((info.width, info.height), size, "o{n}.heic");
        let px = still::read(&b, &path, None, &c).expect("read");
        assert_eq!((px.width, px.height), size, "o{n}.heic");
        assert_seen(&px, n, &QUAD, 4, &format!("o{n}.heic"));
    }
    let path = data("grid-o6.heic");
    let px = still::read(&b, &path, None, &c).expect("read");
    assert_eq!((px.width, px.height), (600, 1100));
    assert_seen(&px, 6, &QUAD, 4, "grid-o6.heic");
}

#[test]
fn heic_with_alpha_10_bits_display_p3_and_grey() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();

    let path = data("alpha.heic");
    let info = still::info(&b, &path, &c).expect("info");
    assert!(info.alpha);
    let px = still::read(&b, &path, None, &c).expect("read");
    assert_eq!((px.width, px.height, px.alpha), (600, 100, true));
    let q = quarters(&px);
    for (k, a) in [255u8, 128, 64, 0].into_iter().enumerate() {
        assert!(
            q[k][3].abs_diff(a) <= 1,
            "alpha of quarter {k}: {}",
            q[k][3]
        );
        if a > 0 {
            assert!(near(rgb(q[k]), QUAD[k], 4), "quarter {k}: {:?}", q[k]);
        }
    }

    let path = data("ten.heic");
    let px = still::read(&b, &path, None, &c).expect("read");
    assert_eq!((px.width, px.height), (96, 64));
    assert_seen(&px, 1, &QUAD, 3, "ten.heic");

    // The colours converted by sips to Display P3 (a profile of version 4 made by make.py),
    // back in sRGB here.
    let path = data("p3.heic");
    let info = still::info(&b, &path, &c).expect("info");
    assert_eq!(info.profile.as_deref(), Some("Display P3 (test)"));
    let px = still::read(&b, &path, None, &c).expect("read");
    assert_seen(&px, 1, &QUAD, 4, "p3.heic");

    let path = data("grey.heic");
    let info = still::info(&b, &path, &c).expect("info");
    assert_eq!(info.profile.as_deref(), Some("Grey, linear (test)"));
    let px = still::read(&b, &path, None, &c).expect("read");
    for (k, v) in GREY.into_iter().enumerate() {
        let p = quarters(&px)[k];
        assert!(
            near(rgb(p), [linear_grey(v); 3], 1),
            "grey quarter {k}: {p:?}"
        );
    }
}

/// The values of the grey test pictures' quarters as stored (`data/stills/make.py`).
const GREY: [u8; 4] = [60, 120, 180, 240];

/// A grey value of a linear grey profile as an sRGB value (60 shows as 133).
fn linear_grey(v: u8) -> u8 {
    (srgb_encode(level(v)) * 255.0).round() as u8
}

#[test]
fn chroma_in_its_place_as_macos_reads_it() {
    // The coded streams do not say where chroma lies: 8-bit HEIC is read with each chroma sample
    // on the top left pixel of its two by two, more bits in their middle, as macOS reads them.
    // These values are ColorSync's (`sips -m` to sRGB, macOS 15) across the edges of the
    // quarters, which are no tile's edges.
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let points = [
        (547, 150),
        (548, 150),
        (549, 150),
        (550, 150),
        (551, 150),
        (552, 150),
        (275, 297),
        (275, 298),
        (275, 299),
        (275, 300),
        (275, 301),
        (275, 302),
    ];
    let colorsync: [(&str, [[u8; 3]; 12]); 2] = [
        (
            "grid.heic",
            [
                [217, 40, 40],
                [218, 44, 38],
                [109, 100, 31],
                [40, 195, 65],
                [40, 198, 61],
                [41, 200, 58],
                [218, 41, 41],
                [217, 41, 44],
                [141, 61, 140],
                [45, 60, 214],
                [43, 62, 217],
                [40, 60, 218],
            ],
        ),
        (
            "ten-grid.heic",
            [
                [219, 40, 40],
                [218, 40, 37],
                [165, 71, 34],
                [97, 169, 68],
                [42, 198, 63],
                [41, 200, 60],
                [219, 41, 40],
                [218, 41, 41],
                [179, 51, 90],
                [81, 50, 168],
                [42, 60, 218],
                [42, 60, 218],
            ],
        ),
    ];
    for (name, want) in colorsync {
        let px = still::read(&b, &data(name), None, &c).expect("read");
        assert_eq!((px.width, px.height), (1100, 600));
        for ((x, y), w) in points.into_iter().zip(want) {
            let got = at(&px, x, y);
            assert!(
                near(rgb(got), w, 2),
                "{name} ({x},{y}): {got:?}, ColorSync {w:?}"
            );
        }
    }
}

#[test]
fn damaged_heic_files_are_errors() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let dir = workdir("damaged");
    let file = std::fs::read(data("grid.heic")).expect("grid.heic");
    let path = dir.join("d.heic");
    // Cut anywhere: an error, never a panic or a picture of part of the file.
    for k in 0..24 {
        let len = file.len() * k / 24;
        std::fs::write(&path, &file[..len]).expect("write");
        let read = still::read(&b, &path, None, &c);
        assert!(read.is_err(), "cut at {len} of {}", file.len());
    }
    // Changed bytes: an error, or the whole picture at its size.
    for k in 0..32 {
        let mut d = file.clone();
        let at = 8 + (file.len() - 8) * k / 32;
        d[at] ^= 0xA5;
        std::fs::write(&path, &d).expect("write");
        if let Ok(px) = still::read(&b, &path, None, &c) {
            assert_eq!(px.rgba.len(), (px.width * px.height * 4) as usize);
            assert!(matches!((px.width, px.height), (1100, 600) | (600, 1100)));
        }
    }
}

// ------------------------------------------------------------------------------------- JPEG

/// A JPEG of quarters (96x64), made by FFmpeg.
fn quarters_jpeg(dir: &Path) -> Vec<u8> {
    let png = dir.join("q.png");
    png_file(
        &png,
        (96, 64),
        rgb8(),
        &quads(96, 64, &opaque(QUAD), 3),
        &[],
    );
    let jpg = dir.join("q.jpg");
    ffmpeg(&["-i", s(&png), "-q:v", "2", s(&jpg)]);
    std::fs::read(&jpg).expect("q.jpg")
}

/// `jpeg` with a segment (`marker`, `body`) after its start.
fn with_segment(jpeg: &[u8], marker: u8, body: &[u8]) -> Vec<u8> {
    let mut v = jpeg[..2].to_vec();
    v.extend_from_slice(&[0xFF, marker]);
    let len = u16::try_from(body.len() + 2).expect("a short segment");
    v.extend_from_slice(&len.to_be_bytes());
    v.extend_from_slice(body);
    v.extend_from_slice(&jpeg[2..]);
    v
}

fn exif_segment(tiff: &[u8]) -> Vec<u8> {
    [b"Exif\0\0".as_slice(), tiff].concat()
}

#[test]
fn jpeg_in_every_orientation_and_colour() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let dir = workdir("jpeg");
    let jpeg = quarters_jpeg(&dir);
    let path = dir.join("t.jpg");
    for n in 1..=8u16 {
        let with = with_segment(&jpeg, 0xE1, &exif_segment(&exif_orientation(n)));
        std::fs::write(&path, with).expect("write");
        let size = if n >= 5 { (64, 96) } else { (96, 64) };
        let info = still::info(&b, &path, &c).expect("info");
        assert_eq!(
            (info.codec.as_str(), info.width, info.height, info.alpha),
            ("jpeg", size.0, size.1, false)
        );
        let px = still::read(&b, &path, None, &c).expect("read");
        assert_eq!((px.width, px.height), size);
        assert_seen(&px, n, &QUAD, 4, &format!("JPEG orientation {n}"));
    }

    // The values as decoded, then as an ICC profile of linear light and as Adobe RGB say.
    std::fs::write(&path, &jpeg).expect("write");
    let plain = quarters(&still::read(&b, &path, None, &c).expect("read"));
    let profile = icc_profile("Linear sRGB (test)", SRGB_D50, &gamma(1.0));
    let icc = [b"ICC_PROFILE\0\x01\x01".as_slice(), &profile].concat();
    std::fs::write(&path, with_segment(&jpeg, 0xE2, &icc)).expect("write");
    let info = still::info(&b, &path, &c).expect("info");
    assert_eq!(info.profile.as_deref(), Some("Linear sRGB (test)"));
    let linear = quarters(&still::read(&b, &path, None, &c).expect("read"));
    std::fs::write(
        &path,
        with_segment(&jpeg, 0xE1, &exif_segment(&exif_adobe_rgb())),
    )
    .expect("write");
    let info = still::info(&b, &path, &c).expect("info");
    assert!(info.profile.is_some_and(|p| p.contains("Adobe RGB")));
    let adobe = quarters(&still::read(&b, &path, None, &c).expect("read"));
    // Adobe RGB (1998): a power of 563/256, its primaries to XYZ (D65).
    let adobe_xyz = [
        [0.576_730_9, 0.185_554_0, 0.188_185_2],
        [0.297_376_9, 0.627_349_1, 0.075_274_1],
        [0.027_034_3, 0.070_687_2, 0.991_108_5],
    ];
    for k in 0..4 {
        let v = rgb(plain[k]);
        let want = v.map(|x| (srgb_encode(level(x)) * 255.0).round() as u8);
        assert!(
            near(rgb(linear[k]), want, 1),
            "linear {:?} for {v:?}, not {want:?}",
            linear[k]
        );
        let want = to_srgb(v.map(|x| level(x).powf(563.0 / 256.0)), adobe_xyz);
        assert!(
            near(rgb(adobe[k]), want, 1),
            "Adobe RGB {:?} for {v:?}, not {want:?}",
            adobe[k]
        );
    }
    // Adobe RGB's green is outside sRGB: the green quarter loses its red.
    assert!(
        adobe[1][0] + 20 < plain[1][0],
        "{:?} {:?}",
        adobe[1],
        plain[1]
    );

    // Grey of one component with a linear grey profile (made by make.py, data/stills).
    let path = data("grey.jpg");
    let info = still::info(&b, &path, &c).expect("info");
    assert_eq!(info.profile.as_deref(), Some("Grey, linear (test)"));
    let px = still::read(&b, &path, None, &c).expect("read");
    for (k, v) in GREY.into_iter().enumerate() {
        let p = quarters(&px)[k];
        assert!(
            near(rgb(p), [linear_grey(v); 3], 2) && p[0] == p[1] && p[1] == p[2],
            "{k}: {p:?}"
        );
    }

    // CMYK (made by sips, data/stills/make.py) is refused with its reason.
    let e = still::read(&b, &data("cmyk.jpg"), None, &c).expect_err("CMYK");
    assert!(e.to_string().contains("CMYK"), "{e}");
    let e = still::info(&b, &data("cmyk.jpg"), &c).expect_err("CMYK");
    assert!(e.to_string().contains("CMYK"), "{e}");
}

// -------------------------------------------------------------------------------------- PNG

#[test]
fn png_colour_chunks_in_their_order() {
    let Some(b) = backend() else { return };
    let dir = workdir("png-colour");
    let flat_png = |name: &str, colour, chunks: &[_]| flat_png(&b, &dir.join(name), colour, chunks);
    let grey = [128u8; 3];
    let linear = icc_profile("Linear sRGB (test)", SRGB_D50, &gamma(1.0));
    let as_linear = [188u8; 3]; // 128 as linear light, in sRGB
    let iccp = [b"linear\0\0".as_slice(), &miniz(&linear)].concat();
    let gama_linear = 100_000u32.to_be_bytes().to_vec();
    let cicp = |p: u8, t: u8| vec![p, t, 0, 1];

    assert_eq!(flat_png("plain.png", grey, &[]), (grey, None));
    let (v, profile) = flat_png("iccp.png", grey, &[(b"iCCP", iccp.clone())]);
    assert_eq!(
        (v, profile.as_deref()),
        (as_linear, Some("Linear sRGB (test)"))
    );
    let (v, _) = flat_png("gama.png", grey, &[(b"gAMA", gama_linear.clone())]);
    assert_eq!(v, as_linear);
    // sRGB before gAMA, iCCP before sRGB, cICP before everything.
    let srgb_gama = [(b"sRGB", vec![0]), (b"gAMA", gama_linear.clone())];
    assert_eq!(flat_png("srgb.png", grey, &srgb_gama).0, grey);
    let iccp_srgb = [(b"iCCP", iccp.clone()), (b"sRGB", vec![0])];
    assert_eq!(flat_png("iccp-srgb.png", grey, &iccp_srgb).0, as_linear);
    let cicp_iccp = [(b"cICP", cicp(1, 13)), (b"iCCP", iccp)];
    assert_eq!(flat_png("cicp.png", grey, &cicp_iccp), (grey, None));

    // Display P3 by cICP (primaries 12, sRGB's transfer).
    let p3 = [200u8, 120, 80];
    let (v, profile) = flat_png("p3.png", p3, &[(b"cICP", cicp(12, 13))]);
    let p3_xyz = [
        [0.486_570_9, 0.265_667_7, 0.198_217_3],
        [0.228_974_6, 0.691_738_5, 0.079_286_9],
        [0.0, 0.045_113_4, 1.043_944_4],
    ];
    let want = to_srgb(p3.map(|x| srgb_decode(level(x))), p3_xyz);
    assert!(near(v, want, 1), "{v:?} not {want:?}");
    assert!(v[0] > p3[0] + 8, "{v:?}");
    assert!(profile.is_some());
}

/// `data` compressed with zlib (stored blocks: no compressor needed here).
fn miniz(data: &[u8]) -> Vec<u8> {
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = data.chunks(65_535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let n = b.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut s2) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65_521;
        s2 = (s2 + a) % 65_521;
    }
    z.extend_from_slice(&((s2 << 16) | a).to_be_bytes());
    z
}

#[test]
fn png_kinds_alpha_16_bits_orientation_and_animation() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let dir = workdir("png-kinds");
    let read = |name: &str| still::read(&b, &dir.join(name), None, &c).expect("read");

    // Straight alpha, kept.
    let rgba = [
        [200u8, 100, 50, 128],
        [10, 20, 30, 0],
        [0, 0, 0, 255],
        [255, 255, 255, 1],
    ];
    let samples = quads(4, 4, &rgba, 4);
    let kind = (png::ColorType::Rgba, png::BitDepth::Eight);
    png_file(&dir.join("rgba.png"), (4, 4), kind, &samples, &[]);
    let px = read("rgba.png");
    assert!(px.alpha);
    assert_eq!(px.rgba, samples);

    // Grey and alpha, palette with tRNS, grey of 2 bits.
    let kind = (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight);
    png_file(&dir.join("ya.png"), (1, 1), kind, &[100, 50], &[]);
    assert_eq!(read("ya.png").rgba, [100, 100, 100, 50]);
    let f = std::io::BufWriter::new(std::fs::File::create(dir.join("pal.png")).expect("create"));
    let mut e = png::Encoder::new(f, 2, 1);
    e.set_color(png::ColorType::Indexed);
    e.set_palette(vec![1, 2, 3, 4, 5, 6]);
    e.set_trns(vec![7]);
    let mut w = e.write_header().expect("header");
    w.write_image_data(&[0, 1]).expect("samples");
    w.finish().expect("finish");
    let px = read("pal.png");
    assert!(px.alpha);
    assert_eq!(px.rgba, [1, 2, 3, 7, 4, 5, 6, 255]);
    let kind = (png::ColorType::Grayscale, png::BitDepth::Two);
    png_file(&dir.join("g2.png"), (4, 1), kind, &[0b0001_1011], &[]);
    assert_eq!(
        read("g2.png").rgba,
        [
            0, 0, 0, 255, 85, 85, 85, 255, 170, 170, 170, 255, 255, 255, 255, 255
        ]
    );

    // 16 bits, rounded to the nearest of 8 (not cut): 0xFF00 is 254.
    let kind = (png::ColorType::Rgb, png::BitDepth::Sixteen);
    let wide = [0xFF00u16, 0x8000, 0x0080];
    let samples: Vec<u8> = wide.iter().flat_map(|v| v.to_be_bytes()).collect();
    png_file(&dir.join("16.png"), (1, 1), kind, &samples, &[]);
    assert_eq!(read("16.png").rgba, [254, 128, 0, 255]);

    // eXIf orientation.
    for n in [3u16, 6, 7] {
        let name = format!("o{n}.png");
        let samples = quads(40, 20, &opaque(QUAD), 3);
        png_file(
            &dir.join(&name),
            (40, 20),
            rgb8(),
            &samples,
            &[(b"eXIf", exif_orientation(n))],
        );
        let px = read(&name);
        assert_eq!(
            (px.width, px.height),
            if n >= 5 { (20, 40) } else { (40, 20) }
        );
        assert_seen(&px, n, &QUAD, 0, &name);
    }

    // An animated PNG: its first picture.
    let f = std::io::BufWriter::new(std::fs::File::create(dir.join("a.png")).expect("create"));
    let mut e = png::Encoder::new(f, 2, 2);
    e.set_color(png::ColorType::Rgb);
    e.set_animated(2, 0).expect("animated");
    let mut w = e.write_header().expect("header");
    w.write_image_data(&[255, 0, 0].repeat(4)).expect("first");
    w.write_image_data(&[0, 0, 255].repeat(4)).expect("second");
    w.finish().expect("finish");
    assert_eq!(read("a.png").rgba, [255, 0, 0, 255].repeat(4));
}

// ------------------------------------------------------------------------------------- TIFF

/// A page of an uncompressed TIFF file (little-endian, one strip).
struct Page<'a> {
    size: (u32, u32),
    samples: u16,
    bits: u16,
    photometric: u16,
    /// 1 associated alpha, 2 unassociated.
    extra: Option<u16>,
    orientation: Option<u16>,
    data: &'a [u8],
}

fn rgb_page(size: (u32, u32), data: &[u8]) -> Page<'_> {
    Page {
        size,
        samples: 3,
        bits: 8,
        photometric: 2,
        extra: None,
        orientation: None,
        data,
    }
}

fn tiff(pages: &[Page]) -> Vec<u8> {
    let mut f = b"II\x2a\0\0\0\0\0".to_vec();
    let mut link = 4;
    for p in pages {
        let strip = f.len() as u32;
        f.extend_from_slice(p.data);
        f.resize(f.len().next_multiple_of(2), 0);
        let bits_at = f.len() as u32;
        (0..p.samples).for_each(|_| f.extend_from_slice(&p.bits.to_le_bytes()));
        let bits = match p.samples {
            1 => u32::from(p.bits),
            2 => u32::from(p.bits) * 0x1_0001,
            _ => bits_at,
        };
        let mut e: Vec<(u16, u16, u32, u32)> = vec![
            (256, 4, 1, p.size.0),
            (257, 4, 1, p.size.1),
            (258, 3, u32::from(p.samples), bits),
            (259, 3, 1, 1),
            (262, 3, 1, u32::from(p.photometric)),
            (273, 4, 1, strip),
            (277, 3, 1, u32::from(p.samples)),
            (278, 4, 1, p.size.1),
            (279, 4, 1, p.data.len() as u32),
            (284, 3, 1, 1),
        ];
        e.extend(p.orientation.map(|o| (274, 3, 1, u32::from(o))));
        e.extend(p.extra.map(|x| (338, 3, 1, u32::from(x))));
        e.sort_unstable();
        let ifd = f.len() as u32;
        f[link..link + 4].copy_from_slice(&ifd.to_le_bytes());
        f.extend_from_slice(&(e.len() as u16).to_le_bytes());
        for (tag, kind, count, value) in e {
            f.extend_from_slice(&tag.to_le_bytes());
            f.extend_from_slice(&kind.to_le_bytes());
            f.extend_from_slice(&count.to_le_bytes());
            f.extend_from_slice(&value.to_le_bytes());
        }
        link = f.len();
        f.extend_from_slice(&[0; 4]);
    }
    f
}

#[test]
fn tiff_orientation_alpha_bits_pages_and_cmyk() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let dir = workdir("tiff");
    let path = dir.join("t.tiff");
    let samples = quads(40, 20, &opaque(QUAD), 3);
    for n in 1..=8u16 {
        let page = Page {
            orientation: Some(n),
            ..rgb_page((40, 20), &samples)
        };
        std::fs::write(&path, tiff(&[page])).expect("write");
        let size = if n >= 5 { (20, 40) } else { (40, 20) };
        let info = still::info(&b, &path, &c).expect("info");
        assert_eq!(
            (info.codec.as_str(), info.width, info.height),
            ("tiff", size.0, size.1)
        );
        let px = still::read(&b, &path, None, &c).expect("read");
        assert_eq!((px.width, px.height), size);
        assert_seen(&px, n, &QUAD, 0, &format!("TIFF orientation {n}"));
    }

    // Alpha: associated (premultiplied colour) and not.
    let rgba = [64u8, 32, 16, 128, 0, 0, 0, 0];
    for (extra, want) in [(1, [128u8, 64, 32, 128]), (2, [64, 32, 16, 128])] {
        let page = Page {
            samples: 4,
            extra: Some(extra),
            ..rgb_page((2, 1), &rgba)
        };
        std::fs::write(&path, tiff(&[page])).expect("write");
        let px = still::read(&b, &path, None, &c).expect("read");
        assert!(px.alpha);
        let got = at(&px, 0, 0);
        assert!(
            near(rgb(got), rgb(want), 1) && got[3] == 128,
            "ExtraSamples {extra}: {got:?}"
        );
        assert_eq!(at(&px, 1, 0)[3], 0);
    }

    // 16 bits; grey; the first of two pages.
    let wide: Vec<u8> = [0xFF00u16, 0x8000, 0x0080]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let page = Page {
        bits: 16,
        ..rgb_page((1, 1), &wide)
    };
    std::fs::write(&path, tiff(&[page])).expect("write");
    assert_eq!(
        still::read(&b, &path, None, &c).expect("read").rgba,
        [254, 128, 0, 255]
    );
    let page = Page {
        samples: 1,
        photometric: 1,
        ..rgb_page((2, 1), &[0, 200])
    };
    std::fs::write(&path, tiff(&[page])).expect("write");
    assert_eq!(
        still::read(&b, &path, None, &c).expect("read").rgba,
        [0, 0, 0, 255, 200, 200, 200, 255]
    );
    let (red, blue) = ([255u8, 0, 0].repeat(4), [0u8, 0, 255].repeat(9));
    std::fs::write(
        &path,
        tiff(&[rgb_page((2, 2), &red), rgb_page((3, 3), &blue)]),
    )
    .expect("write");
    let px = still::read(&b, &path, None, &c).expect("read");
    assert_eq!((px.width, px.height), (2, 2));
    assert_eq!(px.rgba, [255, 0, 0, 255].repeat(4));

    let cmyk = [0u8, 255, 255, 0];
    let page = Page {
        samples: 4,
        photometric: 5,
        ..rgb_page((1, 1), &cmyk)
    };
    std::fs::write(&path, tiff(&[page])).expect("write");
    let e = still::read(&b, &path, None, &c).expect_err("CMYK");
    assert!(e.to_string().contains("CMYK"), "{e}");
}

// ------------------------------------------------------------------------------------- WebP

/// The chunks of a WebP file after its header.
fn webp_chunks(file: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut out = Vec::new();
    let mut at = 12;
    while at + 8 <= file.len() {
        let kind: [u8; 4] = file[at..at + 4].try_into().expect("four bytes");
        let n = u32::from_le_bytes(file[at + 4..at + 8].try_into().expect("four bytes")) as usize;
        out.push((kind, file[at + 8..at + 8 + n].to_vec()));
        at += 8 + n + (n & 1);
    }
    out
}

fn webp_file(chunks: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for (kind, data) in chunks {
        body.extend_from_slice(kind);
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(data);
        if data.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut f = b"RIFF".to_vec();
    f.extend_from_slice(&(body.len() as u32).to_le_bytes());
    f.extend_from_slice(&body);
    f
}

fn vp8x(flags: u8, (w, h): (u32, u32)) -> ([u8; 4], Vec<u8>) {
    let mut v = vec![flags, 0, 0, 0];
    v.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
    v.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
    (*b"VP8X", v)
}

#[test]
fn webp_lossy_lossless_alpha_orientation_and_animation() {
    let Some(b) = backend() else { return };
    if !has_encoder("libwebp", "WebP pictures") {
        return;
    }
    let c = CancelToken::new();
    let dir = workdir("webp");
    let png = dir.join("q.png");
    png_file(
        &png,
        (96, 64),
        rgb8(),
        &quads(96, 64, &opaque(QUAD), 3),
        &[],
    );
    let alpha = [255u8, 128, 64, 0];
    let quad_alpha: [[u8; 4]; 4] = std::array::from_fn(|k| {
        let [r, g, bl] = QUAD[k];
        [r, g, bl, alpha[k]]
    });
    let png_a = dir.join("qa.png");
    let kind = (png::ColorType::Rgba, png::BitDepth::Eight);
    png_file(&png_a, (96, 64), kind, &quads(96, 64, &quad_alpha, 4), &[]);
    let lossy = dir.join("lossy.webp");
    let lossless = dir.join("lossless.webp");
    let lossy_alpha = dir.join("lossy-alpha.webp");
    ffmpeg(&[
        "-i",
        s(&png),
        "-c:v",
        "libwebp",
        "-lossless",
        "0",
        "-quality",
        "95",
        s(&lossy),
    ]);
    ffmpeg(&[
        "-i",
        s(&png_a),
        "-c:v",
        "libwebp",
        "-lossless",
        "1",
        s(&lossless),
    ]);
    let args = ["-c:v", "libwebp", "-lossless", "0", "-quality", "95"];
    ffmpeg(&[&["-i", s(&png_a)], &args[..], &[s(&lossy_alpha)]].concat());

    let px = still::read(&b, &lossy, None, &c).expect("lossy");
    assert!(!px.alpha);
    assert_seen(&px, 1, &QUAD, 6, "lossy WebP");
    for (path, tolerance) in [(&lossless, 0), (&lossy_alpha, 6)] {
        let info = still::info(&b, path, &c).expect("info");
        assert_eq!((info.codec.as_str(), info.alpha), ("webp", true));
        let px = still::read(&b, path, None, &c).expect("read");
        assert!(px.alpha);
        let q = quarters(&px);
        for k in 0..4 {
            assert!(
                q[k][3].abs_diff(alpha[k]) <= 1,
                "{path:?} alpha {k}: {:?}",
                q[k]
            );
            if alpha[k] > 0 {
                assert!(
                    near(rgb(q[k]), QUAD[k], tolerance),
                    "{path:?} {k}: {:?}",
                    q[k]
                );
            }
        }
    }

    // The lossy picture in a file of the extended kind, with EXIF orientation 6.
    let file = std::fs::read(&lossy).expect("lossy.webp");
    let image = webp_chunks(&file)
        .into_iter()
        .find(|(k, _)| k == b"VP8 ")
        .expect("a VP8 chunk");
    let turned = dir.join("turned.webp");
    let chunks = [
        vp8x(0x08, (96, 64)),
        image.clone(),
        (*b"EXIF", exif_orientation(6)),
    ];
    std::fs::write(&turned, webp_file(&chunks)).expect("write");
    let info = still::info(&b, &turned, &c).expect("info");
    assert_eq!((info.width, info.height), (64, 96));
    let px = still::read(&b, &turned, None, &c).expect("read");
    assert_eq!((px.width, px.height), (64, 96));
    assert_seen(&px, 6, &QUAD, 6, "WebP orientation 6");

    // Animated: refused with its reason.
    let mut frame = vec![0; 16];
    frame[6..9].copy_from_slice(&95u32.to_le_bytes()[..3]);
    frame[9..12].copy_from_slice(&63u32.to_le_bytes()[..3]);
    frame.extend_from_slice(image.0.as_slice());
    frame.extend_from_slice(&(image.1.len() as u32).to_le_bytes());
    frame.extend_from_slice(&image.1);
    let anim = (*b"ANIM", vec![0; 6]);
    let animated = dir.join("animated.webp");
    let chunks = [vp8x(0x02, (96, 64)), anim, (*b"ANMF", frame)];
    std::fs::write(&animated, webp_file(&chunks)).expect("write");
    let e = still::info(&b, &animated, &c).expect_err("animated");
    assert!(e.to_string().contains("animated"), "{e}");
}

// ------------------------------------------------------------------------------------- AVIF

#[test]
fn avif_of_8_and_10_bits() {
    let Some(b) = backend() else { return };
    if !has_encoder("libaom-av1", "AVIF pictures") {
        return;
    }
    let c = CancelToken::new();
    let dir = workdir("avif");
    let png = dir.join("q.png");
    png_file(
        &png,
        (96, 64),
        rgb8(),
        &quads(96, 64, &opaque(QUAD), 3),
        &[],
    );
    for fmt in ["yuv420p", "yuv420p10le", "yuv444p"] {
        let avif = dir.join(format!("{fmt}.avif"));
        ffmpeg(&[
            "-i",
            s(&png),
            "-c:v",
            "libaom-av1",
            "-crf",
            "8",
            "-cpu-used",
            "8",
            "-pix_fmt",
            fmt,
            "-frames:v",
            "1",
            "-f",
            "avif",
            s(&avif),
        ]);
        let info = still::info(&b, &avif, &c).expect("info");
        assert_eq!(
            (info.codec.as_str(), info.width, info.height, info.alpha),
            ("avif", 96, 64, false),
            "{fmt}"
        );
        let px = still::read(&b, &avif, None, &c).expect("read");
        assert_seen(&px, 1, &QUAD, 6, &format!("AVIF {fmt}"));
    }
}

// ---------------------------------------------------------------------- prepare, read, refusals

/// The chunk names of a PNG file.
fn png_chunks(file: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 8;
    while at + 8 <= file.len() {
        let n = u32::from_be_bytes(file[at..at + 4].try_into().expect("four bytes")) as usize;
        out.push(String::from_utf8_lossy(&file[at + 4..at + 8]).into_owned());
        at += 12 + n;
    }
    out
}

#[test]
fn prepare_writes_a_plain_png_in_place() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let dir = workdir("prepare");
    for (name, within, size, colour_type) in [
        ("grid.heic", Some((550, 550)), (550, 300), 2u8),
        ("p3.heic", None, (96, 64), 2),
        ("alpha.heic", Some((300, 300)), (300, 50), 6),
        ("grid-o6.heic", Some((300, 2000)), (300, 550), 2),
    ] {
        let out = dir.join(format!("{name}.png"));
        let info = still::prepare(&b, &data(name), within, &out, &c).expect("prepare");
        assert_eq!((info.width, info.height), size, "{name}");
        let file = std::fs::read(&out).expect("the prepared file");
        // IHDR: 8 bits, RGB or RGBA; no colour chunks (the values are sRGB's).
        assert_eq!((file[24], file[25]), (8, colour_type), "{name}");
        let chunks = png_chunks(&file);
        for colour in ["iCCP", "sRGB", "gAMA", "cHRM", "cICP"] {
            assert!(!chunks.iter().any(|k| k == colour), "{name}: {chunks:?}");
        }
        let read = still::read(&b, &data(name), within, &c).expect("read");
        let again = still::read(&b, &out, None, &c).expect("read the prepared file");
        assert_eq!((again.width, again.height), size);
        assert_eq!(again.rgba, read.rgba, "{name}");
    }
    // The same picture prepared by several threads at once, to the same place.
    let out = dir.join("same.png");
    std::thread::scope(|scope| {
        let runs: Vec<_> = (0..6)
            .map(|_| scope.spawn(|| still::prepare(&b, &data("grid.heic"), None, &out, &c)))
            .collect();
        for r in runs {
            r.join().expect("a thread").expect("prepare");
        }
    });
    let read = still::read(&b, &data("grid.heic"), None, &c).expect("read");
    let again = still::read(&b, &out, None, &c).expect("read the prepared file");
    assert!(again == read, "the same picture");
    let mut left: Vec<_> = std::fs::read_dir(&dir)
        .expect("list")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            "alpha.heic.png",
            "grid-o6.heic.png",
            "grid.heic.png",
            "p3.heic.png",
            "same.png"
        ]
    );
}

#[test]
fn read_scales_down_never_up() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let path = data("grid.heic");
    let px = still::read(&b, &path, Some((4000, 4000)), &c).expect("read");
    assert_eq!((px.width, px.height), (1100, 600));
    let px = still::read(&b, &path, Some((110, 110)), &c).expect("read");
    assert_eq!((px.width, px.height), (110, 60));
    assert_seen(&px, 1, &QUAD, 6, "grid.heic at 110x60");
    assert_eq!(
        still::within_size((1100, 600), Some((550, 1000))),
        (550, 300)
    );
    assert_eq!(still::within_size((1100, 600), None), (1100, 600));
}

#[test]
fn refusals_errors_and_cancel() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let dir = workdir("refusals");
    assert!(still::is_still(Path::new("a/B.HEIC")) && still::is_still(Path::new("x.tif")));
    assert!(!still::is_still(Path::new("a.mp4")) && !still::is_still(Path::new("heic")));

    let text = dir.join("not.png");
    std::fs::write(&text, b"not a picture at all").expect("write");
    let e = still::info(&b, &text, &c).expect_err("not a picture");
    assert!(matches!(e, MediaError::Unsupported(_)), "{e}");
    // GIF is no kind read here: said so, whatever the name.
    let gif = dir.join("a.png");
    std::fs::write(&gif, b"GIF89a\x01\0\x01\0\0\0\0;").expect("write");
    let e = still::read(&b, &gif, None, &c).expect_err("a GIF");
    assert!(
        e.to_string().contains("not a picture of a kind read here"),
        "{e}"
    );
    let e = still::read(&b, &dir.join("missing.png"), None, &c).expect_err("missing");
    assert!(matches!(e, MediaError::Io(_)), "{e}");
    // A PNG that says it is 70,000 x 70,000 pixels.
    let mut big = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    let ihdr = [70_000u32.to_be_bytes(), 70_000u32.to_be_bytes()].concat();
    big.extend_from_slice(&ihdr);
    big.extend_from_slice(&[8, 2, 0, 0, 0]);
    let crc = crc32(&big[12..]);
    big.extend_from_slice(&crc.to_be_bytes());
    big.extend_from_slice(b"\0\0\0\0IDAT\x35\xaf\x06\x1e\0\0\0\0IEND\xae\x42\x60\x82");
    let huge = dir.join("huge.png");
    std::fs::write(&huge, &big).expect("write");
    let e = still::info(&b, &huge, &c).expect_err("too large");
    assert!(e.to_string().contains("70000x70000"), "{e}");

    let cancelled = CancelToken::new();
    cancelled.cancel();
    let path = data("grid.heic");
    let out = dir.join("out.png");
    assert!(matches!(
        still::info(&b, &path, &cancelled),
        Err(MediaError::Cancelled)
    ));
    assert!(matches!(
        still::read(&b, &path, None, &cancelled),
        Err(MediaError::Cancelled)
    ));
    let prepared = still::prepare(&b, &path, None, &out, &cancelled);
    assert!(matches!(prepared, Err(MediaError::Cancelled)));
    assert!(!out.exists());
}

// ---------------------------------------------------------------------------------- as stored

/// What a plain decoder shows of a PNG or JPEG file, as `resvg` decodes them for drawings: PNG
/// at 8 bits (`png`'s `normalize_to_color8`: 16 bits cut to their high byte), JPEG by
/// `zune-jpeg` with its default options. RGBA, nothing turned, no colour converted.
fn plainly(path: &Path) -> Vec<u8> {
    let file = std::fs::read(path).expect("read");
    if !file.starts_with(b"\x89PNG") {
        let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
        let mut d = JpegDecoder::new_with_options(Cursor::new(&file), options);
        return d.decode().expect("a JPEG");
    }
    let mut d = png::Decoder::new(Cursor::new(&file));
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info().expect("a PNG");
    let mut buf = vec![0; r.output_buffer_size().expect("its size")];
    let out = r.next_frame(&mut buf).expect("its picture");
    let px = &buf[..out.buffer_size()];
    match r.output_color_type().0 {
        png::ColorType::Grayscale => px.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        png::ColorType::GrayscaleAlpha => (px.as_chunks::<2>().0.iter())
            .flat_map(|&[v, a]| [v, v, v, a])
            .collect(),
        png::ColorType::Rgb => (px.as_chunks::<3>().0.iter())
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect(),
        png::ColorType::Rgba | png::ColorType::Indexed => px.to_vec(),
    }
}

/// `profile` with its curves renamed into tables (`A2B0`...): a profile of tables, which is
/// read as sRGB.
fn of_tables(profile: &[u8]) -> Vec<u8> {
    let mut p = profile.to_vec();
    for (from, to) in [(b"rTRC", b"A2B0"), (b"gTRC", b"A2B1"), (b"bTRC", b"A2B2")] {
        let at = position(&p, from);
        p[at..at + 4].copy_from_slice(to);
    }
    p
}

/// `as_stored`: the file as stored is the picture `read` gives, and then a plain decoder gives
/// exactly `read`'s values (a file keeps its bytes in drawings). Turned files, descriptions of
/// colour that change values, 16 bits and YCbCr converted here are not as stored.
#[test]
fn as_stored_when_read_changes_nothing() {
    let Some(b) = backend() else { return };
    let c = CancelToken::new();
    let dir = workdir("as-stored");
    let app2 = |p: &[u8]| [b"ICC_PROFILE\0\x01\x01".as_slice(), p].concat();
    let iccp = |p: &[u8]| [b"p\0\0".as_slice(), &miniz(p)].concat();
    let p3 = icc_profile("Display P3 (test)", P3_D50, &srgb_para());
    let srgb_by_table = icc_profile("sRGB IEC61966-2.1", SRGB_D50, &srgb_table());
    let srgb_by_para = icc_profile("sRGB (parameters)", SRGB_D50, &srgb_para());
    let tables = of_tables(&srgb_by_table);
    let broken = b"not a colour profile".to_vec();

    // Each file: its name, its bytes, whether it is as stored, and what its profile names (None:
    // no profile named).
    let mut files: Vec<(String, Vec<u8>, bool, Option<&str>)> = Vec::new();
    let jpeg = quarters_jpeg(&dir);
    for n in 1..=8u16 {
        let turned = with_segment(&jpeg, 0xE1, &exif_segment(&exif_orientation(n)));
        files.push((format!("o{n}.jpg"), turned, n == 1, None));
    }
    let jpegs = [
        ("plain.jpg", jpeg.clone(), true, None),
        (
            "srgb-table.jpg",
            with_segment(&jpeg, 0xE2, &app2(&srgb_by_table)),
            true,
            None,
        ),
        (
            "srgb-para.jpg",
            with_segment(&jpeg, 0xE2, &app2(&srgb_by_para)),
            true,
            None,
        ),
        (
            "p3.jpg",
            with_segment(&jpeg, 0xE2, &app2(&p3)),
            false,
            Some("Display P3"),
        ),
        (
            "tables.jpg",
            with_segment(&jpeg, 0xE2, &app2(&tables)),
            true,
            Some("of tables"),
        ),
        (
            "broken.jpg",
            with_segment(&jpeg, 0xE2, &app2(&broken)),
            true,
            Some("cannot be read"),
        ),
        (
            "adobe.jpg",
            with_segment(&jpeg, 0xE1, &exif_segment(&exif_adobe_rgb())),
            false,
            Some("Adobe RGB"),
        ),
    ];
    files.extend(jpegs.map(|(n, f, a, p)| (n.to_string(), f, a, p)));

    let png = |name: &str, kind, samples: &[u8], chunks: &[(&[u8; 4], Vec<u8>)]| {
        let path = dir.join(name);
        png_file(&path, (96, 64), kind, samples, chunks);
        std::fs::read(&path).expect("png")
    };
    let rgb = quads(96, 64, &opaque(QUAD), 3);
    // 16 bits whose low bytes round up: 0x01FF is 2 here, 1 cut to its high byte.
    let wide: Vec<u8> = rgb
        .iter()
        .flat_map(|&v| [v.saturating_sub(1), 0xFF])
        .collect();
    let rgb16 = (png::ColorType::Rgb, png::BitDepth::Sixteen);
    let rgba = (png::ColorType::Rgba, png::BitDepth::Eight);
    let quad_alpha: [[u8; 4]; 4] = std::array::from_fn(|k| {
        let [r, g, bl] = QUAD[k];
        [r, g, bl, [255, 128, 64, 0][k]]
    });
    let gama = 45_455u32.to_be_bytes().to_vec();
    let chrm = |v: [u32; 8]| -> Vec<u8> { v.iter().flat_map(|v| v.to_be_bytes()).collect() };
    let bt709 = chrm([
        31_270, 32_900, 64_000, 33_000, 30_000, 60_000, 15_000, 6_000,
    ]);
    let adobe = chrm([
        31_270, 32_900, 64_000, 33_000, 21_000, 71_000, 15_000, 6_000,
    ]);
    let pngs = [
        ("plain.png", png("plain.png", rgb8(), &rgb, &[]), true, None),
        (
            "o6.png",
            png("o6.png", rgb8(), &rgb, &[(b"eXIf", exif_orientation(6))]),
            false,
            None,
        ),
        ("16.png", png("16.png", rgb16, &wide, &[]), false, None),
        (
            "alpha.png",
            png("alpha.png", rgba, &quads(96, 64, &quad_alpha, 4), &[]),
            true,
            None,
        ),
        (
            "srgb-table.png",
            png(
                "srgb-table.png",
                rgb8(),
                &rgb,
                &[(b"iCCP", iccp(&srgb_by_table))],
            ),
            true,
            None,
        ),
        (
            "p3.png",
            png("p3.png", rgb8(), &rgb, &[(b"iCCP", iccp(&p3))]),
            false,
            Some("Display P3"),
        ),
        (
            "broken.png",
            png("broken.png", rgb8(), &rgb, &[(b"iCCP", iccp(&broken))]),
            true,
            Some("cannot be read"),
        ),
        (
            "srgb-chunk.png",
            png("srgb-chunk.png", rgb8(), &rgb, &[(b"sRGB", vec![0])]),
            true,
            None,
        ),
        // A gamma of 1/2.2 is what writers put for sRGB: alone, or with sRGB's primaries, it is
        // sRGB, as macOS reads it; with other primaries it is the power stated.
        (
            "gamma.png",
            png("gamma.png", rgb8(), &rgb, &[(b"gAMA", gama.clone())]),
            true,
            None,
        ),
        (
            "gamma-chrm.png",
            png(
                "gamma-chrm.png",
                rgb8(),
                &rgb,
                &[(b"cHRM", bt709.clone()), (b"gAMA", gama.clone())],
            ),
            true,
            None,
        ),
        (
            "gamma-adobe.png",
            png(
                "gamma-adobe.png",
                rgb8(),
                &rgb,
                &[(b"cHRM", adobe), (b"gAMA", gama.clone())],
            ),
            false,
            Some("gamma 2.20, PNG chromaticities"),
        ),
        (
            "gamma-1.96.png",
            png(
                "gamma-1.96.png",
                rgb8(),
                &rgb,
                &[(b"gAMA", 50_994u32.to_be_bytes().to_vec())],
            ),
            false,
            Some("gamma 1.96"),
        ),
        // What FFmpeg (9.1) writes for a frame of BT.709 video.
        (
            "video.png",
            png(
                "video.png",
                rgb8(),
                &rgb,
                &[
                    (b"cICP", vec![1, 1, 0, 1]),
                    (b"cHRM", bt709),
                    (b"gAMA", gama),
                ],
            ),
            true,
            None,
        ),
    ];
    files.extend(pngs.map(|(n, f, a, p)| (n.to_string(), f, a, p)));
    // A frame of BT.709 video saved by FFmpeg itself.
    let frame = dir.join("frame.png");
    let tags = "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709";
    let source = "testsrc2=size=96x64:rate=1";
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        source,
        "-vf",
        tags,
        "-frames:v",
        "1",
        s(&frame),
    ]);
    let ffmpeg_frame = std::fs::read(&frame).expect("frame");
    files.push(("frame.png".into(), ffmpeg_frame, true, None));

    for (name, file, as_stored, profile) in &files {
        let path = dir.join(name);
        std::fs::write(&path, file).expect("write");
        let info = still::info(&b, &path, &c).expect("info");
        assert_eq!(info.as_stored, *as_stored, "{name}: {info:?}");
        match profile {
            None => assert_eq!(info.profile, None, "{name}"),
            Some(p) => assert!(
                info.profile.as_deref().is_some_and(|q| q.contains(p)),
                "{name}: {:?}",
                info.profile
            ),
        }
        let read = still::read(&b, &path, None, &c).expect("read");
        let plain = plainly(&path);
        if *as_stored {
            assert!(
                read.rgba == plain,
                "{name}: read differs from a plain decoder"
            );
        } else {
            assert!(
                read.rgba != plain,
                "{name}: read gives what a plain decoder gives"
            );
        }
    }

    // The kinds that drawings do not take: HEIC (YCbCr), lossy and lossless WebP, TIFF.
    let info = |path: &Path| still::info(&b, path, &c).expect("info").as_stored;
    assert!(!info(&data("grid.heic")) && !info(&data("p3.heic")));
    let tiff_rgb = quads(12, 8, &opaque(QUAD), 3);
    let tiff_rgba = quads(12, 8, &quad_alpha, 4);
    let tiff_16: Vec<u8> = tiff_rgb.iter().flat_map(|&v| [v, v]).collect();
    let page = |samples, bits, extra, orientation, data| Page {
        size: (12, 8),
        samples,
        bits,
        photometric: 2,
        extra,
        orientation,
        data,
    };
    for (name, p, as_stored) in [
        ("plain.tif", page(3, 8, None, None, &tiff_rgb[..]), true),
        ("o6.tif", page(3, 8, None, Some(6), &tiff_rgb[..]), false),
        (
            "straight.tif",
            page(4, 8, Some(2), None, &tiff_rgba[..]),
            true,
        ),
        (
            "associated.tif",
            page(4, 8, Some(1), None, &tiff_rgba[..]),
            false,
        ),
        ("16.tif", page(3, 16, None, None, &tiff_16[..]), false),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, tiff(&[p])).expect("write");
        assert_eq!(info(&path), as_stored, "{name}");
    }
    if has_encoder("libwebp", "WebP pictures") {
        let source = dir.join("plain.png");
        for (lossless, as_stored) in [("0", false), ("1", true)] {
            let path = dir.join(format!("{lossless}.webp"));
            ffmpeg(&[
                "-i",
                s(&source),
                "-c:v",
                "libwebp",
                "-lossless",
                lossless,
                s(&path),
            ]);
            assert_eq!(info(&path), as_stored, "lossless {lossless}");
        }
    }
}

// ----------------------------------------------------------------------------- hostile files

/// Where `what` first is in `file`.
fn position(file: &[u8], what: &[u8]) -> usize {
    (file.windows(what.len()).position(|w| w == what)).expect("in the file")
}

/// `info` of `file` cut at every length up to `header` bytes and beyond it at every 61st, and
/// with each of the first `header` bytes changed: a description or an error every time, never a
/// panic. Returns the number of calls.
fn info_of_every_cut_and_change(
    b: &Backend,
    path: &Path,
    what: &str,
    file: &[u8],
    header: usize,
) -> usize {
    let c = CancelToken::new();
    std::fs::write(path, file).expect("write");
    assert!(still::info(b, path, &c).is_ok(), "{what} as made");
    let header = header.min(file.len());
    let mut calls = 0;
    let mut call = |bytes: &[u8], how: &dyn Fn() -> String| {
        std::fs::write(path, bytes).expect("write");
        let info = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            still::info(b, path, &c).map(|_| ())
        }));
        assert!(info.is_ok(), "{what}: info panicked on {}", how());
        calls += 1;
    };
    for cut in (0..file.len()).filter(|&i| i <= header || i % 61 == 0) {
        call(&file[..cut], &|| format!("its first {cut} bytes"));
    }
    let mut changed = file.to_vec();
    for i in 0..header {
        let was = file[i];
        for v in [was ^ 0x01, was ^ 0x80, 0x00, 0xFF] {
            if v != was {
                changed[i] = v;
                call(&changed, &|| {
                    format!("byte {i} changed from {was:#04x} to {v:#04x}")
                });
            }
        }
        changed[i] = was;
    }
    calls
}

/// One file of each kind read here, with a colour profile and an orientation where it can hold
/// them: `info` of any cut or changed byte returns. It runs no FFmpeg.
#[test]
fn info_of_any_cut_or_changed_file_returns() {
    let Some(b) = backend() else { return };
    let dir = workdir("hostile");
    let path = dir.join("hostile");
    let profile = icc_profile("Linear (test)", SRGB_D50, &gamma(1.0));
    // Each file, and how much of it is headers: up to where its coded samples begin, or a
    // little after, where their first bytes say something of the picture.
    let mut files: Vec<(&str, Vec<u8>, usize)> = Vec::new();

    let alpha = [255u8, 128, 64, 0];
    let quad_alpha: [[u8; 4]; 4] = std::array::from_fn(|k| {
        let [r, g, bl] = QUAD[k];
        [r, g, bl, alpha[k]]
    });
    let png = dir.join("source.png");
    let iccp = [b"linear\0\0".as_slice(), &miniz(&profile)].concat();
    let rgba8 = (png::ColorType::Rgba, png::BitDepth::Eight);
    let chunks = [(b"iCCP", iccp), (b"eXIf", exif_orientation(6))];
    png_file(&png, (12, 8), rgba8, &quads(12, 8, &quad_alpha, 4), &chunks);
    let file = std::fs::read(&png).expect("png");
    let header = position(&file, b"IDAT") + 4;
    files.push(("PNG", file, header));

    let jpeg = quarters_jpeg(&dir);
    let icc = [b"ICC_PROFILE\0\x01\x01".as_slice(), &profile].concat();
    let jpeg = with_segment(&jpeg, 0xE2, &icc);
    let jpeg = with_segment(&jpeg, 0xE1, &exif_segment(&exif_orientation(6)));
    let sos = position(&jpeg, &[0xFF, 0xDA]);
    let header = sos + 2 + usize::from(u16::from_be_bytes([jpeg[sos + 2], jpeg[sos + 3]]));
    files.push(("JPEG", jpeg, header));

    for name in ["grid-o6.heic", "alpha.heic", "p3.heic", "grey.heic"] {
        let file = std::fs::read(data(name)).expect("HEIC");
        let header = position(&file, b"mdat") + 4 + 16;
        files.push((name, file, header));
    }

    let page = Page {
        size: (12, 8),
        samples: 4,
        bits: 8,
        photometric: 2,
        extra: Some(1),
        orientation: Some(8),
        data: &quads(12, 8, &quad_alpha, 4),
    };
    let file = tiff(&[page]);
    let header = file.len();
    files.push(("TIFF", file, header));

    let small = dir.join("small.png");
    png_file(&small, (16, 16), rgba8, &quads(16, 16, &quad_alpha, 4), &[]);
    if has_encoder("libaom-av1", "AVIF pictures") {
        let avif = dir.join("a.avif");
        let args = [
            "-c:v",
            "libaom-av1",
            "-cpu-used",
            "8",
            "-pix_fmt",
            "yuv420p10le",
        ];
        let to = ["-frames:v", "1", "-f", "avif", s(&avif)];
        ffmpeg(&[&["-i", s(&small)], &args[..], &to[..]].concat());
        let file = std::fs::read(&avif).expect("avif");
        let header = position(&file, b"mdat") + 4 + 32;
        files.push(("AVIF", file, header));
    }
    if has_encoder("libwebp", "WebP pictures") {
        let lossy = dir.join("lossy.webp");
        let lossless = dir.join("lossless.webp");
        let webp = ["-c:v", "libwebp", "-quality", "90", "-lossless"];
        ffmpeg(&[&["-i", s(&small)], &webp[..], &["0", s(&lossy)]].concat());
        ffmpeg(&[&["-i", s(&small)], &webp[..], &["1", s(&lossless)]].concat());
        // The lossy picture with alpha, a profile and EXIF data around it.
        let mut chunks = vec![vp8x(0x10 | 0x20 | 0x08, (16, 16))];
        chunks.push((*b"ICCP", profile.clone()));
        let lossy = std::fs::read(&lossy).expect("lossy");
        chunks.extend(
            webp_chunks(&lossy)
                .into_iter()
                .filter(|(k, _)| k != b"VP8X"),
        );
        chunks.push((*b"EXIF", exif_orientation(6)));
        let file = webp_file(&chunks);
        let header = file.len();
        files.push(("lossy WebP", file, header));
        let file = std::fs::read(&lossless).expect("lossless");
        let header = file.len();
        files.push(("lossless WebP", file, header));
    }

    for (what, file, header) in &files {
        let start = std::time::Instant::now();
        let calls = info_of_every_cut_and_change(&b, &path, what, file, *header);
        eprintln!(
            "{what}, {} bytes ({header} of headers): {calls} calls of info in {:.1?}",
            file.len(),
            start.elapsed()
        );
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &x in data {
        c ^= u32::from(x);
        for _ in 0..8 {
            c = if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}
