//! HEIF and AVIF files (ISO/IEC 23008-12 on the ISO base media file format): where the primary
//! picture's coded data lies, how its tiles are put together, cropped, turned and coloured, its
//! alpha, and the streams FFmpeg's decoders read (HEVC as Annex B, AV1 as IVF).
//!
//! FFmpeg reads these containers differently by version (6.1 refuses HEIC, 8.0 shows the first
//! tile of a grid as the picture, 9.1 the whole), so only the coded tiles go to its decoders,
//! which every version has, and the rest is done here and in [`crate::photo`].
//!
//! Read: the primary item (`pitm`) as one coded picture (`hvc1`, `av01`), a grid of them
//! (`grid`), or through `iden` and `tmap` (its base picture: the HDR gain map is left out);
//! `ispe`, `clap`, `irot` and `imir` in the order they are associated; `colr` (ICC profile and
//! `nclx`), else the colour description of the coded stream; alpha from an auxiliary picture
//! (`auxl`) of type alpha, premultiplied when `prem` says so. Left out without a word:
//! thumbnails, depth and other auxiliary pictures, Exif (it does not turn the picture), XMP and
//! sequences (`moov`). Refused with a reason: other coded or derived kinds, protected items,
//! essential properties not known here, tiles turned or cropped by themselves, data in other
//! files.
//!
//! Files are untrusted: every size, count and offset is checked against the bytes there are
//! before it is used, loops are bounded by the bytes they read, nothing is allocated by a number
//! read from the file, and pictures are bounded by [`MAX_SIDE`].

use crate::exif::Orientation;
use crate::icc::Nclx;
use crate::photo::Siting;
use std::collections::HashMap;
use std::ops::Range;

/// Pixels of a side of a picture or tile, at most.
pub const MAX_SIDE: u32 = 65_535;
/// Boxes in one container, items, properties, references, extents: each at most.
const MAX_COUNT: usize = 1 << 16;
/// Pieces of data (extents), items referred to and property associations, each in all: real
/// files have a few for each item, and some cost no bytes to state (an extent of sizes 0).
const MAX_TOTAL: usize = 1 << 20;

/// The decoder a coded picture needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Hevc,
    Av1,
}

/// What the coded stream says about its pictures.
#[derive(Debug, Clone, PartialEq)]
pub struct Coding {
    /// Bits per sample (8 to 12).
    pub bits: u8,
    /// Chroma halved in columns and rows; `None`: grey.
    pub chroma: Option<(bool, bool)>,
    /// Size of a decoded picture (HEVC: the SPS's cropped size; AV1: from `ispe`).
    pub size: Option<(u32, u32)>,
    /// The stream's colour description, when it gives one.
    pub nclx: Option<Nclx>,
    /// Range when the stream says (it always does for HEVC and AV1).
    pub full_range: bool,
    /// Where chroma lies, when the stream says (HEVC's VUI, AV1's sample position).
    pub chroma_at: Option<Siting>,
}

impl Coding {
    /// Where chroma lies: where the stream says, else as macOS reads such files (measured
    /// against ColorSync, HEVC and AV1 alike: with the top left luma sample at 8 bits, in the
    /// middle above).
    pub fn siting(&self) -> Siting {
        self.chroma_at.unwrap_or(if self.bits > 8 {
            Siting::CENTER
        } else {
            Siting::TOP_LEFT
        })
    }
}

/// A picture coded as a grid of tiles (one tile when it is no grid).
#[derive(Debug, Clone, PartialEq)]
pub struct Coded {
    pub codec: Codec,
    /// Size of the picture the tiles make, before crops and turns.
    pub width: u32,
    pub height: u32,
    pub columns: u32,
    pub rows: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    /// Each tile's bytes in raster order: pieces of the file.
    pub tiles: Vec<Vec<Range<usize>>>,
    /// The decoder configuration (`hvcC`, `av1C`) all tiles share, as stored.
    pub config: Vec<u8>,
    pub coding: Coding,
}

/// What a HEIF or AVIF file's primary picture is.
#[derive(Debug, Clone, PartialEq)]
pub struct Heif {
    pub picture: Coded,
    pub alpha: Option<Coded>,
    /// The colour is premultiplied by alpha.
    pub premultiplied: bool,
    /// The rectangle of the picture shown, as decoded: x, y, width, height.
    pub crop: (u32, u32, u32, u32),
    pub orientation: Orientation,
    /// The embedded ICC profile.
    pub icc: Option<Range<usize>>,
    /// The `colr nclx` of the picture.
    pub nclx: Option<Nclx>,
    /// The brightest the picture gets, in cd/m² (`clli`).
    pub peak: Option<f64>,
}

impl Heif {
    /// Width and height as shown.
    pub fn size(&self) -> (u32, u32) {
        self.orientation.seen((self.crop.2, self.crop.3))
    }
}

fn err<T>(m: impl Into<String>) -> Result<T, String> {
    Err(m.into())
}

