//! The colours of the frames `watch` shows: a source's values, converted by the BT.709 matrix and
//! rounded, at its own size and scaled down, of 8 and 10 bits. Films were always exact; these
//! frames were up to 3 levels too dark in greys and 8 off in colours until 0.10.0.

use cinecut_media::{Backend, CancelToken, decode};
use cinecut_model::plan::SourcePicture;
use cinecut_model::time::Time;
use std::process::Command;

const W: usize = 640;
const H: usize = 360;
/// The side of a patch: wide enough that its middle holds one colour at a quarter of the size.
const SIDE: usize = 40;

/// Limited-range Y'CbCr of patch `i`: greys from black to white, then colours all over the range.
fn patch(i: usize) -> [u8; 3] {
    const GREYS: usize = 24;
    if i < GREYS {
        return [(16 + 219 * i / (GREYS - 1)) as u8, 128, 128];
    }
    let k = i - GREYS;
    let y = 50 + (k * 37) % 150;
    [
        y as u8,
        (98 + (k * 23) % 61) as u8,
        (98 + (k * 41) % 61) as u8,
    ]
}

/// The RGB of limited-range BT.709 values, unrounded.
fn rgb([y, cb, cr]: [u8; 3]) -> [f64; 3] {
    let y = (f64::from(y) - 16.0) / 219.0;
    let b = y + (f64::from(cb) - 128.0) / 224.0 * 1.8556;
    let r = y + (f64::from(cr) - 128.0) / 224.0 * 1.5748;
    let g = (y - 0.2126 * r - 0.0722 * b) / 0.7152;
    [r, g, b].map(|v| (v * 255.0).clamp(0.0, 255.0))
}

#[test]
fn frames_have_the_colours_of_their_source() {
    let b = match Backend::detect() {
        Ok(b) => b,
        Err(e) if std::env::var_os("CINECUT_REQUIRE_FFMPEG").is_some() => {
            panic!("CINECUT_REQUIRE_FFMPEG is set but FFmpeg is not usable: {e}")
        }
        Err(e) => {
            eprintln!("SKIPPED: {e} (set CINECUT_REQUIRE_FFMPEG=1 to fail instead)");
            return;
        }
    };
    let dir = std::env::temp_dir().join(format!("cinecut-colors-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a folder");
    let of = |x: usize, y: usize| patch(y / SIDE * (W / SIDE) + x / SIDE);
    let mut raw: Vec<u8> = Vec::with_capacity(W * H * 3 / 2);
    raw.extend((0..W * H).map(|i| of(i % W, i / W)[0]));
    for c in 1..3 {
        raw.extend((0..W * H / 4).map(|i| of(i % (W / 2) * 2, i / (W / 2) * 2)[c]));
    }
    let yuv = dir.join("patches.yuv");
    std::fs::write(&yuv, raw).expect("the patches");
    for (bits, pix) in [(8, "yuv420p"), (10, "yuv420p10le")] {
        let file = dir.join(format!("{bits}.mkv"));
        // Tagged before anything can convert it, so that the values stay as written.
        let out = Command::new(&b.ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-y", "-f", "rawvideo"])
            .args(["-pix_fmt", "yuv420p", "-s", &format!("{W}x{H}"), "-i"])
            .arg(&yuv)
            .arg("-vf")
            .arg(format!("setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709,format={pix}"))
            .args(["-c:v", "ffv1"])
            .arg(&file)
            .output()
            .expect("ffmpeg runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let look = decode::Look::of(&b, &SourcePicture::default());
        for (w, h) in [(W, H), (W / 2, H / 2), (W / 4, H / 4)] {
            let img = decode::extract_source_frames(
                &b,
                &file,
                (None, None),
                &[Time::ZERO],
                w as u32,
                h as u32,
                &look,
                &CancelToken::new(),
            )
            .remove(0)
            .expect("the frame");
            let side = SIDE * w / W;
            for i in 0..(W / SIDE) * (H / SIDE) {
                let (x, y) = (i % (W / SIDE), i / (W / SIDE));
                let mid = |v: usize| (v * side + side / 2) as u32;
                let got = img.get(mid(x), mid(y));
                let want = rgb(patch(i));
                for c in 0..3 {
                    let off = f64::from(got[c]) - want[c];
                    assert!(
                        off.abs() <= 1.0,
                        "{bits} bits at {w}x{h}, patch {i} {:?}: {got:?} for {want:.1?}",
                        patch(i)
                    );
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
