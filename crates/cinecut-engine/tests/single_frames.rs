//! A frame watched on its own is the frame the export shows. A sparse sheet over a long
//! timeline renders each frame by itself; such a frame keeps the fades a range cuts into
//! (their whole shape, not a fade squeezed into the range), dissolves, wipes, transitions drawn
//! by an effect, freezes, overlays with fades and keys, titles with fades and burned-in
//! subtitles.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_perception::Image;
use serde_json::json;
use std::path::Path;
use std::process::Command;

// 23.5 s: a (fades in 0..1 s), dissolve 3.5..4, b, reveal 7..7.5, c (holds 9..10 s), wipe
// 11.5..12, d (fades in and out), e, f (fades out 22..23.5); pip 13..16 s, card 2..4 s, cues
// 16..18 s and 20..21 s.
const SCRIPT: &str = r#"project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
effect reveal() {
  from
  to | mask("""<svg viewBox="0 0 {w} {h}"><rect width="{w * p}" height="{h}" fill="white"/></svg>""")
}
a = red | trim(0s, 4s) | fade_in(1s)
b = blue | trim(0s, 4s)
c = red | trim(0s, 4s) | freeze(at=2s, dur=1s)
d = blue | trim(0s, 4s) | fade(0.5s)
e = red | trim(0s, 4s)
f = blue | trim(0s, 4s) | fade_out(1.5s)
timeline(a, dissolve(0.5s), b, reveal(dur=0.5s), c, wipe(0.5s), d, e, f)
pip = place(blue | trim(1s, 4s) | transform(scale=0.4, pos=[(0s, (0.3, 0.75)), (2s, (0.7, 0.75))], opacity=[(0s, 0.4), (1s, 1)]) | fade_in(0.5s) | fade_out(0.5s), at=13s)
card = title("CARD", at=2s, dur=2s, pos=(0.5, 0.8), fade=0.4s)
subtitles("subs.srt")"#;

const SUBS: &str =
    "1\n00:00:16,000 --> 00:00:18,000\nHello there\n\n2\n00:00:20,000 --> 00:00:21,000\nAgain\n";

/// Every frame of a 320x180 file, decoded to RGB.
fn frames(file: &Path) -> Vec<Image> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args([
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "320x180", "pipe:1",
        ])
        .output()
        .unwrap();
    out.stdout
        .as_chunks::<{ 320 * 180 * 3 }>()
        .0
        .iter()
        .map(|c| Image::from_rgb(320, 180, c.to_vec()).unwrap())
        .collect()
}

/// Mean difference per channel below the top 40 rows (where `watch` puts its label).
fn mean_diff(a: &Image, b: &Image) -> f64 {
    let skip = 40 * 320 * 3;
    let sum: u64 = (a.px[skip..].iter())
        .zip(&b.px[skip..])
        .map(|(x, y)| x.abs_diff(*y) as u64)
        .sum();
    sum as f64 / (a.px.len() - skip) as f64
}

#[test]
fn single_frames_are_the_frames_of_the_export() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("single-frames");
    std::fs::write(dir.join("subs.srt"), SUBS).unwrap();
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    let r = e.eval(SCRIPT, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("(705f @30fps"), "{}", r.text);
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("whole.mp4".into()),
            from: None,
            to: None,
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let whole = frames(&dir.join("whole.mp4"));
    assert_eq!(whole.len(), 705);

    let picks: Vec<i64> = [
        // a fades in; frame 30 is the last one FFmpeg's fade still dims
        &[3, 10, 20, 29, 30, 31][..],
        // the title fades in and out over a, then the dissolve
        &[61, 70, 115, 108, 113],
        // the reveal, c's frozen frame and around it
        &[212, 220, 265, 275, 285, 295, 305],
        // the wipe, inside d's fade-in
        &[347, 352, 357],
        // the pip fades in, moves and fades out; d fades out
        &[391, 400, 420, 470, 478, 451, 460, 464],
        // the subtitles, f fades out
        &[490, 540, 610, 661, 680, 700, 704],
    ]
    .concat();
    // Dealt into calls of 3 spread over the timeline (at least 432 frames from the first to
    // the last: a range would cost more), so each frame is rendered by itself; the last call
    // is a range that starts inside f's fade-out.
    let calls = picks.len().div_ceil(3);
    let mut groups: Vec<Vec<i64>> = (0..calls)
        .map(|g| picks.iter().skip(g).step_by(calls).copied().collect())
        .collect();
    groups.push(vec![682, 684, 686, 688, 690, 692, 694, 696]);
    let mut worst = (0.0, 0);
    for (g, group) in groups.iter().enumerate() {
        let r = e.watch(
            &WatchReq {
                target: "timeline".into(),
                mode: Some("frames".into()),
                times: Some(group.iter().map(|k| json!(format!("{k}f"))).collect()),
                size: Some(320),
                format: Some("png".into()),
                ..Default::default()
            },
            &c,
        );
        assert!(r.ok, "{}", r.text);
        let route = if g < calls {
            format!("rendered {} single frames", group.len())
        } else {
            "rendered a preview of 00:22.733-".to_string()
        };
        assert!(r.text.contains(&route), "{}", r.text);
        for (k, img) in group.iter().zip(&r.images) {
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
            let d = mean_diff(&single, &whole[*k as usize]);
            if d > worst.0 {
                worst = (d, *k);
            }
            assert!(d < 3.0, "frame {k}: mean difference {d:.2}");
        }
    }
    eprintln!("largest mean difference {:.2} (frame {})", worst.0, worst.1);

    // The sound of a range that starts inside a's fade-in goes on with the fade: 0.1 s in it
    // is as loud as 0.6 s of the whole (it started again from silence).
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("part.mp4".into()),
            from: Some(json!("0.5s")),
            to: Some(json!("3s")),
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let level = |f: &str, at: f64| {
        common::tone_db(&common::decode_audio(&dir.join(f), at, 0.1), 48_000, 440.0)
    };
    for (at, whole_at) in [(0.0, 0.5), (0.1, 0.6), (0.3, 0.8)] {
        let (part, full) = (level("part.mp4", at), level("whole.mp4", whole_at));
        assert!(
            (part - full).abs() < 0.5,
            "{at} s into the range: {part:.1} dB, the whole at {whole_at} s: {full:.1} dB"
        );
    }
}