/// A big-endian reader over a slice that fails instead of reading past it.
struct Cur<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn new(b: &'a [u8]) -> Cur<'a> {
        Cur { b, p: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self
            .p
            .checked_add(n)
            .and_then(|e| self.b.get(self.p..e))
            .ok_or("a damaged HEIF file: a box ends early")?;
        self.p += n;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, String> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    /// An unsigned number of `n` bytes (0, 2, 4 or 8).
    fn uint(&mut self, n: u8) -> Result<u64, String> {
        Ok(match n {
            0 => 0,
            2 => u64::from(self.u16()?),
            4 => u64::from(self.u32()?),
            8 => {
                let s = self.take(8)?;
                u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
            }
            _ => return err("a damaged HEIF file: a field of an unknown size"),
        })
    }

    fn fourcc(&mut self) -> Result<[u8; 4], String> {
        let s = self.take(4)?;
        Ok([s[0], s[1], s[2], s[3]])
    }

    /// Version and flags of a full box.
    fn full(&mut self) -> Result<(u8, u32), String> {
        let v = self.u32()?;
        Ok(((v >> 24) as u8, v & 0x00FF_FFFF))
    }

    fn rest(&mut self) -> &'a [u8] {
        let s = &self.b[self.p.min(self.b.len())..];
        self.p = self.b.len();
        s
    }
}

/// A box: its type and where its body lies in the file.
#[derive(Debug, Clone)]
struct Bx {
    kind: [u8; 4],
    body: Range<usize>,
}

/// The box at `at` of `file[..end]`.
fn one_box(file: &[u8], at: usize, end: usize) -> Result<Bx, String> {
    let mut c = Cur::new(file.get(at..end).unwrap_or_default());
    let size = c.u32()?;
    let kind = c.fourcc()?;
    let (head, size) = match size {
        0 => (8, end.saturating_sub(at) as u64),
        1 => (16, c.uint(8)?),
        s => (8, u64::from(s)),
    };
    let head = if &kind == b"uuid" { head + 16 } else { head };
    let stop = usize::try_from(size)
        .ok()
        .and_then(|s| at.checked_add(s))
        .filter(|&e| e <= end && size >= head as u64)
        .ok_or("a damaged HEIF file: a box larger than what holds it")?;
    Ok(Bx {
        kind,
        body: at + head..stop,
    })
}

/// The boxes in `file[range]`.
fn boxes(file: &[u8], range: Range<usize>) -> Result<Vec<Bx>, String> {
    let mut out = Vec::new();
    let mut at = range.start;
    while at < range.end {
        if out.len() >= MAX_COUNT {
            return err("a damaged HEIF file: too many boxes");
        }
        let b = one_box(file, at, range.end)?;
        at = b.body.end;
        out.push(b);
    }
    Ok(out)
}

/// The boxes at the top of the file. Once `ftyp` and `meta` are read, a damaged box ends them
/// without an error: cameras and tools append data after the last box, and the data of the
/// picture is checked where it is used.
fn top_boxes(file: &[u8]) -> Result<Vec<Bx>, String> {
    let mut out: Vec<Bx> = Vec::new();
    let mut at = 0;
    while at < file.len() {
        let read = find(&out, b"ftyp").is_some() && find(&out, b"meta").is_some();
        if out.len() >= MAX_COUNT {
            if read {
                break;
            }
            return err("a damaged HEIF file: too many boxes");
        }
        match one_box(file, at, file.len()) {
            Ok(b) => {
                at = b.body.end;
                out.push(b);
            }
            Err(_) if read => break,
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

fn find<'b>(list: &'b [Bx], kind: &[u8; 4]) -> Option<&'b Bx> {
    list.iter().find(|b| &b.kind == kind)
}

#[derive(Debug, Clone)]
struct Item {
    kind: [u8; 4],
    protected: bool,
}

/// Where an item's data is: in the file or in `idat`, in pieces.
#[derive(Debug, Clone)]
struct Location {
    idat: bool,
    extents: Vec<(u64, u64)>,
}

/// A property and whether readers must understand it.
#[derive(Debug, Clone)]
struct Assoc {
    index: usize,
    essential: bool,
}

struct Meta<'a> {
    file: &'a [u8],
    primary: u32,
    items: HashMap<u32, Item>,
    locations: HashMap<u32, Location>,
    /// Kind, from, to.
    refs: Vec<([u8; 4], u32, Vec<u32>)>,
    properties: Vec<Bx>,
    assoc: HashMap<u32, Vec<Assoc>>,
    idat: Option<Range<usize>>,
}

/// Properties that are read here, or that change nothing in what is shown.
const KNOWN: [&[u8; 4]; 16] = [
    b"hvcC", b"av1C", b"ispe", b"irot", b"imir", b"clap", b"colr", b"pixi", b"auxC", b"clli",
    b"mdcv", b"cclv", b"amve", b"a1lx", b"a1op", b"lsel",
];

impl<'a> Meta<'a> {
    fn parse(file: &'a [u8]) -> Result<Meta<'a>, String> {
        let top = top_boxes(file)?;
        match top.first() {
            Some(b) if &b.kind == b"ftyp" => {}
            _ => return err("not a HEIF or AVIF file (no ftyp box first)"),
        }
        let meta = find(&top, b"meta").ok_or("a HEIF file without a picture (no meta box)")?;
        let mut c = Cur::new(&file[meta.body.clone()]);
        c.full()?;
        let inner = boxes(file, meta.body.start + 4..meta.body.end)?;
        let hdlr = find(&inner, b"hdlr").ok_or("a damaged HEIF file: no handler")?;
        let mut h = Cur::new(&file[hdlr.body.clone()]);
        h.full()?;
        h.u32()?;
        if &h.fourcc()? != b"pict" {
            return err("a HEIF file without a picture (its handler is not pict)");
        }
        let pitm = find(&inner, b"pitm").ok_or("a HEIF file without a primary picture")?;
        let mut p = Cur::new(&file[pitm.body.clone()]);
        let primary = match p.full()?.0 {
            0 => u32::from(p.u16()?),
            _ => p.u32()?,
        };
        let mut m = Meta {
            file,
            primary,
            items: HashMap::new(),
            locations: HashMap::new(),
            refs: Vec::new(),
            properties: Vec::new(),
            assoc: HashMap::new(),
            idat: find(&inner, b"idat").map(|b| b.body.clone()),
        };
        if let Some(b) = find(&inner, b"iinf") {
            m.items(b)?;
        }
        if let Some(b) = find(&inner, b"iloc") {
            m.locations(b)?;
        }
        if let Some(b) = find(&inner, b"iref") {
            m.references(b)?;
        }
        if let Some(b) = find(&inner, b"iprp") {
            m.item_properties(b)?;
        }
        Ok(m)
    }

    fn items(&mut self, b: &Bx) -> Result<(), String> {
        let mut c = Cur::new(&self.file[b.body.clone()]);
        let start = match c.full()?.0 {
            0 => {
                c.u16()?;
                b.body.start + 6
            }
            _ => {
                c.u32()?;
                b.body.start + 8
            }
        };
        for e in boxes(self.file, start..b.body.end)? {
            if &e.kind != b"infe" {
                continue;
            }
            let mut c = Cur::new(&self.file[e.body.clone()]);
            let (version, _) = c.full()?;
            if version < 2 {
                continue;
            }
            let id = if version == 2 {
                u32::from(c.u16()?)
            } else {
                c.u32()?
            };
            let protection = c.u16()?;
            let kind = c.fourcc()?;
            self.items.insert(
                id,
                Item {
                    kind,
                    protected: protection != 0,
                },
            );
            if self.items.len() > MAX_COUNT {
                return err("a damaged HEIF file: too many items");
            }
        }
        Ok(())
    }

    fn locations(&mut self, b: &Bx) -> Result<(), String> {
        let mut c = Cur::new(&self.file[b.body.clone()]);
        let (version, _) = c.full()?;
        if version > 2 {
            return err("a HEIF file of an unknown kind (iloc version)");
        }
        let a = c.u8()?;
        let d = c.u8()?;
        let (off_size, len_size, base_size) = (a >> 4, a & 15, d >> 4);
        let index_size = if version >= 1 { d & 15 } else { 0 };
        for s in [off_size, len_size, base_size, index_size] {
            if ![0, 4, 8].contains(&s) {
                return err("a damaged HEIF file: iloc field sizes");
            }
        }
        let count = if version < 2 {
            u32::from(c.u16()?)
        } else {
            c.u32()?
        };
        let mut pieces = 0usize;
        for _ in 0..count {
            let id = if version < 2 {
                u32::from(c.u16()?)
            } else {
                c.u32()?
            };
            let method = if version >= 1 { c.u16()? & 15 } else { 0 };
            let reference = c.u16()?;
            let base = c.uint(base_size)?;
            let n = c.u16()?;
            pieces += usize::from(n);
            if pieces > MAX_TOTAL || self.locations.len() >= MAX_COUNT {
                return err("a damaged HEIF file: too many pieces of data (iloc)");
            }
            let mut extents = Vec::new();
            for _ in 0..n {
                c.uint(index_size)?;
                let off = c.uint(off_size)?;
                let len = c.uint(len_size)?;
                extents.push((
                    base.checked_add(off)
                        .ok_or("a damaged HEIF file: offsets")?,
                    len,
                ));
            }
            if reference != 0 || method > 1 {
                // In another file, or built from other items: never read.
                self.locations.insert(
                    id,
                    Location {
                        idat: false,
                        extents: Vec::new(),
                    },
                );
                continue;
            }
            self.locations.insert(
                id,
                Location {
                    idat: method == 1,
                    extents,
                },
            );
        }
        Ok(())
    }

    fn references(&mut self, b: &Bx) -> Result<(), String> {
        let mut c = Cur::new(&self.file[b.body.clone()]);
        let (version, _) = c.full()?;
        let mut referred = 0usize;
        for r in boxes(self.file, b.body.start + 4..b.body.end)? {
            let mut c = Cur::new(&self.file[r.body.clone()]);
            let id = |c: &mut Cur| -> Result<u32, String> {
                if version == 0 {
                    Ok(u32::from(c.u16()?))
                } else {
                    c.u32()
                }
            };
            let from = id(&mut c)?;
            let n = c.u16()?;
            referred += usize::from(n);
            if referred > MAX_TOTAL {
                return err("a damaged HEIF file: too many references");
            }
            let mut to = Vec::new();
            for _ in 0..n {
                to.push(id(&mut c)?);
            }
            self.refs.push((r.kind, from, to));
            if self.refs.len() > MAX_COUNT {
                return err("a damaged HEIF file: too many references");
            }
        }
        Ok(())
    }

    fn item_properties(&mut self, b: &Bx) -> Result<(), String> {
        let inner = boxes(self.file, b.body.clone())?;
        if let Some(ipco) = find(&inner, b"ipco") {
            self.properties = boxes(self.file, ipco.body.clone())?;
        }
        let mut associated = 0usize;
        for ipma in inner.iter().filter(|b| &b.kind == b"ipma") {
            let mut c = Cur::new(&self.file[ipma.body.clone()]);
            let (version, flags) = c.full()?;
            let n = c.u32()?;
            for _ in 0..n {
                let id = if version < 1 {
                    u32::from(c.u16()?)
                } else {
                    c.u32()?
                };
                let k = c.u8()?;
                associated += usize::from(k);
                if associated > MAX_TOTAL {
                    return err("a damaged HEIF file: too many property associations");
                }
                let list = self.assoc.entry(id).or_default();
                for _ in 0..k {
                    let (essential, index) = if flags & 1 == 1 {
                        let v = c.u16()?;
                        (v & 0x8000 != 0, usize::from(v & 0x7FFF))
                    } else {
                        let v = c.u8()?;
                        (v & 0x80 != 0, usize::from(v & 0x7F))
                    };
                    // Index 0: no property.
                    if index > 0 {
                        list.push(Assoc { index, essential });
                    }
                }
                if self.assoc.len() > MAX_COUNT {
                    return err("a damaged HEIF file: too many associations");
                }
            }
        }
        Ok(())
    }

    /// The properties of item `id`, in the order they are associated.
    fn props(&self, id: u32) -> Result<Vec<&Bx>, String> {
        let mut out = Vec::new();
        for a in self.assoc.get(&id).map(Vec::as_slice).unwrap_or_default() {
            let p = self
                .properties
                .get(a.index - 1)
                .ok_or("a damaged HEIF file: a property that is not there")?;
            if a.essential && !KNOWN.contains(&&p.kind) {
                return err(format!(
                    "unsupported: an essential property '{}' of the picture",
                    String::from_utf8_lossy(&p.kind)
                ));
            }
            out.push(p);
        }
        Ok(out)
    }

    fn prop(&self, id: u32, kind: &[u8; 4]) -> Result<Option<&'a [u8]>, String> {
        Ok(self
            .props(id)?
            .into_iter()
            .find(|p| &p.kind == kind)
            .map(|p| &self.file[p.body.clone()]))
    }

    fn item(&self, id: u32) -> Result<&Item, String> {
        let item = self
            .items
            .get(&id)
            .ok_or_else(|| format!("a damaged HEIF file: item {id} is not listed"))?;
        if item.protected {
            return err("unsupported: a protected (encrypted) picture");
        }
        Ok(item)
    }

    /// The items `from` refers to by `kind`.
    fn refs_from(&self, kind: &[u8; 4], from: u32) -> Vec<u32> {
        self.refs
            .iter()
            .filter(|(k, f, _)| k == kind && *f == from)
            .flat_map(|(_, _, to)| to.iter().copied())
            .collect()
    }

    /// The pieces of the file that hold item `id`'s data.
    fn pieces(&self, id: u32) -> Result<Vec<Range<usize>>, String> {
        let loc = self
            .locations
            .get(&id)
            .ok_or_else(|| format!("a damaged HEIF file: item {id} has no data"))?;
        if loc.extents.is_empty() {
            return err("unsupported: picture data in another file or built from other items");
        }
        let (base, end) = match (&loc.idat, &self.idat) {
            (false, _) => (0, self.file.len()),
            (true, Some(r)) => (r.start, r.end),
            (true, None) => return err("a damaged HEIF file: no idat box"),
        };
        let mut out = Vec::new();
        for &(off, len) in &loc.extents {
            let start = usize::try_from(off)
                .ok()
                .and_then(|o| base.checked_add(o))
                .filter(|&s| s <= end)
                .ok_or("a damaged HEIF file: data outside the file")?;
            // Length 0: to the end.
            let stop = if len == 0 {
                end
            } else {
                usize::try_from(len)
                    .ok()
                    .and_then(|l| start.checked_add(l))
                    .filter(|&e| e <= end)
                    .ok_or("a damaged HEIF file: data outside the file")?
            };
            out.push(start..stop);
        }
        Ok(out)
    }

    fn data(&self, id: u32) -> Result<Vec<u8>, String> {
        let mut v = Vec::new();
        for r in self.pieces(id)? {
            if v.len() + r.len() > 1 << 16 {
                return err("a damaged HEIF file: derived picture data too large");
            }
            v.extend_from_slice(&self.file[r]);
        }
        Ok(v)
    }

    fn ispe(&self, id: u32) -> Result<(u32, u32), String> {
        let b = self
            .prop(id, b"ispe")?
            .ok_or("a damaged HEIF file: a picture without its size (ispe)")?;
        let mut c = Cur::new(b);
        c.full()?;
        let (w, h) = (c.u32()?, c.u32()?);
        check_side(w, h)?;
        Ok((w, h))
    }
}

fn check_side(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return err(format!("a picture of {w}x{h} pixels"));
    }
    Ok(())
}

