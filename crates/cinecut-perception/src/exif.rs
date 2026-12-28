//! TIFF structures: the image file directories (IFDs) of TIFF files and of EXIF data (JPEG
//! `APP1`, PNG `eXIf`, WebP `EXIF`), read for what pictures need: the orientation, the colour
//! space a camera states, and the first page of a TIFF file.
//!
//! The data is untrusted: every offset and count is checked against the bytes there are, loops
//! are bounded, and nothing is allocated by a number read from the data.

/// Entries read from one directory, at most (real ones have a few dozen).
const MAX_ENTRIES: usize = 1024;

/// Bytes of one tag's value read through [`Tiff::read`], at most (a colour profile).
pub const MAX_VALUE: usize = 16 << 20;

/// How a picture is stored relative to how it is seen: EXIF orientation 1 to 8, as a
/// transposition followed by mirrorings.
///
/// The picture seen, `(u, v)` of size `(W', H')`, shows the stored picture of size `(W, H)` at
/// `(x, y)`: with `swap`, `(a, b) = (v, u)`, else `(u, v)`; then `x = W-1-a` when `flip_x`, else
/// `a`, and `y = H-1-b` when `flip_y`, else `b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Orientation {
    pub swap: bool,
    pub flip_x: bool,
    pub flip_y: bool,
}

impl Orientation {
    pub const UPRIGHT: Orientation = Orientation {
        swap: false,
        flip_x: false,
        flip_y: false,
    };

    /// EXIF orientation `n` (1 to 8; other values are upright, as readers treat them).
    pub fn exif(n: u16) -> Orientation {
        let (swap, flip_x, flip_y) = match n {
            2 => (false, true, false),
            3 => (false, true, true),
            4 => (false, false, true),
            5 => (true, false, false),
            6 => (true, false, true),
            7 => (true, true, true),
            8 => (true, true, false),
            _ => (false, false, false),
        };
        Orientation {
            swap,
            flip_x,
            flip_y,
        }
    }

    /// The EXIF number of this orientation.
    pub fn number(self) -> u16 {
        (1..=8).find(|&n| Orientation::exif(n) == self).unwrap_or(1)
    }

    /// Turned `quarters` times a quarter turn anticlockwise (HEIF `irot`).
    pub fn anticlockwise(quarters: u8) -> Orientation {
        Orientation::exif(match quarters % 4 {
            1 => 8,
            2 => 3,
            3 => 6,
            _ => 1,
        })
    }

    /// Mirrored: top and bottom exchanged (HEIF `imir` 0), or left and right (`imir` 1).
    pub fn mirror(left_right: bool) -> Orientation {
        Orientation::exif(if left_right { 2 } else { 4 })
    }

    /// As a matrix on centred coordinates: stored = M * seen.
    fn matrix(self) -> [[i8; 2]; 2] {
        let (sx, sy) = (
            if self.flip_x { -1 } else { 1 },
            if self.flip_y { -1 } else { 1 },
        );
        if self.swap {
            [[0, sx], [sy, 0]]
        } else {
            [[sx, 0], [0, sy]]
        }
    }

    fn of_matrix(m: [[i8; 2]; 2]) -> Orientation {
        if m[0][1] == 0 {
            Orientation {
                swap: false,
                flip_x: m[0][0] < 0,
                flip_y: m[1][1] < 0,
            }
        } else {
            Orientation {
                swap: true,
                flip_x: m[0][1] < 0,
                flip_y: m[1][0] < 0,
            }
        }
    }

