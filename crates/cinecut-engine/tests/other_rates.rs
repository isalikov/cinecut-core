//! Footage at constant rates other than the film's (24 fps MP4 with a 90 kHz time base, 59.94
//! fps Matroska, 25 fps MOV in a 30 fps film), decoded from near the frames a range or a part
//! needs (P13.1): exported ranges, an export in parts and frames watched one by one show the
//! frames of the whole export. V1 with a fade in and a dissolve, a clip under an effect, a clip
//! an effect shows, an overlay with opacity keys and fades.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, Reply, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_perception::Image;
use serde_json::json;
use std::path::Path;
use std::process::Command;

/// 23.5 s: x (24 fps, fades in over 1.5 s), a dissolve at 7.5 s, y (59.94 fps under an effect),
/// z at 15.5 s (24 fps, its effect shows 25 fps `take` in the top half); the overlay (25 fps,
/// half size, lower right) from 2 s to 8 s.
const FILM: &str = r#"project("rates", fps=30, size=(320,180))
a = load("a24.mp4")
b = load("b5994.mkv")
c = load("c25.mov")
effect keep() {
  picture
}
effect over(other) {
  picture
  other | mask("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h / 2}" fill="white"/></svg>""")
}
take = c | trim(2s, 10s)
x = a | trim(3.125s, 11.125s) | fade_in(1.5s)
y = b | trim(1.37s, 9.37s) | keep()
z = a | trim(3.5s, 11.5s) | over(other=take)
timeline(x, dissolve(0.5s), y, z)
pip = place(c | trim(0.4s, 6.4s) | transform(scale=0.5, pos=(0.75, 0.75), opacity=[(0s, 0.6), (2s, 1)]) | fade_in(0.5s) | fade_out(0.5s), at=2s)"#;

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 12 s of 320x180 footage at `rate`: the source frame number in 8 blocks in the top half (as
/// `common` reads it), `color` below, a sine of `hz`.
fn footage(dir: &Path, file: &str, rate: &str, color: &str, hz: u32, extra: &[&str]) {
    let picture = format!(
        "color=c={color}:s=320x180:r={rate}:d=12,format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*8/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))'"
    );
    let sound = format!("sine=f={hz}:sample_rate=48000:d=12");
    let out = dir.join(file);
    let out = out.to_string_lossy();
    let mut args = vec!["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", &sound];
    args.extend([
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "16",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "48",
        "-threads",
        "2",
        "-c:a",
        "aac",
        "-shortest",
    ]);
    args.extend(extra);
    args.push(&out);
    ffmpeg(&args);
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) -> Reply {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r
}

/// Every frame of a 320x180 file, as RGB.
fn frames(file: &Path) -> Vec<Image> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args([
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "320x180", "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    out.stdout
        .as_chunks::<{ 320 * 180 * 3 }>()
        .0
        .iter()
        .map(|px| Image::from_rgb(320, 180, px.to_vec()).unwrap())
        .collect()
}

/// The largest mean difference of a 20x20 block of two frames, from row `top` down. Encoding
/// leaves a few levels; another source frame changes a block of a frame code (40 or 20 pixels
/// wide) entirely.
fn block_diff(a: &Image, b: &Image, top: u32) -> f64 {
    let mut worst: f64 = 0.0;
    for by in (top..180).step_by(20) {
        for bx in (0..320).step_by(20) {
            let mut sum = 0u64;
            let mut n = 0u64;
            for y in by..(by + 20).min(180) {
                for x in bx..bx + 20 {
                    let (p, q) = (a.get(x, y), b.get(x, y));
                    sum += (0..3).map(|i| u64::from(p[i].abs_diff(q[i]))).sum::<u64>();
                    n += 3;
                }
            }
            worst = worst.max(sum as f64 / n as f64);
        }
    }
    worst
}

/// The frame codes a frame shows: V1's (or the clip its effect shows) and the overlay's.
fn codes(img: &Image) -> (u32, u32) {
    let px: Vec<u8> = (90..180)
        .flat_map(|y| (160..320).flat_map(move |x| img.get(x, y)))
        .collect();
    let pip = Image::from_rgb(160, 90, px).unwrap();
    (common::read_framecode(img), common::read_framecode(&pip))
}

/// Panics unless frames `got` are frames `from..` of `whole`; the largest block difference.
fn same(got: &[Image], whole: &[Image], from: usize, what: &str) -> f64 {
    let mut worst: f64 = 0.0;
    for (i, g) in got.iter().enumerate() {
        let w = &whole[from + i];
        let d = block_diff(g, w, 0);
        assert!(
            d < 40.0,
            "{what}: frame {} differs by {d:.1} in a block, codes {:?} against the whole's {:?}",
            from + i,
            codes(g),
            codes(w)
        );
        worst = worst.max(d);
    }
    worst
}

#[test]
fn ranges_parts_and_single_frames_of_other_rates_show_the_whole() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("other-rates");
    footage(
        &dir,
        "a24.mp4",
        "24",
        "red",
        440,
        &["-video_track_timescale", "90000"],
    );
    footage(&dir, "b5994.mkv", "60000/1001", "blue", 880, &[]);
    footage(&dir, "c25.mov", "25", "black", 660, &[]);
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("rates.cinecut")),
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    let r = e.eval(FILM, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    // The film in one piece to compare with; finals otherwise go in kept parts (D74).
    e.set_final_cache_limit(0);
    let whole_reply = export(&mut e, "whole.mp4", None);
    e.set_final_cache_limit(cinecut_engine::FINAL_CACHE_BYTES);
    assert_eq!(whole_reply.data["parts"], json!(1), "{}", whole_reply.data);
    let whole = frames(&dir.join("whole.mp4"));
    assert_eq!(whole.len(), 705);
    // The codes move on as the footage plays: z shows take (25 fps) from its frame 50.
    assert_eq!(codes(&whole[465]).0, 50);
    assert_eq!(codes(&whole[495]).0, 75);
    // The next frame differs by far more than encoding does: its code changed.
    assert!(block_diff(&whole[300], &whole[301], 0) > 100.0);
    let mut worst: f64 = 0.0;
    // Ranges a second or more into their clips: inside x's fade in, under the overlay with its
    // keys, inside the dissolve, inside y, inside z.
    for (k, (from, to)) in [
        (30, ("1s", "1.4s")),
        (150, ("5s", "5.4s")),
        (228, ("7.6s", "8s")),
        (360, ("12s", "12.4s")),
        (570, ("19s", "19.4s")),
    ] {
        let out = format!("range{k}.mp4");
        export(&mut e, &out, Some((from, to)));
        let got = frames(&dir.join(&out));
        assert_eq!(got.len(), 12, "{out}");
        worst = worst.max(same(&got, &whole, k, &out));
    }
    // In parts, each decoding its footage from near its first frame.
    e.set_painted_part_limit(400_000);
    let r = export(&mut e, "parts.mp4", None);
    assert!(r.data["parts"].as_u64().unwrap() >= 2, "{}", r.data);
    worst = worst.max(same(&frames(&dir.join("parts.mp4")), &whole, 0, "parts"));
    e.set_painted_part_limit(u64::MAX);
    // Frames far apart, watched one by one.
    let picks = [100, 400, 690];
    let r = e.watch(
        &WatchReq {
            target: "timeline".into(),
            mode: Some("frames".into()),
            times: Some(picks.iter().map(|k| json!(format!("{k}f"))).collect()),
            size: Some(320),
            format: Some("png".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("rendered 3 single frames"), "{}", r.text);
    for (k, img) in picks.iter().zip(&r.images) {
        let png = dir.join(format!("single_{k}.png"));
        std::fs::write(&png, &img.data).unwrap();
        let single = extract_frame(
            e.backend().unwrap(),
            &png,
            cinecut_model::Time::ZERO,
            320,
            180,
            &c,
        )
        .unwrap();
        // Below the label `watch` puts at the top.
        let d = block_diff(&single, &whole[*k], 40);
        assert!(d < 40.0, "frame {k}: differs by {d:.1} in a block");
        worst = worst.max(d);
    }
    eprintln!("largest difference of a block: {worst:.1}");
    let _ = std::fs::remove_dir_all(&dir);
}