/// A transformation of a picture, in the order the file states them.
enum Step {
    /// `clap`: width, height, horizontal and vertical offsets of the centre (fractions).
    Crop([(i64, i64); 4]),
    Turn(Orientation),
}

fn steps(m: &Meta, id: u32) -> Result<Vec<Step>, String> {
    let mut out = Vec::new();
    for p in m.props(id)? {
        let mut c = Cur::new(&m.file[p.body.clone()]);
        match &p.kind {
            b"irot" => out.push(Step::Turn(Orientation::anticlockwise(c.u8()? & 3))),
            b"imir" => out.push(Step::Turn(Orientation::mirror(c.u8()? & 1 == 1))),
            b"clap" => {
                let mut f = [(0i64, 1i64); 4];
                for (i, v) in f.iter_mut().enumerate() {
                    let n = c.u32()?;
                    let d = i64::from(c.u32()?);
                    // Widths are unsigned, offsets signed.
                    let n = if i < 2 {
                        i64::from(n)
                    } else {
                        i64::from(n as i32)
                    };
                    if d <= 0 {
                        return err("a damaged HEIF file: a crop (clap) divided by zero");
                    }
                    *v = (n, d);
                }
                out.push(Step::Crop(f));
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The first column and the width that a `clap` keeps of `full` columns: its width `w` and the
/// offset `off` of its centre from the picture's, as fractions (numerator, denominator). As
/// libheif rounds: left = floor(centre - (w - 1) / 2), right = floor(centre + (w - 1) / 2).
fn clap_edge((wn, wd): (i64, i64), (on, od): (i64, i64), full: u32) -> Option<(u32, u32)> {
    let (wn, wd, on, od) = (
        i128::from(wn),
        i128::from(wd),
        i128::from(on),
        i128::from(od),
    );
    // Everything times 2 * wd * od.
    let d = 2 * wd * od;
    let centre = 2 * on * wd + (i128::from(full) - 1) * wd * od;
    let half = (wn - wd) * od;
    let left = (centre - half).div_euclid(d);
    let right = (centre + half).div_euclid(d);
    (left >= 0 && right >= left && right < i128::from(full))
        .then(|| (left as u32, (right - left + 1) as u32))
}

/// Applies `steps` to a picture shown so far as `crop` turned by `orientation`.
fn transform(
    steps: &[Step],
    crop: &mut (u32, u32, u32, u32),
    orientation: &mut Orientation,
) -> Result<(), String> {
    for s in steps {
        match s {
            Step::Turn(o) => *orientation = orientation.then(*o),
            Step::Crop([w, h, x, y]) => {
                let (sw, sh) = orientation.seen((crop.2, crop.3));
                let outside = "a damaged HEIF file: a crop (clap) outside the picture";
                let (cx, cw) = clap_edge(*w, *x, sw).ok_or(outside)?;
                let (cy, ch) = clap_edge(*h, *y, sh).ok_or(outside)?;
                let (rx, ry, rw, rh) = orientation.stored_rect((crop.2, crop.3), (cx, cy, cw, ch));
                *crop = (crop.0 + rx, crop.1 + ry, rw, rh);
            }
        }
    }
    Ok(())
}

/// True when item `id`, of `size`, is shown as decoded (no transformations, or ones that change
/// nothing, such as `irot` 0, which Apple writes on alpha).
fn untouched(m: &Meta, id: u32, size: (u32, u32)) -> Result<bool, String> {
    let mut crop = (0, 0, size.0, size.1);
    let mut orientation = Orientation::UPRIGHT;
    transform(&steps(m, id)?, &mut crop, &mut orientation)?;
    Ok(crop == (0, 0, size.0, size.1) && orientation == Orientation::UPRIGHT)
}

/// Reads the picture of a HEIF or AVIF file held in `file`.
pub fn parse(file: &[u8]) -> Result<Heif, String> {
    let m = Meta::parse(file)?;
    // The item that is shown, through derived ones that only pass a picture on.
    let mut chain = vec![m.primary];
    let mut id = m.primary;
    loop {
        let kind = m.item(id)?.kind;
        match &kind {
            b"iden" | b"tmap" => {
                let next = *m
                    .refs_from(b"dimg", id)
                    .first()
                    .ok_or("a damaged HEIF file: a derived picture without its source")?;
                if chain.contains(&next) || chain.len() > 8 {
                    return err("a damaged HEIF file: pictures derived in a loop");
                }
                chain.push(next);
                id = next;
            }
            _ => break,
        }
    }
    let picture = coded(&m, id)?;
    let (w, h) = (picture.width, picture.height);
    // Transformations: those of the coded or grid picture first, then of each derived one.
    let mut crop = (0, 0, w, h);
    let mut orientation = Orientation::UPRIGHT;
    for &item in chain.iter().rev() {
        transform(&steps(&m, item)?, &mut crop, &mut orientation)?;
    }
    // Colour: of the picture shown, else of the coded picture, else of its first tile.
    let mut looked = chain.clone();
    if let Some(&first) = m.refs_from(b"dimg", id).first() {
        looked.push(first);
    }
    let mut icc = None;
    let mut nclx = None;
    let mut peak = None;
    for &item in &looked {
        for p in m.props(item)? {
            let body = &m.file[p.body.clone()];
            match &p.kind {
                b"colr" if body.len() >= 4 => match &body[..4] {
                    b"prof" | b"rICC" if icc.is_none() => {
                        icc = Some(p.body.start + 4..p.body.end);
                    }
                    b"nclx" if nclx.is_none() && body.len() >= 11 => {
                        let mut c = Cur::new(&body[4..]);
                        nclx = Some(Nclx {
                            primaries: c.u16()?,
                            transfer: c.u16()?,
                            matrix: c.u16()?,
                            full_range: c.u8()? & 0x80 != 0,
                        });
                    }
                    _ => {}
                },
                b"clli" if peak.is_none() => {
                    let v = Cur::new(body).u16()?;
                    if v > 0 {
                        peak = Some(f64::from(v));
                    }
                }
                _ => {}
            }
        }
    }
    // Alpha: an auxiliary picture of the primary (or the coded one) of type alpha.
    let mut alpha = None;
    for (kind, from, to) in &m.refs {
        if kind != b"auxl" || !to.iter().any(|t| chain.contains(t)) {
            continue;
        }
        let Some(aux) = m.prop(*from, b"auxC")? else {
            continue;
        };
        let mut c = Cur::new(aux);
        c.full()?;
        let name: Vec<u8> = c.rest().iter().copied().take_while(|&b| b != 0).collect();
        if name != b"urn:mpeg:hevc:2015:auxid:1"
            && name != b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"
        {
            continue;
        }
        let a = coded(&m, *from)?;
        if !untouched(&m, *from, (a.width, a.height))? {
            return err("unsupported: an alpha picture turned or cropped by itself");
        }
        if (a.width, a.height) != (w, h) {
            return err(format!(
                "unsupported: alpha of {}x{} for a picture of {w}x{h}",
                a.width, a.height
            ));
        }
        alpha = Some(a);
        break;
    }
    let premultiplied = alpha.is_some()
        && m.refs
            .iter()
            .any(|(k, f, _)| k == b"prem" && chain.contains(f));
    Ok(Heif {
        picture,
        alpha,
        premultiplied,
        crop,
        orientation,
        icc,
        nclx,
        peak,
    })
}

/// A coded picture or a grid of them.
fn coded(m: &Meta, id: u32) -> Result<Coded, String> {
    let kind = m.item(id)?.kind;
    match &kind {
        b"hvc1" | b"av01" => {
            let (w, h) = m.ispe(id)?;
            let (codec, config, coding) = configuration(m, id)?;
            if coding.size.is_some_and(|s| s != (w, h)) {
                return err("a damaged HEIF file: a picture whose size is not its ispe");
            }
            Ok(Coded {
                codec,
                width: w,
                height: h,
                columns: 1,
                rows: 1,
                tile_width: w,
                tile_height: h,
                tiles: vec![m.pieces(id)?],
                config,
                coding,
            })
        }
        b"grid" => {
            let data = m.data(id)?;
            let mut c = Cur::new(&data);
            c.u8()?;
            let flags = c.u8()?;
            let rows = u32::from(c.u8()?) + 1;
            let columns = u32::from(c.u8()?) + 1;
            let (w, h) = if flags & 1 == 1 {
                (c.u32()?, c.u32()?)
            } else {
                (u32::from(c.u16()?), u32::from(c.u16()?))
            };
            check_side(w, h)?;
            let tiles = m.refs_from(b"dimg", id);
            if tiles.len() != (rows * columns) as usize {
                return err(format!(
                    "a damaged HEIF file: a grid of {columns}x{rows} with {} tiles",
                    tiles.len()
                ));
            }
            let first = tiles[0];
            let (tw, th) = m.ispe(first)?;
            let (codec, config, coding) = configuration(m, first)?;
            if coding.size.is_some_and(|s| s != (tw, th)) {
                return err("a damaged HEIF file: a tile whose size is not its ispe");
            }
            if u64::from(tw) * u64::from(columns) < u64::from(w)
                || u64::from(th) * u64::from(rows) < u64::from(h)
            {
                return err("a damaged HEIF file: tiles that do not cover the grid");
            }
            if let Some((hx, hy)) = coding.chroma
                && ((hx && tw % 2 == 1) || (hy && th % 2 == 1))
            {
                return err("unsupported: tiles of an odd size with halved chroma");
            }
            let mut pieces = Vec::with_capacity(tiles.len());
            for &t in &tiles {
                let k = m.item(t)?.kind;
                if k != kind_of(codec) {
                    return err("unsupported: a grid of tiles of different kinds");
                }
                if m.ispe(t)? != (tw, th) {
                    return err("unsupported: a grid of tiles of different sizes");
                }
                if !untouched(m, t, (tw, th))? {
                    return err("unsupported: tiles turned or cropped by themselves");
                }
                if configuration(m, t)?.1 != config {
                    return err("unsupported: tiles coded differently");
                }
                pieces.push(m.pieces(t)?);
            }
            Ok(Coded {
                codec,
                width: w,
                height: h,
                columns,
                rows,
                tile_width: tw,
                tile_height: th,
                tiles: pieces,
                config,
                coding,
            })
        }
        other => err(format!(
            "unsupported: a HEIF picture of kind '{}'",
            String::from_utf8_lossy(other)
        )),
    }
}

fn kind_of(codec: Codec) -> [u8; 4] {
    match codec {
        Codec::Hevc => *b"hvc1",
        Codec::Av1 => *b"av01",
    }
}

/// The decoder configuration of coded item `id`.
fn configuration(m: &Meta, id: u32) -> Result<(Codec, Vec<u8>, Coding), String> {
    let kind = m.item(id)?.kind;
    match &kind {
        b"hvc1" => {
            let b = m
                .prop(id, b"hvcC")?
                .ok_or("a damaged HEIF file: an HEVC picture without its configuration")?;
            let sps = hevc_parameter_sets(b)?
                .into_iter()
                .find(|n| n.first().is_some_and(|h| (h >> 1) & 0x3F == 33))
                .ok_or("a damaged HEIF file: an HEVC configuration without an SPS")?;
            Ok((Codec::Hevc, b.to_vec(), hevc_sps(&sps)?))
        }
        b"av01" => {
            let b = m
                .prop(id, b"av1C")?
                .ok_or("a damaged HEIF file: an AV1 picture without its configuration")?;
            let mut coding = av1_config(b)?;
            // The sequence header: in the configuration, else in the picture's data.
            let data: Vec<u8> = match m.pieces(id) {
                Ok(p) => p
                    .into_iter()
                    .flat_map(|r| m.file[r].iter().copied())
                    .take(4096)
                    .collect(),
                Err(_) => Vec::new(),
            };
            let config = b.get(4..).unwrap_or_default();
            let seq = obus(config)
                .into_iter()
                .find(|o| o.kind == 1)
                .map(|o| &config[o.payload])
                .or_else(|| {
                    obus(&data)
                        .into_iter()
                        .find(|o| o.kind == 1)
                        .map(|o| &data[o.payload])
                });
            if let Some(s) = seq {
                av1_sequence(s, &mut coding)?;
            }
            Ok((Codec::Av1, b.to_vec(), coding))
        }
        other => err(format!(
            "unsupported: a HEIF tile of kind '{}'",
            String::from_utf8_lossy(other)
        )),
    }
}

/// The parameter sets (VPS, SPS, PPS) of an `hvcC`, as NAL units.
fn hevc_parameter_sets(hvcc: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut c = Cur::new(hvcc);
    c.take(22)?;
    let arrays = c.u8()?;
    let mut out = Vec::new();
    for _ in 0..arrays {
        let kind = c.u8()? & 0x3F;
        let n = c.u16()?;
        for _ in 0..n {
            let len = usize::from(c.u16()?);
            let nal = c.take(len)?;
            if (32..=34).contains(&kind) && !nal.is_empty() {
                out.push(nal.to_vec());
            }
        }
    }
    Ok(out)
}

/// Bytes of the length before each NAL unit of an `hvcC`'s pictures.
fn hevc_length_size(hvcc: &[u8]) -> Result<usize, String> {
    let b = *hvcc
        .get(21)
        .ok_or("a damaged HEIF file: a short HEVC configuration")?;
    match (b & 3) + 1 {
        3 => err("a damaged HEIF file: NAL unit lengths of 3 bytes"),
        n => Ok(usize::from(n)),
    }
}

/// Reads bits of an RBSP (emulation prevention removed).
struct Bits {
    b: Vec<u8>,
    p: usize,
}

impl Bits {
    fn rbsp(nal: &[u8]) -> Bits {
        let mut b = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &x in nal {
            if zeros >= 2 && x == 3 {
                zeros = 0;
                continue;
            }
            zeros = if x == 0 { zeros + 1 } else { 0 };
            b.push(x);
        }
        Bits { b, p: 0 }
    }

    fn plain(data: &[u8]) -> Bits {
        Bits {
            b: data.to_vec(),
            p: 0,
        }
    }

    fn bit(&mut self) -> Result<u32, String> {
        let byte = self
            .b
            .get(self.p / 8)
            .ok_or("a damaged coded picture: its header ends early")?;
        let v = (byte >> (7 - self.p % 8)) & 1;
        self.p += 1;
        Ok(u32::from(v))
    }

    fn bits(&mut self, n: u32) -> Result<u32, String> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }

    fn flag(&mut self) -> Result<bool, String> {
        Ok(self.bit()? == 1)
    }

    fn ue(&mut self) -> Result<u32, String> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return err("a damaged coded picture: a number too large");
            }
        }
        Ok(((1u64 << zeros) - 1 + u64::from(self.bits(zeros)?)) as u32)
    }

    fn se(&mut self) -> Result<i32, String> {
        let k = self.ue()?;
        Ok(if k % 2 == 1 {
            k.div_ceil(2) as i32
        } else {
            -((k / 2) as i32)
        })
    }
}