    /// This orientation, then `next` applied to what it shows.
    pub fn then(self, next: Orientation) -> Orientation {
        let (a, b) = (self.matrix(), next.matrix());
        let mut m = [[0i8; 2]; 2];
        for (i, row) in m.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = a[i][0] * b[0][j] + a[i][1] * b[1][j];
            }
        }
        Orientation::of_matrix(m)
    }

    /// The size seen of a stored picture of `size`.
    pub fn seen(self, (w, h): (u32, u32)) -> (u32, u32) {
        if self.swap { (h, w) } else { (w, h) }
    }

    /// The stored rectangle `(x, y, w, h)` that shows the seen rectangle `r` of a picture whose
    /// stored size is `size`.
    pub fn stored_rect(self, size: (u32, u32), r: (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
        let (w, h) = size;
        let (a, b, aw, bh) = if self.swap {
            (r.1, r.0, r.3, r.2)
        } else {
            (r.0, r.1, r.2, r.3)
        };
        let x = if self.flip_x { w - a - aw } else { a };
        let y = if self.flip_y { h - b - bh } else { b };
        (x, y, aw, bh)
    }
}

/// Byte order and bounds of TIFF data.
#[derive(Debug, Clone, Copy)]
struct Order {
    little: bool,
}

impl Order {
    fn u16(self, b: &[u8], i: usize) -> Option<u16> {
        let v = [*b.get(i)?, *b.get(i.checked_add(1)?)?];
        Some(if self.little {
            u16::from_le_bytes(v)
        } else {
            u16::from_be_bytes(v)
        })
    }

    fn u32(self, b: &[u8], i: usize) -> Option<u32> {
        let s = b.get(i..i.checked_add(4)?)?;
        let v = [s[0], s[1], s[2], s[3]];
        Some(if self.little {
            u32::from_le_bytes(v)
        } else {
            u32::from_be_bytes(v)
        })
    }
}

/// One directory entry: its tag, type, count, and the 4 bytes that hold its value or the offset
/// of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub tag: u16,
    pub kind: u16,
    pub count: u32,
    raw: [u8; 4],
}

/// Bytes of one value of a TIFF type (0 for unknown types).
fn type_size(kind: u16) -> u64 {
    match kind {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 => 8,
        _ => 0,
    }
}

/// TIFF data: whole (EXIF) or read piece by piece (a TIFF file) through `read(offset, len)`.
pub struct Tiff<'r> {
    order: Order,
    read: &'r mut dyn FnMut(u64, usize) -> Option<Vec<u8>>,
}

impl<'r> Tiff<'r> {
    /// Reads the header. Classic TIFF only: BigTIFF (`43`) is refused.
    pub fn open(
        read: &'r mut dyn FnMut(u64, usize) -> Option<Vec<u8>>,
    ) -> Result<Tiff<'r>, String> {
        let head = read(0, 8).ok_or("no TIFF header")?;
        let order = match head.get(..2) {
            Some(b"II") => Order { little: true },
            Some(b"MM") => Order { little: false },
            _ => return Err("no TIFF header".into()),
        };
        match order.u16(&head, 2) {
            Some(42) => Ok(Tiff { order, read }),
            Some(43) => Err("a BigTIFF file, which is not read".into()),
            _ => Err("no TIFF header".into()),
        }
    }

    /// Offset of the first directory.
    pub fn first(&mut self) -> Option<u32> {
        let head = (self.read)(0, 8)?;
        self.order.u32(&head, 4)
    }

    /// The entries of the directory at `offset` and the offset of the next one (0: none).
    pub fn directory(&mut self, offset: u32) -> Option<(Vec<Entry>, u32)> {
        let off = u64::from(offset);
        let n = self.order.u16(&(self.read)(off, 2)?, 0)? as usize;
        if n == 0 || n > MAX_ENTRIES {
            return None;
        }
        let body = (self.read)(off + 2, n * 12 + 4)?;
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            let e = i * 12;
            let raw = body.get(e + 8..e + 12)?;
            entries.push(Entry {
                tag: self.order.u16(&body, e)?,
                kind: self.order.u16(&body, e + 2)?,
                count: self.order.u32(&body, e + 4)?,
                raw: [raw[0], raw[1], raw[2], raw[3]],
            });
        }
        let next = self.order.u32(&body, n * 12).unwrap_or(0);
        Some((entries, next))
    }

    /// The bytes of an entry's value (at most [`MAX_VALUE`]).
    pub fn value(&mut self, e: &Entry) -> Option<Vec<u8>> {
        let len = type_size(e.kind).checked_mul(u64::from(e.count))?;
        if len == 0 || len > MAX_VALUE as u64 {
            return None;
        }
        if len <= 4 {
            return Some(e.raw[..len as usize].to_vec());
        }
        let at = if self.order.little {
            u32::from_le_bytes(e.raw)
        } else {
            u32::from_be_bytes(e.raw)
        };
        (self.read)(u64::from(at), len as usize)
    }

    /// The first number of a SHORT or LONG entry.
    pub fn number(&self, e: &Entry) -> Option<u32> {
        match (e.kind, e.count) {
            (_, 0) => None,
            (3, _) => self.order.u16(&e.raw, 0).map(u32::from),
            (4, 1) => self.order.u32(&e.raw, 0),
            _ => None,
        }
    }

    /// All numbers of a SHORT or LONG entry (at most `max`).
    pub fn numbers(&mut self, e: &Entry, max: usize) -> Option<Vec<u32>> {
        if e.count as usize > max {
            return None;
        }
        let v = self.value(e)?;
        let order = self.order;
        match e.kind {
            3 => (0..e.count as usize)
                .map(|i| order.u16(&v, 2 * i).map(u32::from))
                .collect(),
            4 => (0..e.count as usize)
                .map(|i| order.u32(&v, 4 * i))
                .collect(),
            _ => None,
        }
    }
}

