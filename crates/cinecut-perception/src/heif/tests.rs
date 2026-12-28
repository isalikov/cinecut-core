use super::*;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// Parameter sets of tiles of 512x512 as Apple writes them (8 bits, 4:2:0, full range, BT.601).
const VPS: &str = "40010c01ffff037000000300b0000003000003005a7024";
const SPS: &str = "420101037000000300b0000003000003005aa0040200805887b91655370202060080";
const PPS: &str = "4401c06172c8445364";
/// The same of 10 bits.
const SPS10: &str = "420101022000000300b00000030000030078a0040200804d8817b91655370202060080";

fn hvcc(sps: &str) -> Vec<u8> {
    let mut b = hex("010370000000b000000000005af000fcfdf8f800000b");
    b.push(3);
    for (kind, nal) in [(32u8, VPS), (33, sps), (34, PPS)] {
        let nal = hex(nal);
        b.push(0x80 | kind);
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        b.extend_from_slice(&nal);
    }
    b
}

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    b.extend_from_slice(kind);
    b.extend_from_slice(body);
    b
}

fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = (u32::from(version) << 24 | flags).to_be_bytes().to_vec();
    b.extend_from_slice(body);
    bx(kind, &b)
}

fn ispe(w: u32, h: u32) -> Vec<u8> {
    let mut b = w.to_be_bytes().to_vec();
    b.extend_from_slice(&h.to_be_bytes());
    full(b"ispe", 0, 0, &b)
}

fn nclx(p: u16, t: u16, m: u16, full_range: bool) -> Vec<u8> {
    let mut b = b"nclx".to_vec();
    for v in [p, t, m] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.push(if full_range { 0x80 } else { 0 });
    bx(b"colr", &b)
}

fn clap(w: (u32, u32), h: (u32, u32), x: (i32, u32), y: (i32, u32)) -> Vec<u8> {
    let mut b = Vec::new();
    for v in [w.0, w.1, h.0, h.1, x.0 as u32, x.1, y.0 as u32, y.1] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    bx(b"clap", &b)
}

/// One intra slice (IDR) of a tile, its first byte marked first in the picture.
fn slice(tag: u8) -> Vec<u8> {
    let mut nal = vec![0x26, 0x01, 0x80 | tag, tag, 0x55];
    let mut b = (nal.len() as u32).to_be_bytes().to_vec();
    b.append(&mut nal);
    b
}

/// What a file holds, written as Apple and libheif write it.
struct Spec {
    items: Vec<(u32, [u8; 4])>,
    primary: u32,
    /// Properties (boxes), 1-based in associations.
    props: Vec<Vec<u8>>,
    assoc: Vec<(u32, Vec<(u8, bool)>)>,
    refs: Vec<([u8; 4], u32, Vec<u32>)>,
    /// Item data: in `mdat` (false) or `idat` (true).
    data: Vec<(u32, Vec<u8>, bool)>,
    /// Items whose data are the data of other items, in that order (shared or repeated).
    links: Vec<(u32, Vec<u32>)>,
}

fn grid_data(cols: u8, rows: u8, w: u16, h: u16) -> Vec<u8> {
    let mut b = vec![0, 0, rows - 1, cols - 1];
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b
}