/// What an HEVC SPS says about the pictures (ITU-T H.265 7.3.2.2).
fn hevc_sps(nal: &[u8]) -> Result<Coding, String> {
    let mut b = Bits::rbsp(nal);
    b.bits(16)?; // NAL unit header
    b.bits(4)?;
    let sub_layers = b.bits(3)?;
    b.bit()?;
    // profile_tier_level
    b.bits(96)?;
    let mut present = Vec::new();
    for _ in 0..sub_layers {
        present.push((b.flag()?, b.flag()?));
    }
    if sub_layers > 0 {
        for _ in sub_layers..8 {
            b.bits(2)?;
        }
    }
    for (profile, level) in present {
        if profile {
            b.bits(88)?;
        }
        if level {
            b.bits(8)?;
        }
    }
    b.ue()?;
    let chroma_format = b.ue()?;
    if chroma_format > 3 {
        return err("a damaged HEVC picture: chroma format");
    }
    if chroma_format == 3 && b.flag()? {
        return err("unsupported: HEVC with separate colour planes");
    }
    let width = b.ue()?;
    let height = b.ue()?;
    let (sub_w, sub_h) = match chroma_format {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    let (mut cw, mut ch) = (width, height);
    if b.flag()? {
        let (l, r, t, bo) = (b.ue()?, b.ue()?, b.ue()?, b.ue()?);
        let crop_w = (u64::from(l) + u64::from(r)) * sub_w;
        let crop_h = (u64::from(t) + u64::from(bo)) * sub_h;
        if crop_w >= u64::from(width) || crop_h >= u64::from(height) {
            return err("a damaged HEVC picture: its cropping");
        }
        cw = width - crop_w as u32;
        ch = height - crop_h as u32;
    }
    let luma_bits = b.ue()?.saturating_add(8);
    let chroma_bits = b.ue()?.saturating_add(8);
    if luma_bits > 12 || (chroma_format != 0 && chroma_bits != luma_bits) {
        return err(format!(
            "unsupported: HEVC of {luma_bits} bits (luma) and {chroma_bits} bits (chroma)"
        ));
    }
    let poc_bits = b.ue()?.saturating_add(4);
    if poc_bits > 16 {
        return err("a damaged HEVC picture: its SPS");
    }
    let ordering_all = b.flag()?;
    for _ in (if ordering_all { 0 } else { sub_layers })..=sub_layers {
        b.ue()?;
        b.ue()?;
        b.ue()?;
    }
    for _ in 0..6 {
        b.ue()?;
    }
    if b.flag()? && b.flag()? {
        // scaling_list_data
        for size in 0..4 {
            let mut matrix = 0;
            while matrix < 6 {
                if !b.flag()? {
                    b.ue()?;
                } else {
                    let coefs = 64.min(1 << (4 + (size << 1)));
                    if size > 1 {
                        b.se()?;
                    }
                    for _ in 0..coefs {
                        b.se()?;
                    }
                }
                matrix += if size == 3 { 3 } else { 1 };
            }
        }
    }
    b.bit()?;
    b.bit()?;
    if b.flag()? {
        b.bits(8)?;
        b.ue()?;
        b.ue()?;
        b.bit()?;
    }
    let sets = b.ue()?;
    if sets > 64 {
        return err("a damaged HEVC picture: its SPS");
    }
    let mut deltas: Vec<u32> = Vec::new();
    for i in 0..sets {
        let inter = i != 0 && b.flag()?;
        if inter {
            b.bit()?;
            b.ue()?;
            let previous = *deltas.last().unwrap_or(&0);
            let mut n = 0;
            for _ in 0..=previous {
                let used = b.flag()?;
                if used || b.flag()? {
                    n += 1;
                }
            }
            deltas.push(n);
        } else {
            let (neg, pos) = (b.ue()?, b.ue()?);
            if neg > 16 || pos > 16 {
                return err("a damaged HEVC picture: its SPS");
            }
            for _ in 0..neg + pos {
                b.ue()?;
                b.bit()?;
            }
            deltas.push(neg + pos);
        }
    }
    if b.flag()? {
        let n = b.ue()?;
        if n > 32 {
            return err("a damaged HEVC picture: its SPS");
        }
        for _ in 0..n {
            b.bits(poc_bits)?;
            b.bit()?;
        }
    }
    b.bit()?;
    b.bit()?;
    let mut coding = Coding {
        bits: luma_bits as u8,
        chroma: match chroma_format {
            0 => None,
            1 => Some((true, true)),
            2 => Some((true, false)),
            _ => Some((false, false)),
        },
        size: Some((cw, ch)),
        nclx: None,
        full_range: false,
        chroma_at: None,
    };
    if b.flag()? {
        // vui_parameters
        if b.flag()? && b.bits(8)? == 255 {
            b.bits(32)?;
        }
        if b.flag()? {
            b.bit()?;
        }
        if b.flag()? {
            b.bits(3)?;
            coding.full_range = b.flag()?;
            if b.flag()? {
                let (p, t, m) = (b.bits(8)?, b.bits(8)?, b.bits(8)?);
                coding.nclx = Some(Nclx {
                    primaries: p as u16,
                    transfer: t as u16,
                    matrix: m as u16,
                    full_range: coding.full_range,
                });
            }
        }
        if b.flag()? {
            coding.chroma_at = Some(Siting::of_type(b.ue()?));
            b.ue()?;
        }
    }
    check_side(cw, ch)?;
    Ok(coding)
}

/// What an `av1C` says.
fn av1_config(b: &[u8]) -> Result<Coding, String> {
    let mut c = Cur::new(b);
    if c.u8()? != 0x81 {
        return err("unsupported: an AV1 configuration of another version");
    }
    let profile = c.u8()? >> 5;
    let f = c.u8()?;
    let (high, twelve, mono) = (f & 0x40 != 0, f & 0x20 != 0, f & 0x10 != 0);
    let (sx, sy) = (f & 0x08 != 0, f & 0x04 != 0);
    let bits = match (profile, high, twelve) {
        (2, true, true) => 12,
        (_, true, _) => 10,
        _ => 8,
    };
    Ok(Coding {
        bits,
        chroma: (!mono).then_some((sx, sy)),
        size: None,
        nclx: None,
        full_range: false,
        chroma_at: av1_position(f & 3),
    })
}

/// AV1's chroma sample position: vertical (1), colocated (2), unknown.
fn av1_position(p: u8) -> Option<Siting> {
    match p {
        1 => Some(Siting::LEFT),
        2 => Some(Siting::TOP_LEFT),
        _ => None,
    }
}

/// Reads `uvlc()` of AV1.
fn uvlc(b: &mut Bits) -> Result<u32, String> {
    let mut zeros = 0;
    while b.bit()? == 0 {
        zeros += 1;
        if zeros >= 32 {
            return Ok(u32::MAX);
        }
    }
    Ok(((1u64 << zeros) - 1 + u64::from(b.bits(zeros)?)) as u32)
}

/// The colour of an AV1 sequence header (AV1 5.5): range, description, sub-sampling.
fn av1_sequence(obu: &[u8], coding: &mut Coding) -> Result<(), String> {
    let mut b = Bits::plain(obu);
    let profile = b.bits(3)?;
    b.bit()?;
    let reduced = b.flag()?;
    if reduced {
        b.bits(5)?;
    } else {
        let timing = b.flag()?;
        let mut decoder_model = false;
        let mut delay_len = 0;
        if timing {
            b.bits(32)?;
            b.bits(32)?;
            if b.flag()? {
                uvlc(&mut b)?;
            }
            decoder_model = b.flag()?;
            if decoder_model {
                delay_len = b.bits(5)? + 1;
                b.bits(32)?;
                b.bits(10)?;
            }
        }
        let initial_delay = b.flag()?;
        let points = b.bits(5)? + 1;
        for _ in 0..points {
            b.bits(12)?;
            if b.bits(5)? > 7 {
                b.bit()?;
            }
            if decoder_model && b.flag()? {
                b.bits(delay_len)?;
                b.bits(delay_len)?;
                b.bit()?;
            }
            if initial_delay && b.flag()? {
                b.bits(4)?;
            }
        }
    }
    let wbits = b.bits(4)? + 1;
    let hbits = b.bits(4)? + 1;
    b.bits(wbits)?;
    b.bits(hbits)?;
    if !reduced && b.flag()? {
        b.bits(7)?;
    }
    b.bits(3)?;
    if !reduced {
        b.bits(4)?;
        let order_hint = b.flag()?;
        if order_hint {
            b.bits(2)?;
        }
        let force = if b.flag()? { 2 } else { b.bits(1)? };
        if force > 0 && !b.flag()? {
            b.bit()?;
        }
        if order_hint {
            b.bits(3)?;
        }
    }
    b.bits(3)?;
    // color_config
    let high = b.flag()?;
    let bits = if profile == 2 && high {
        if b.flag()? { 12 } else { 10 }
    } else if high {
        10
    } else {
        8
    };
    let mono = profile != 1 && b.flag()?;
    let (mut p, mut t, mut m) = (2, 2, 2);
    if b.flag()? {
        p = b.bits(8)?;
        t = b.bits(8)?;
        m = b.bits(8)?;
    }
    let full;
    let mut chroma = None;
    if mono {
        full = b.flag()?;
    } else if p == 1 && t == 13 && m == 0 {
        full = true;
        chroma = Some((false, false));
    } else {
        full = b.flag()?;
        let (sx, sy) = match profile {
            0 => (true, true),
            1 => (false, false),
            _ if bits == 12 => {
                let sx = b.flag()?;
                (sx, sx && b.flag()?)
            }
            _ => (true, false),
        };
        if sx && sy {
            coding.chroma_at = av1_position(b.bits(2)? as u8);
        }
        chroma = Some((sx, sy));
    }
    coding.bits = bits;
    coding.chroma = chroma;
    coding.full_range = full;
    coding.nclx = Some(Nclx {
        primaries: p as u16,
        transfer: t as u16,
        matrix: m as u16,
        full_range: full,
    });
    Ok(())
}

/// An OBU of AV1 data: its type, where it lies whole and where its payload lies.
struct Obu {
    kind: u8,
    whole: Range<usize>,
    payload: Range<usize>,
}

/// The OBUs of AV1 data, up to the first damaged one.
fn obus(data: &[u8]) -> Vec<Obu> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() && out.len() < MAX_COUNT {
        let h = data[at];
        if h & 0x80 != 0 {
            break;
        }
        let mut p = at + 1 + usize::from(h & 4 != 0);
        let len = if h & 2 != 0 {
            let mut v: u64 = 0;
            let mut done = false;
            for i in 0..8 {
                let Some(&byte) = data.get(p) else {
                    break;
                };
                p += 1;
                v |= u64::from(byte & 0x7F) << (7 * i);
                if byte & 0x80 == 0 {
                    done = true;
                    break;
                }
            }
            if !done {
                break;
            }
            v
        } else {
            data.len().saturating_sub(p) as u64
        };
        let Some(end) = usize::try_from(len)
            .ok()
            .and_then(|l| p.checked_add(l))
            .filter(|&e| e <= data.len())
        else {
            break;
        };
        out.push(Obu {
            kind: (h >> 3) & 15,
            whole: at..end,
            payload: p..end,
        });
        at = end;
    }
    out
}