/// Strips the `Exif\0\0` that JPEG (and some WebP writers) put before the TIFF header.
fn tiff_part(exif: &[u8]) -> &[u8] {
    exif.strip_prefix(b"Exif\0\0").unwrap_or(exif)
}

/// Runs `f` on EXIF data held whole in memory.
fn with_exif<T>(exif: &[u8], f: impl FnOnce(&mut Tiff) -> Option<T>) -> Option<T> {
    let data = tiff_part(exif);
    let mut read = |at: u64, len: usize| -> Option<Vec<u8>> {
        let at = usize::try_from(at).ok()?;
        data.get(at..at.checked_add(len)?).map(<[u8]>::to_vec)
    };
    let mut tiff = Tiff::open(&mut read).ok()?;
    f(&mut tiff)
}

/// The orientation that EXIF data (from its TIFF header, or `Exif\0\0` and then it) states in
/// its first directory; `None` when it states none or something other than 1 to 8.
pub fn orientation(exif: &[u8]) -> Option<u16> {
    with_exif(exif, |t| {
        let first = t.first()?;
        let (entries, _) = t.directory(first)?;
        let e = entries.iter().find(|e| e.tag == 0x0112)?;
        t.number(e)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| (1..=8).contains(n))
    })
}

/// The colour space a camera states in EXIF when it embeds no profile (DCF): Adobe RGB when
/// `ColorSpace` is "uncalibrated" and the interoperability index is `R03`.
pub fn adobe_rgb(exif: &[u8]) -> bool {
    with_exif(exif, |t| {
        let first = t.first()?;
        let (entries, _) = t.directory(first)?;
        let sub = entries.iter().find(|e| e.tag == 0x8769)?;
        let at = t.number(sub)?;
        let (sub, _) = t.directory(at)?;
        let space = sub.iter().find(|e| e.tag == 0xA001)?;
        if t.number(space)? != 0xFFFF {
            return Some(false);
        }
        let interop = sub.iter().find(|e| e.tag == 0xA005)?;
        let at = t.number(interop)?;
        let (interop, _) = t.directory(at)?;
        let index = interop.iter().find(|e| e.tag == 0x0001)?;
        Some(t.value(index)?.starts_with(b"R03"))
    })
    .unwrap_or(false)
}

/// What the first page of a TIFF file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub bits: u32,
    /// 0 white is zero, 1 black is zero, 2 RGB, 3 palette, 5 CMYK, 6 YCbCr, 8 CIELab...
    pub photometric: u32,
    /// An extra sample is alpha (associated or not).
    pub alpha: bool,
    /// That alpha is associated: the colour is premultiplied by it.
    pub associated: bool,
    pub orientation: u16,
    /// The embedded colour profile (tag 34675).
    pub icc: Option<Vec<u8>>,
    /// More pages follow.
    pub more: bool,
}