fn write(s: &Spec) -> Vec<u8> {
    let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
    let meta_of = |mdat_start: u32| -> Vec<u8> {
        let mut inner = full(b"hdlr", 0, 0, b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0");
        inner.extend(full(b"pitm", 0, 0, &(s.primary as u16).to_be_bytes()));
        let mut iinf = (s.items.len() as u16).to_be_bytes().to_vec();
        for (id, kind) in &s.items {
            let mut e = (*id as u16).to_be_bytes().to_vec();
            e.extend_from_slice(&0u16.to_be_bytes());
            e.extend_from_slice(kind);
            e.push(0);
            iinf.extend(full(b"infe", 2, 0, &e));
        }
        inner.extend(full(b"iinf", 0, 0, &iinf));
        if !s.refs.is_empty() {
            let mut iref = Vec::new();
            for (kind, from, to) in &s.refs {
                let mut r = (*from as u16).to_be_bytes().to_vec();
                r.extend_from_slice(&(to.len() as u16).to_be_bytes());
                for t in to {
                    r.extend_from_slice(&(*t as u16).to_be_bytes());
                }
                iref.extend(bx(kind, &r));
            }
            inner.extend(full(b"iref", 0, 0, &iref));
        }
        let ipco = bx(b"ipco", &s.props.concat());
        let mut ipma = (s.assoc.len() as u32).to_be_bytes().to_vec();
        for (id, list) in &s.assoc {
            ipma.extend_from_slice(&(*id as u16).to_be_bytes());
            ipma.push(list.len() as u8);
            for (i, e) in list {
                ipma.push(i | if *e { 0x80 } else { 0 });
            }
        }
        let mut iprp = ipco;
        iprp.extend(full(b"ipma", 0, 0, &ipma));
        inner.extend(bx(b"iprp", &iprp));
        let idat: Vec<u8> = s
            .data
            .iter()
            .filter(|d| d.2)
            .flat_map(|d| d.1.clone())
            .collect();
        if !idat.is_empty() {
            inner.extend(bx(b"idat", &idat));
        }
        let mut iloc = vec![0x44, 0x00];
        iloc.extend_from_slice(&((s.data.len() + s.links.len()) as u16).to_be_bytes());
        let (mut in_mdat, mut in_idat) = (0u32, 0u32);
        let mut at = HashMap::new();
        for (id, d, is_idat) in &s.data {
            let off = if *is_idat {
                in_idat += d.len() as u32;
                in_idat - d.len() as u32
            } else {
                in_mdat += d.len() as u32;
                mdat_start + in_mdat - d.len() as u32
            };
            at.insert(*id, (off, d.len() as u32, *is_idat));
        }
        let entries = s.data.iter().map(|d| (d.0, vec![d.0]));
        for (id, from) in entries.chain(s.links.iter().cloned()) {
            iloc.extend_from_slice(&(id as u16).to_be_bytes());
            iloc.extend_from_slice(&u16::from(at[&from[0]].2).to_be_bytes());
            iloc.extend_from_slice(&0u16.to_be_bytes());
            iloc.extend_from_slice(&(from.len() as u16).to_be_bytes());
            for f in from {
                iloc.extend_from_slice(&at[&f].0.to_be_bytes());
                iloc.extend_from_slice(&at[&f].1.to_be_bytes());
            }
        }
        inner.extend(full(b"iloc", 1, 0, &iloc));
        full(b"meta", 0, 0, &inner)
    };
    let size = ftyp.len() + meta_of(0).len() + 8;
    let mut f = ftyp;
    f.extend(meta_of(size as u32));
    let mdat: Vec<u8> = s
        .data
        .iter()
        .filter(|d| !d.2)
        .flat_map(|d| d.1.clone())
        .collect();
    f.extend(bx(b"mdat", &mdat));
    f
}

/// A grid of `cols` x `rows` tiles of 512 showing `w` x `h`, with `extra` properties on the
/// grid (indices from 5 on).
fn grid(cols: u8, rows: u8, w: u16, h: u16, extra: Vec<Vec<u8>>) -> Spec {
    let n = u32::from(cols) * u32::from(rows);
    let grid_id = n + 1;
    let mut props = vec![
        bx(b"hvcC", &hvcc(SPS)),
        ispe(512, 512),
        ispe(w.into(), h.into()),
        nclx(2, 2, 6, true),
    ];
    let extra_ids: Vec<(u8, bool)> = (0..extra.len()).map(|i| (5 + i as u8, true)).collect();
    props.extend(extra);
    let mut items: Vec<(u32, [u8; 4])> = (1..=n).map(|i| (i, *b"hvc1")).collect();
    items.push((grid_id, *b"grid"));
    let mut assoc: Vec<(u32, Vec<(u8, bool)>)> =
        (1..=n).map(|i| (i, vec![(1, true), (2, false)])).collect();
    let mut g = vec![(3, false), (4, false)];
    g.extend(extra_ids);
    assoc.push((grid_id, g));
    let mut data: Vec<(u32, Vec<u8>, bool)> = (1..=n).map(|i| (i, slice(i as u8), false)).collect();
    data.push((grid_id, grid_data(cols, rows, w, h), true));
    Spec {
        items,
        primary: grid_id,
        props,
        assoc,
        refs: vec![(*b"dimg", grid_id, (1..=n).collect())],
        data,
        links: vec![],
    }
}

#[test]
fn the_sps_of_apple_tiles() {
    let c = hevc_sps(&hex(SPS)).unwrap();
    assert_eq!(c.size, Some((512, 512)));
    assert_eq!(
        (c.bits, c.chroma, c.full_range),
        (8, Some((true, true)), true)
    );
    assert_eq!(
        c.nclx,
        Some(Nclx {
            primaries: 2,
            transfer: 2,
            matrix: 6,
            full_range: true
        })
    );
    // No chroma location: as macOS reads 8 bits.
    assert_eq!((c.chroma_at, c.siting()), (None, Siting::TOP_LEFT));
    let c = hevc_sps(&hex(SPS10)).unwrap();
    assert_eq!((c.bits, c.size), (10, Some((512, 512))));
    assert_eq!(c.siting(), Siting::CENTER);
}

#[test]
fn a_grid_turned_and_cropped() {
    let mut s = grid(4, 3, 1600, 1200, vec![]);
    let file = write(&s);
    let h = parse(&file).unwrap();
    assert_eq!((h.picture.columns, h.picture.rows), (4, 3));
    assert_eq!((h.picture.width, h.picture.height), (1600, 1200));
    assert_eq!(h.picture.tiles.len(), 12);
    assert_eq!(h.crop, (0, 0, 1600, 1200));
    assert_eq!(h.orientation, Orientation::UPRIGHT);
    assert_eq!(h.nclx.map(|n| n.matrix), Some(6));
    assert!(h.alpha.is_none() && h.icc.is_none());
    // Tiles in raster order: their data as written.
    for (i, t) in h.picture.tiles.iter().enumerate() {
        assert_eq!(&file[t[0].clone()], &slice(i as u8 + 1)[..]);
    }
    // irot 3 (a quarter clockwise, as Apple writes EXIF 6), then a clap.
    s = grid(
        4,
        3,
        1600,
        1200,
        vec![
            bx(b"irot", &[3]),
            clap((1000, 1), (700, 1), (0, 1), (-100, 1)),
        ],
    );
    let h = parse(&write(&s)).unwrap();
    assert_eq!(h.orientation, Orientation::exif(6));
    // Upright 1200x1600; the clap keeps 1000 x 700 around (599.5 + 0, 799.5 - 100).
    assert_eq!(h.size(), (1000, 700));
    // Seen x 100..1100, y 350..1050: stored x = seen y, stored y = 1199 - seen x.
    assert_eq!(h.crop, (350, 100, 700, 1000));
}

#[test]
fn the_stream_for_the_decoder() {
    let file = write(&grid(2, 1, 1000, 500, vec![]));
    let h = parse(&file).unwrap();
    let (s, format) = stream(&file, &h.picture).unwrap();
    assert_eq!(format, "hevc");
    let mut want = Vec::new();
    for nal in [VPS, SPS, PPS] {
        want.extend_from_slice(&[0, 0, 0, 1]);
        want.extend(hex(nal));
    }
    for t in 1..=2u8 {
        want.extend_from_slice(&[0, 0, 0, 1, 0x26, 0x01, 0x80 | t, t, 0x55]);
        want.extend_from_slice(&[0, 0, 0, 1, 0x48, 0x01]);
    }
    assert_eq!(s, want);
}

#[test]
fn tiles_that_are_not_one_intra_picture_are_refused() {
    let mut s = grid(2, 1, 1000, 500, vec![]);
    // A P slice (TRAIL_R).
    s.data[0].1 = vec![0, 0, 0, 4, 0x02, 0x01, 0x80, 0x11];
    let file = write(&s);
    let e = stream(&file, &parse(&file).unwrap().picture).unwrap_err();
    assert!(e.contains("not an intra picture"), "{e}");
    // Two pictures in one tile.
    let mut s = grid(2, 1, 1000, 500, vec![]);
    s.data[0].1 = [slice(1), slice(2)].concat();
    let file = write(&s);
    let e = stream(&file, &parse(&file).unwrap().picture).unwrap_err();
    assert!(e.contains("holds 2 pictures"), "{e}");
    // Parameter sets and SEI in a tile are left out, other layers too.
    let mut s = grid(2, 1, 1000, 500, vec![]);
    let mut extra = vec![0, 0, 0, 3, 0x4E, 0x01, 0x05];
    extra.extend([0, 0, 0, 3, 0x42, 0x01, 0x01]);
    extra.extend([0, 0, 0, 3, 0x26, 0x09, 0x80]);
    extra.extend(slice(1));
    s.data[0].1 = extra;
    let file = write(&s);
    let (st, _) = stream(&file, &parse(&file).unwrap().picture).unwrap();
    assert_eq!(
        st.windows(2).filter(|w| *w == [0x42, 0x01]).count(),
        1,
        "only the SPS of hvcC"
    );
    assert!(!st.windows(3).any(|w| w == [0x26, 0x09, 0x80]));
}

#[test]
fn what_is_refused() {
    // A grid of 2x2 that lists 3 tiles.
    let mut s = grid(2, 2, 1000, 1000, vec![]);
    s.refs[0].2.pop();
    assert!(parse(&write(&s)).unwrap_err().contains("with 3 tiles"));
    // Tiles too small for the grid.
    let s = grid(2, 1, 1100, 500, vec![]);
    assert!(parse(&write(&s)).unwrap_err().contains("do not cover"));
    // An essential property not known here.
    let s = grid(2, 1, 1000, 500, vec![bx(b"zzzz", &[1])]);
    assert!(
        parse(&write(&s))
            .unwrap_err()
            .contains("essential property 'zzzz'")
    );
    // The same, not essential: left out.
    let mut s = grid(2, 1, 1000, 500, vec![bx(b"zzzz", &[1])]);
    s.assoc.last_mut().unwrap().1.last_mut().unwrap().1 = false;
    assert!(parse(&write(&s)).is_ok());
    // A crop outside the picture.
    let s = grid(
        2,
        1,
        1000,
        500,
        vec![clap((800, 1), (500, 1), (200, 1), (0, 1))],
    );
    assert!(parse(&write(&s)).unwrap_err().contains("clap"));
    // Another kind of picture.
    let mut s = grid(2, 1, 1000, 500, vec![]);
    s.items.last_mut().unwrap().1 = *b"jpeg";
    assert!(parse(&write(&s)).unwrap_err().contains("kind 'jpeg'"));
    // Tiles turned by themselves.
    let mut s = grid(2, 1, 1000, 500, vec![bx(b"irot", &[1])]);
    s.assoc[0].1.push((5, true));
    assert!(parse(&write(&s)).unwrap_err().contains("tiles turned"));
    // No primary item.
    let mut s = grid(2, 1, 1000, 500, vec![]);
    s.primary = 99;
    assert!(parse(&write(&s)).unwrap_err().contains("item 99"));
    assert!(parse(b"not a file").is_err());
}

#[test]
fn alpha_and_derived_pictures() {
    // Grid 3 (tiles 1, 2), alpha 4 (a single picture) of type alpha, and an iden 5 shown.
    let mut s = grid(2, 1, 1000, 500, vec![]);
    s.items.push((4, *b"hvc1"));
    s.items.push((5, *b"iden"));
    s.props.push(ispe(1000, 500));
    s.props
        .push(full(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:1\0"));
    s.props.push(bx(b"irot", &[2]));
    s.assoc.push((4, vec![(1, true), (5, false), (6, true)]));
    s.assoc.push((5, vec![(7, true)]));
    s.refs.push((*b"auxl", 4, vec![3]));
    s.refs.push((*b"dimg", 5, vec![3]));
    s.refs.push((*b"prem", 3, vec![4]));
    s.data.push((4, slice(9), false));
    s.primary = 5;
    // The alpha picture is 1000x500 but its hvcC says 512x512: refused as damaged.
    assert!(parse(&write(&s)).unwrap_err().contains("not its ispe"));
    s.props[4] = ispe(512, 512);
    let e = parse(&write(&s)).unwrap_err();
    assert!(e.contains("alpha of 512x512"), "{e}");
    // Alpha as a grid like the colour.
    s.items[3].1 = *b"grid";
    s.items.extend([(6, *b"hvc1"), (7, *b"hvc1")]);
    s.assoc.extend([
        (6, vec![(1, true), (2, false)]),
        (7, vec![(1, true), (2, false)]),
    ]);
    s.assoc[3].1 = vec![(3, false), (6, true)];
    s.refs.push((*b"dimg", 4, vec![6, 7]));
    s.data[3] = (4, grid_data(2, 1, 1000, 500), true);
    s.data.extend([(6, slice(6), false), (7, slice(7), false)]);
    let h = parse(&write(&s)).unwrap();
    let a = h.alpha.unwrap();
    assert_eq!((a.width, a.height, a.tiles.len()), (1000, 500, 2));
    assert!(h.premultiplied);
    assert_eq!(h.orientation, Orientation::exif(3), "iden's turn");
    // Depth is not alpha.
    s.props[5] = full(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:2\0");
    assert!(parse(&write(&s)).unwrap().alpha.is_none());
}

#[test]
fn clap_rounds_as_libheif() {
    // 7 columns of 10 kept around the centre: 1.5..8.5 -> 1..=7.
    assert_eq!(clap_edge((7, 1), (0, 1), 10), Some((1, 7)));
    // An odd width around an even centre: 4.5 -> 1.5 .. 7.5 -> 1..=7.
    assert_eq!(clap_edge((7, 1), (0, 1), 10), Some((1, 7)));
    // Half a pixel to the left: 1..=7 becomes 1..=7 floored from 1.0 .. 7.0.
    assert_eq!(clap_edge((7, 1), (-1, 2), 10), Some((1, 7)));
    assert_eq!(clap_edge((10, 1), (0, 1), 10), Some((0, 10)));
    assert_eq!(clap_edge((11, 1), (0, 1), 10), None);
    assert_eq!(clap_edge((4, 1), (3, 1), 10), Some((6, 4)));
    assert_eq!(clap_edge((4, 1), (4, 1), 10), None);
    // Huge numbers do not overflow.
    assert_eq!(
        clap_edge((u32::MAX as i64, 1), (i32::MIN as i64, 1), 10),
        None
    );
}

#[test]
fn av1_configuration_and_sequence() {
    let mut c = av1_config(&hex("81080c00")).unwrap();
    assert_eq!((c.bits, c.chroma), (8, Some((true, true))));
    // The sequence header of an AVIF that FFmpeg wrote (limited range, unspecified colours).
    av1_sequence(&hex("020000429558fe578d5f3008"), &mut c).unwrap();
    assert_eq!(
        (c.bits, c.chroma, c.full_range),
        (8, Some((true, true)), false)
    );
    assert_eq!(
        c.nclx.map(|n| (n.primaries, n.transfer, n.matrix)),
        Some((2, 2, 2))
    );
}

#[test]
fn an_av1_picture_as_ivf() {
    let seq = hex("0a0c020000429558fe578d5f3008");
    let frame = [0x32, 0x03, 1, 2, 3];
    let mut s = Spec {
        items: vec![(1, *b"av01")],
        primary: 1,
        props: vec![bx(b"av1C", &hex("81080c00")), ispe(64, 48)],
        assoc: vec![(1, vec![(1, true), (2, false)])],
        refs: vec![],
        data: vec![(1, [&[0x12, 0x00][..], &seq, &frame].concat(), false)],
        links: vec![],
    };
    let file = write(&s);
    let h = parse(&file).unwrap();
    assert_eq!(h.picture.codec, Codec::Av1);
    assert!(!h.picture.coding.full_range);
    let (st, format) = stream(&file, &h.picture).unwrap();
    assert_eq!(format, "ivf");
    assert_eq!(&st[..4], b"DKIF");
    // One frame: a delimiter, then the item's OBUs without its own delimiter.
    let body = [&[0x12, 0x00][..], &seq, &frame].concat();
    assert_eq!(
        u32::from_le_bytes(st[32..36].try_into().unwrap()) as usize,
        body.len()
    );
    assert_eq!(&st[44..], &body[..]);
    // Without a sequence header anywhere: refused.
    s.data[0].1 = frame.to_vec();
    let file = write(&s);
    let h = parse(&file).unwrap();
    assert!(
        stream(&file, &h.picture)
            .unwrap_err()
            .contains("sequence header")
    );
}

/// Every cut and every changed byte of a file ends in a picture or an error, never a panic or a
/// hang, and a stream is never larger than the file.
#[test]
fn hostile_files() {
    let mut s = grid(
        2,
        2,
        1000,
        1000,
        vec![bx(b"irot", &[1]), clap((900, 1), (800, 3), (1, 2), (-3, 1))],
    );
    s.items.push((6, *b"hvc1"));
    s.props
        .push(full(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:1\0"));
    s.assoc.push((6, vec![(1, true), (2, false), (7, true)]));
    s.refs.push((*b"auxl", 6, vec![5]));
    s.data.push((6, slice(6), false));
    let good = write(&s);
    let check = |b: &[u8]| {
        if let Ok(h) = parse(b) {
            let _ = h.size();
            for c in std::iter::once(&h.picture).chain(h.alpha.as_ref()) {
                if let Ok((st, _)) = stream(b, c) {
                    assert!(st.len() <= b.len() + 64 * c.tiles.len() + 512);
                }
            }
        }
    };
    let start = std::time::Instant::now();
    for cut in 0..good.len() {
        check(&good[..cut]);
    }
    for i in 0..good.len() {
        for v in [0u8, 1, 2, 0x7F, 0x80, 0xFF] {
            let mut b = good.clone();
            b[i] = v;
            check(&b);
        }
    }
    // Sizes that claim more than there is.
    let mut b = good.clone();
    let at = b.windows(4).position(|w| w == b"iloc").unwrap();
    b[at + 18..at + 22].copy_from_slice(&u32::MAX.to_be_bytes());
    check(&b);
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn data_after_the_last_box_is_left() {
    let file = write(&grid(2, 1, 1000, 500, vec![]));
    let h = parse(&file).unwrap();
    // Rubbish, a box that claims more than there is, and a box of nothing.
    for tail in [
        (0..100).map(|i| (i * 37 % 251) as u8).collect::<Vec<u8>>(),
        [&u32::MAX.to_be_bytes()[..], b"free"].concat(),
        vec![0, 0, 0, 1],
    ] {
        let longer = [&file[..], &tail].concat();
        assert_eq!(parse(&longer).unwrap(), h);
        assert_eq!(stream(&longer, &h.picture), stream(&file, &h.picture));
    }
    // Before the meta box, a damaged box is the file's end: no picture.
    let at = file.windows(4).position(|w| w == b"meta").unwrap() - 4;
    let mut broken = file[..at].to_vec();
    broken.extend_from_slice(&[0, 0, 0, 9, b'f', b'r', b'e', b'e']);
    broken.extend_from_slice(&file[at..]);
    assert!(parse(&broken).is_err());
}

#[test]
fn tiles_take_no_more_bytes_than_the_file_and_their_samples() {
    // Four tiles that share one copy of their data, as a writer may store identical tiles.
    let mut s = grid(2, 2, 1000, 1000, vec![]);
    s.data.truncate(1);
    s.data.push((5, grid_data(2, 2, 1000, 1000), true));
    s.links = vec![(2, vec![1]), (3, vec![1]), (4, vec![1])];
    let file = write(&s);
    let h = parse(&file).unwrap();
    let (st, _) = stream(&file, &h.picture).unwrap();
    assert_eq!(
        st.windows(5)
            .filter(|w| *w == [0x26, 0x01, 0x81, 1, 0x55])
            .count(),
        4
    );

    // The same with a copy larger than the samples of a tile (512x512 at 4:2:0, 393,216
    // bytes) and the file together: refused before anything is copied.
    let big = 600_000;
    let mut nal = vec![0x26, 0x01, 0x81];
    nal.resize(big, 0x55);
    let mut s = grid(2, 2, 1000, 1000, vec![]);
    s.data[0].1 = [&(big as u32).to_be_bytes()[..], &nal].concat();
    s.data.truncate(1);
    s.data.push((5, grid_data(2, 2, 1000, 1000), true));
    s.links = vec![(2, vec![1]), (3, vec![1]), (4, vec![1])];
    let file = write(&s);
    let e = stream(&file, &parse(&file).unwrap().picture).unwrap_err();
    assert!(
        e.contains("more than the file and their samples hold"),
        "{e}"
    );
    // Three tiles share it: within the bounds.
    s.links.pop();
    s.data.push((4, slice(4), false));
    let file = write(&s);
    assert!(stream(&file, &parse(&file).unwrap().picture).is_ok());

    // One tile whose pieces are the same bytes twice: more than the file.
    let mut s = grid(2, 1, 1000, 500, vec![]);
    s.data[0].1 = [&(big as u32).to_be_bytes()[..], &nal].concat();
    s.data[0].0 = 9;
    s.links = vec![(1, vec![9, 9])];
    let file = write(&s);
    let e = stream(&file, &parse(&file).unwrap().picture).unwrap_err();
    assert!(e.contains("tile 0 takes"), "{e}");
}

/// Repeated bytes beyond the file are capped at 256 MiB even when the tiles' samples would take
/// more: 1,024 tiles of 512x512 take 402,653,184 bytes uncompressed.
#[test]
fn repeated_tile_bytes_are_capped() {
    let file = write(&grid(2, 1, 1000, 500, vec![]));
    let mut c = parse(&file).unwrap().picture;
    let len = 1 << 20;
    // 1,024 tiles that point at the same 300,000 bytes: 307,200,000 bytes.
    c.tiles = vec![vec![0..300_000]; 1024];
    let e = tile_bytes(len, &c).unwrap_err();
    assert!(e.contains("more than 269484032 bytes"), "{e}");
    // The same at 200,000 bytes: 204,800,000.
    c.tiles = vec![vec![0..200_000]; 1024];
    assert_eq!(tile_bytes(len, &c), Ok(204_800_000));
}

/// An `iloc` that states pieces of no bytes (fields of size 0) costs nothing to write: many of
/// them are refused, not kept.
#[test]
fn pieces_that_cost_nothing_are_counted() {
    let mut iloc = vec![0x00, 0x00];
    iloc.extend_from_slice(&40u16.to_be_bytes());
    for id in 1..=40u16 {
        // Its id, construction method, data reference, then 65,535 pieces of no bytes.
        iloc.extend_from_slice(&id.to_be_bytes());
        iloc.extend_from_slice(&0u16.to_be_bytes());
        iloc.extend_from_slice(&0u16.to_be_bytes());
        iloc.extend_from_slice(&u16::MAX.to_be_bytes());
    }
    let mut inner = full(b"hdlr", 0, 0, b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0");
    inner.extend(full(b"pitm", 0, 0, &1u16.to_be_bytes()));
    inner.extend(full(b"iloc", 1, 0, &iloc));
    let file = [
        bx(b"ftyp", b"heic\0\0\0\0mif1heic"),
        full(b"meta", 0, 0, &inner),
    ]
    .concat();
    let start = std::time::Instant::now();
    let e = parse(&file).unwrap_err();
    assert!(e.contains("too many pieces"), "{e}");
    assert!(start.elapsed().as_secs() < 2);
}

/// SPS numbers at the largest a field holds (a bit depth of 2^32 - 2 + 8) are an error, not an
/// overflow.
#[test]
fn an_sps_of_huge_numbers() {
    struct W(Vec<bool>);
    impl W {
        fn bits(&mut self, v: u64, n: u32) {
            (0..n).rev().for_each(|i| self.0.push(v >> i & 1 == 1));
        }
        fn ue(&mut self, v: u64) {
            let n = 64 - (v + 1).leading_zeros();
            self.bits(0, n - 1);
            self.bits(v + 1, n);
        }
    }
    let mut w = W(Vec::new());
    w.bits(0x4201, 16);
    // VPS id, no sub-layers, nesting; then profile, tier and level (96 bits).
    w.bits(0, 4 + 3 + 1);
    (0..3).for_each(|_| w.bits(0, 32));
    // SPS id, 4:2:0, 512x512, no cropping, then the bit depths.
    w.ue(0);
    w.ue(1);
    w.ue(512);
    w.ue(512);
    w.bits(0, 1);
    w.ue((1 << 32) - 2);
    w.ue(0);
    w.bits(0, 32);
    let bytes: Vec<u8> =
        w.0.chunks(8)
            .map(|c| c.iter().fold(0, |b, &x| b << 1 | u8::from(x)) << (8 - c.len()))
            .collect();
    let e = hevc_sps(&bytes).unwrap_err();
    assert!(e.contains("bits"), "{e}");
}