/// The stream of a coded picture's tiles that FFmpeg's decoder reads, and the format to read it
/// as (`-f`). HEVC: Annex B, the parameter sets first, each tile's picture (its intra slices,
/// nothing else) followed by an end of sequence, so each comes out on its own and in order. AV1:
/// IVF, one frame per tile, each with the sequence header.
pub fn stream(file: &[u8], c: &Coded) -> Result<(Vec<u8>, &'static str), String> {
    let bytes = tile_bytes(file.len(), c)?;
    // Room for the tiles and what is added to them: start codes, headers, ends of sequence.
    let room = bytes
        .saturating_add(bytes / 4)
        .saturating_add(
            c.config
                .len()
                .saturating_add(64)
                .saturating_mul(c.tiles.len()),
        )
        .saturating_add(64);
    let mut out = Vec::new();
    out.try_reserve(room)
        .map_err(|_| format!("no memory for {bytes} bytes of coded tiles"))?;
    match c.codec {
        Codec::Hevc => annex_b(file, c, out).map(|s| (s, "hevc")),
        Codec::Av1 => ivf(file, c, out).map(|s| (s, "ivf")),
    }
}

/// Bytes of tiles that repeat others' at most (a writer that stores equal tiles once).
const MAX_REPEATED: u64 = 256 << 20;