/// The first page of a TIFF file read through `read(offset, len)`.
pub fn tiff_page(read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>) -> Result<Page, String> {
    let mut t = Tiff::open(read)?;
    let bad = || "a damaged TIFF file".to_string();
    let first = t.first().ok_or_else(bad)?;
    let (entries, next) = t.directory(first).ok_or_else(bad)?;
    let find = |tag: u16| entries.iter().find(|e| e.tag == tag).copied();
    let num = |t: &Tiff, tag: u16| find(tag).and_then(|e| t.number(&e));
    let width = num(&t, 256).ok_or_else(bad)?;
    let height = num(&t, 257).ok_or_else(bad)?;
    let samples = num(&t, 277).unwrap_or(1);
    let bits = match find(258) {
        Some(e) => t
            .numbers(&e, 64)
            .and_then(|v| v.first().copied())
            .ok_or_else(bad)?,
        None => 1,
    };
    let photometric = num(&t, 262).unwrap_or(0);
    let extra = match find(338) {
        Some(e) => t.numbers(&e, 64).unwrap_or_default(),
        None => Vec::new(),
    };
    let orientation = num(&t, 274)
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| (1..=8).contains(n))
        .unwrap_or(1);
    let icc = find(34675).and_then(|e| t.value(&e));
    Ok(Page {
        width,
        height,
        samples,
        bits,
        photometric,
        alpha: extra.iter().any(|&k| k == 1 || k == 2),
        associated: extra.first() == Some(&1),
        orientation,
        icc,
        more: next != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TIFF header and one directory of `entries` (tag, type, count, value), little-endian.
    fn tiff(entries: &[(u16, u16, u32, u32)], next: u32) -> Vec<u8> {
        let mut b = b"II*\0\x08\0\0\0".to_vec();
        b.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for &(tag, kind, count, value) in entries {
            b.extend_from_slice(&tag.to_le_bytes());
            b.extend_from_slice(&kind.to_le_bytes());
            b.extend_from_slice(&count.to_le_bytes());
            b.extend_from_slice(&value.to_le_bytes());
        }
        b.extend_from_slice(&next.to_le_bytes());
        b
    }

    #[test]
    fn orientation_in_both_byte_orders_and_with_the_jpeg_prefix() {
        let le = tiff(&[(0x0112, 3, 1, 6)], 0);
        assert_eq!(orientation(&le), Some(6));
        let mut jpeg = b"Exif\0\0".to_vec();
        jpeg.extend_from_slice(&le);
        assert_eq!(orientation(&jpeg), Some(6));
        let mut be = b"MM\0*\0\0\0\x08\0\x01".to_vec();
        be.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 8, 0, 0, 0, 0, 0, 0]);
        assert_eq!(orientation(&be), Some(8));
        assert_eq!(orientation(&tiff(&[(0x0112, 3, 1, 9)], 0)), None);
        assert_eq!(orientation(b"XX"), None);
        assert_eq!(orientation(&tiff(&[(0x0100, 3, 1, 6)], 0)), None);
    }

    #[test]
    fn hostile_directories_end_without_panic() {
        let good = tiff(&[(0x0112, 3, 1, 3), (0x8769, 4, 1, 8)], 0);
        for cut in 0..good.len() {
            let _ = orientation(&good[..cut]);
            let _ = adobe_rgb(&good[..cut]);
        }
        for i in 0..good.len() {
            for v in [0u8, 1, 0x7F, 0xFF] {
                let mut b = good.clone();
                b[i] = v;
                let _ = orientation(&b);
                // The sub-directory points at the first one: a loop must not hang.
                let _ = adobe_rgb(&b);
            }
        }
        // A count of entries far beyond the data.
        let mut huge = good.clone();
        huge[8] = 0xFF;
        huge[9] = 0xFF;
        assert_eq!(orientation(&huge), None);
    }

    #[test]
    fn adobe_rgb_of_cameras() {
        // IFD0 at 8 with the EXIF pointer to 26; EXIF IFD with ColorSpace 0xFFFF and the
        // interoperability pointer to 44; that IFD with index "R03".
        let mut b = tiff(&[(0x8769, 4, 1, 26)], 0);
        assert_eq!(b.len(), 26);
        b.extend_from_slice(&2u16.to_le_bytes());
        for (tag, kind, count, value) in [(0xA001u16, 3u16, 1u32, 0xFFFFu32), (0xA005, 4, 1, 56)] {
            b.extend_from_slice(&tag.to_le_bytes());
            b.extend_from_slice(&kind.to_le_bytes());
            b.extend_from_slice(&count.to_le_bytes());
            b.extend_from_slice(&value.to_le_bytes());
        }
        b.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(b.len(), 56);
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&4u32.to_le_bytes());
        b.extend_from_slice(b"R03\0");
        b.extend_from_slice(&0u32.to_le_bytes());
        assert!(adobe_rgb(&b));
        let at = b.windows(3).position(|w| w == b"R03").unwrap();
        b[at..at + 3].copy_from_slice(b"R98");
        assert!(!adobe_rgb(&b));
    }

    #[test]
    fn orientations_compose_as_turns_do() {
        let o = Orientation::exif;
        // A quarter turn anticlockwise then top-bottom mirrored is the transposition (EXIF 5),
        // as Apple writes orientation 5 into `irot` 1 and `imir` 0.
        assert_eq!(
            Orientation::anticlockwise(1).then(Orientation::mirror(false)),
            o(5)
        );
        assert_eq!(o(6).then(o(6)), o(3));
        assert_eq!(o(6).then(o(8)), o(1));
        assert_eq!(o(2).then(o(2)), o(1));
        assert_eq!(o(3).then(o(2)), o(4));
        for n in 1..=8 {
            assert_eq!(o(n).number(), n);
            assert_eq!(o(n).then(o(1)), o(n));
        }
        assert_eq!(o(6).seen((4, 3)), (3, 4));
    }

    /// Every orientation shows the stored pixels where its definition says.
    #[test]
    fn stored_rectangles_follow_the_orientation() {
        let size = (5u32, 3u32);
        for n in 1..=8 {
            let d = Orientation::exif(n);
            let (sw, sh) = d.seen(size);
            for v in 0..sh {
                for u in 0..sw {
                    let (x, y, w, h) = d.stored_rect(size, (u, v, 1, 1));
                    assert_eq!((w, h), (1, 1));
                    let (a, b) = if d.swap { (v, u) } else { (u, v) };
                    let ex = if d.flip_x { size.0 - 1 - a } else { a };
                    let ey = if d.flip_y { size.1 - 1 - b } else { b };
                    assert_eq!((x, y), (ex, ey), "orientation {n} at {u},{v}");
                }
            }
        }
    }

    #[test]
    fn first_page_of_a_tiff() {
        let b = tiff(
            &[
                (256, 3, 1, 640),
                (257, 4, 1, 480),
                (258, 3, 1, 16),
                (262, 3, 1, 2),
                (274, 3, 1, 8),
                (277, 3, 1, 4),
                (338, 3, 1, 2),
            ],
            1234,
        );
        let mut read = |at: u64, len: usize| -> Option<Vec<u8>> {
            let at = usize::try_from(at).ok()?;
            b.get(at..at + len).map(<[u8]>::to_vec)
        };
        let p = tiff_page(&mut read).unwrap();
        assert_eq!((p.width, p.height, p.bits, p.samples), (640, 480, 16, 4));
        assert_eq!((p.photometric, p.orientation), (2, 8));
        assert!(p.alpha && p.more && p.icc.is_none());
        let mut big = |at: u64, len: usize| -> Option<Vec<u8>> {
            let d = b"II+\0\x08\0\0\0";
            d.get(at as usize..at as usize + len).map(<[u8]>::to_vec)
        };
        assert!(tiff_page(&mut big).unwrap_err().contains("BigTIFF"));
    }
}