/// The bytes the tiles of `c` take, when they take no more than a file of `len` bytes can hold.
///
/// A tile's pieces are distinct parts of the file, so they take at most its length. Tiles keep
/// their own data, and then take the file's bytes once; but a writer may store equal tiles once
/// and point each at that copy, and then each repetition takes at most what a tile's samples
/// take uncompressed, the most a coded picture takes in practice (HEVC and AV1 bound it near
/// there). So the tiles take at most the file's length and, for what repeats, the smaller of
/// their samples' size and 256 MiB (equal tiles are flat ones, a few bytes each); more is the
/// same bytes used over and over to make a stream far larger than the file.
fn tile_bytes(len: usize, c: &Coded) -> Result<usize, String> {
    let len = len as u64;
    let px = u64::from(c.tile_width) * u64::from(c.tile_height);
    let chroma = match c.coding.chroma {
        None => 0,
        Some((true, true)) => px / 2,
        Some((false, false)) => 2 * px,
        Some(_) => px,
    };
    let samples = (px + chroma) * if c.coding.bits > 8 { 2 } else { 1 };
    let repeated = samples
        .saturating_mul(c.tiles.len() as u64)
        .min(MAX_REPEATED);
    let most = len.saturating_add(repeated);
    let mut total = 0u64;
    for (i, pieces) in c.tiles.iter().enumerate() {
        let n: u64 = pieces.iter().map(|r| r.len() as u64).sum();
        if n > len {
            return err(format!(
                "a damaged HEIF file: tile {i} takes {n} bytes of a file of {len}"
            ));
        }
        total += n;
        if total > most {
            return err(format!(
                "a damaged HEIF file: its tiles take more than {most} bytes, more than the file \
                 and their samples hold"
            ));
        }
    }
    usize::try_from(total).map_err(|_| "a picture too large for memory".to_string())
}

fn tile_data(file: &[u8], pieces: &[Range<usize>]) -> Vec<u8> {
    let mut v = Vec::new();
    for r in pieces {
        v.extend_from_slice(&file[r.clone()]);
    }
    v
}

fn annex_b(file: &[u8], c: &Coded, mut out: Vec<u8>) -> Result<Vec<u8>, String> {
    const START: [u8; 4] = [0, 0, 0, 1];
    for nal in hevc_parameter_sets(&c.config)? {
        out.extend_from_slice(&START);
        out.extend_from_slice(&nal);
    }
    let size = hevc_length_size(&c.config)?;
    for (i, pieces) in c.tiles.iter().enumerate() {
        let data = tile_data(file, pieces);
        let mut at = 0;
        let mut pictures = 0;
        let mut slices = 0;
        while at < data.len() {
            let len = data
                .get(at..at + size)
                .ok_or_else(|| format!("a damaged HEIF file: tile {i} ends early"))?
                .iter()
                .fold(0usize, |v, &b| (v << 8) | usize::from(b));
            at += size;
            let nal = at
                .checked_add(len)
                .and_then(|e| data.get(at..e))
                .ok_or_else(|| format!("a damaged HEIF file: tile {i} ends early"))?;
            at += len;
            let (Some(&h0), Some(&h1), Some(&first)) = (nal.first(), nal.get(1), nal.get(2)) else {
                continue;
            };
            let kind = (h0 >> 1) & 0x3F;
            let layer = ((h0 & 1) << 5) | (h1 >> 3);
            if h0 & 0x80 != 0 || layer != 0 || kind > 31 {
                continue;
            }
            if !(16..=21).contains(&kind) {
                return err(format!(
                    "unsupported: tile {i} is not an intra picture (NAL type {kind})"
                ));
            }
            if first & 0x80 != 0 {
                pictures += 1;
            } else if slices == 0 {
                return err(format!("a damaged HEIF file: tile {i} starts in a picture"));
            }
            slices += 1;
            out.extend_from_slice(&START);
            out.extend_from_slice(nal);
        }
        if pictures != 1 {
            return err(format!(
                "a damaged HEIF file: tile {i} holds {pictures} pictures"
            ));
        }
        // End of sequence: the decoder gives this picture out before the next starts.
        out.extend_from_slice(&START);
        out.extend_from_slice(&[0x48, 0x01]);
    }
    Ok(out)
}

fn ivf(file: &[u8], c: &Coded, mut out: Vec<u8>) -> Result<Vec<u8>, String> {
    let config = c.config.get(4..).unwrap_or_default();
    let header = obus(config)
        .into_iter()
        .find(|o| o.kind == 1)
        .map(|o| &config[o.whole]);
    out.extend_from_slice(b"DKIF");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"AV01");
    out.extend_from_slice(&(c.tile_width.min(65_535) as u16).to_le_bytes());
    out.extend_from_slice(&(c.tile_height.min(65_535) as u16).to_le_bytes());
    out.extend_from_slice(&25u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(c.tiles.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for (i, pieces) in c.tiles.iter().enumerate() {
        let data = tile_data(file, pieces);
        let list = obus(&data);
        if !list.iter().any(|o| matches!(o.kind, 3 | 6)) {
            return err(format!("a damaged AVIF file: tile {i} holds no picture"));
        }
        // A temporal delimiter, the sequence header when the tile has none, then the tile's
        // OBUs as stored but their own delimiters.
        let mut frame = vec![0x12, 0x00];
        if !list.iter().any(|o| o.kind == 1) {
            frame.extend_from_slice(header.ok_or("a damaged AVIF file: no sequence header")?);
        }
        for o in list.iter().filter(|o| o.kind != 2) {
            frame.extend_from_slice(&data[o.whole.clone()]);
        }
        out.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        out.extend_from_slice(&(i as u64).to_le_bytes());
        out.extend_from_slice(&frame);
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
