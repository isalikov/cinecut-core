//! Two pictures against real FFmpeg (P12.8): an effect that shows another clip shows its frame k
//! at its own frame k (the clip's last frame held after its end), in wholes, ranges, parts and
//! split halves; a transition drawn by an effect has the frames and the sound of the dissolve of
//! its length, its own picture inside the overlap, and a range that starts inside it equals the
//! whole. Watch, lint, a reopened project, undo and the exports of other formats know them.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply, WatchReq};
use cinecut_media::CancelToken;
use cinecut_perception::Image;
use serde_json::json;
use std::path::Path;
use std::process::Command;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("two.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn inspect(e: &mut Engine, q: &str) -> String {
    let r = e.inspect(
        &InspectReq {
            q: Some(q.into()),
            ..InspectReq::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

fn eval(e: &mut Engine, code: &str) -> String {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) -> Reply {
    let kind = match out.rsplit('.').next() {
        Some("mp4") | None => "final",
        Some(ext) => ext,
    };
    let r = e.export(
        &ExportReq {
            kind: Some(kind.into()),
            out: Some(out.into()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r
}

/// The frames of `file` as RGB at 320x180.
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

/// Mean absolute difference of two frames, per channel value.
fn mean_diff(a: &Image, b: &Image) -> f64 {
    let sum: u64 = (a.px.iter().zip(&b.px))
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    sum as f64 / a.px.len() as f64
}

/// "red", "blue" or "other" at column `x` of the solid bottom half.
fn color_at(img: &Image, x: u32) -> &'static str {
    let [r, g, b] = img.get(x, 135);
    if r > 150 && g < 90 && b < 90 {
        "red"
    } else if b > 150 && r < 90 && g < 90 {
        "blue"
    } else {
        "other"
    }
}

/// The source frame code of every frame, with the colour of the bottom half.
fn codes(file: &Path) -> Vec<(&'static str, u32)> {
    (frames(file).iter())
        .map(|img| (common::read_color(img), common::read_framecode(img)))
        .collect()
}

/// `over` shows `other` in the top half (its frame code) over the clip's picture (its colour).
const OVER: &str = r#"project("two", fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
effect over(other) {
  picture
  other | mask("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h / 2}" fill="white"/></svg>""")
}
take = blue | trim(1s, 2s)
x = red | trim(0s, 2s) | over(other=take)
timeline(x)"#;

#[test]
fn a_clip_shown_by_an_effect_plays_from_its_first_frame_and_holds_its_last() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("two-shown");
    let mut e = engine(&dir);
    eval(&mut e, OVER);
    let lint = inspect(&mut e, "lint");
    assert!(
        lint.contains("INPUT_HELD") && lint.contains("its last frame holds"),
        "{lint}"
    );
    // Frame k shows frame 30 + k of blue, the last (59) from k = 30 on; the bottom stays red.
    let want: Vec<(&str, u32)> = (0..60).map(|k| ("red", 30 + k.min(29))).collect();
    export(&mut e, "whole.mp4", None);
    let whole = codes(&dir.join("whole.mp4"));
    assert_eq!(whole, want);
    export(&mut e, "range.mp4", Some(("0.5s", "1.5s")));
    assert_eq!(codes(&dir.join("range.mp4")), want[15..45]);
    // In parts, each with its own decoders.
    e.set_painted_part_limit(400_000);
    let r = export(&mut e, "parts.mp4", None);
    assert!(r.data["parts"].as_u64().unwrap() >= 2, "{}", r.data);
    assert_eq!(codes(&dir.join("parts.mp4")), want);
    e.set_painted_part_limit(u64::MAX);
    // The halves of a split keep the clock: the second starts the clip it shows later.
    eval(&mut e, "split(x, at=0.6s)");
    export(&mut e, "split.mp4", None);
    assert_eq!(codes(&dir.join("split.mp4")), want);
    // Re-assigning the shown clip changes the picture.
    assert!(e.tx("undo", None, None).ok);
    eval(&mut e, "take = blue | trim(2s, 3s)");
    export(&mut e, "moved.mp4", None);
    let moved: Vec<(&str, u32)> = (0..60).map(|k| ("red", 60 + k.min(29))).collect();
    assert_eq!(codes(&dir.join("moved.mp4")), moved);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The contract's split screen: the picture on the left, the other clip on the right, each at
/// half size, on dark grey.
const SIDE: &str = r##"project("two", fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
effect side_by_side(right, gap=0.01) {
  fill("#111111")
  picture | transform(scale=0.5 - gap, pos=(0.25, 0.5))
  right   | transform(scale=0.5 - gap, pos=(0.75, 0.5))
}
cam2_take = blue | trim(1s, 3s)
both = red | trim(0s, 2s) | side_by_side(right=cam2_take)
timeline(both)"##;

#[test]
fn a_split_screen_shows_both_clips() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("two-side");
    let mut e = engine(&dir);
    eval(&mut e, SIDE);
    export(&mut e, "side.mp4", None);
    let f = frames(&dir.join("side.mp4"));
    assert_eq!(f.len(), 60, "the length of its clip");
    for k in [0, 30, 59] {
        let img = &f[k];
        // The lower quarter of each half is the bottom of its clip.
        let [r, g, b] = img.get(80, 112);
        assert!(r > 150 && g < 90 && b < 90, "frame {k}: left {r},{g},{b}");
        let [r, g, b] = img.get(240, 112);
        assert!(b > 150 && r < 90 && g < 90, "frame {k}: right {r},{g},{b}");
        let [r, g, b] = img.get(160, 10);
        assert!(
            r < 40 && g < 40 && b < 40,
            "frame {k}: the fill {r},{g},{b}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// From red to blue: `reveal` uncovers the incoming clip from the left as `p` grows.
const REVEAL: &str = r#"project("two", fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
effect reveal() {
  from
  to | mask("""<svg viewBox="0 0 {w} {h}"><rect width="{w * p}" height="{h}" fill="white"/></svg>""")
}
a = red | trim(0s, 2s)
c = blue | trim(1s, 3s)"#;

#[test]
fn a_transition_drawn_by_an_effect_keeps_the_frames_and_sound_of_its_dissolve() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("two-reveal");
    let mut e = engine(&dir);
    eval(&mut e, REVEAL);
    eval(&mut e, "timeline(a, dissolve(0.5s), c)");
    let d = export(&mut e, "dissolve.mp4", None);
    eval(&mut e, "timeline(a, reveal(dur=0.5s), c)");
    let r = export(&mut e, "reveal.mp4", None);
    assert_eq!(r.data["frames"], d.data["frames"]);
    assert_eq!(r.data["frames"], json!(105));
    let (fd, fr) = (
        frames(&dir.join("dissolve.mp4")),
        frames(&dir.join("reveal.mp4")),
    );
    assert_eq!((fd.len(), fr.len()), (105, 105));
    // Outside the overlap [45, 60) the frames are the dissolve's.
    for k in (0..45).chain(60..105) {
        let diff = mean_diff(&fd[k], &fr[k]);
        assert!(diff < 1.0, "frame {k}: {diff:.2}");
    }
    // Inside it, frame 45 + j shows `to` left of w * p and `from` right of it, p = j / 14.
    for j in 0..15u32 {
        let img = &fr[45 + j as usize];
        let edge = 320.0 * f64::from(j) / 14.0;
        for x in [10, 100, 160, 250, 310] {
            if (f64::from(x) - edge).abs() < 4.0 {
                continue;
            }
            let want = if f64::from(x) < edge { "blue" } else { "red" };
            assert_eq!(color_at(img, x), want, "frame {} x {x}", 45 + j);
        }
    }
    // `from` is the outgoing clip's last frames, `to` the incoming clip's first.
    assert_eq!(common::read_framecode(&fr[45]), 45);
    // The sound is the dissolve's crossfade.
    for at in [1.3, 1.6, 1.9] {
        let (x, y) = (
            common::decode_audio(&dir.join("dissolve.mp4"), at, 0.2),
            common::decode_audio(&dir.join("reveal.mp4"), at, 0.2),
        );
        assert_eq!(x, y, "sound at {at}s");
    }
    // A range that starts inside the transition is the whole's.
    export(&mut e, "inside.mp4", Some(("1.6s", "2.5s")));
    let inside = frames(&dir.join("inside.mp4"));
    assert_eq!(inside.len(), 27);
    for (k, img) in inside.iter().enumerate() {
        let diff = mean_diff(img, &fr[48 + k]);
        assert!(diff < 1.0, "frame {}: {diff:.2}", 48 + k);
    }
    // In parts: never cut inside the transition.
    e.set_painted_part_limit(300_000);
    let parts = export(&mut e, "parts.mp4", None);
    assert!(parts.data["parts"].as_u64().unwrap() >= 2, "{}", parts.data);
    for (k, img) in frames(&dir.join("parts.mp4")).iter().enumerate() {
        let diff = mean_diff(img, &fr[k]);
        assert!(diff < 1.0, "frame {k}: {diff:.2}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edits_reopening_and_other_formats_know_two_pictures() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("two-edits");
    let mut e = engine(&dir);
    eval(&mut e, REVEAL);
    eval(&mut e, "timeline(a, reveal(dur=0.5s), c)");
    // Edits that treat dissolves treat it as one.
    let before = inspect(&mut e, "timeline");
    assert!(
        before.contains("reveal() T 00:01.500-00:02.000 (15f) a -> c"),
        "{before}"
    );
    eval(&mut e, "roll(a, c, +5f)");
    let rolled = inspect(&mut e, "timeline");
    assert!(
        rolled.contains("reveal() T 00:01.667-00:02.167 (15f) a -> c"),
        "{rolled}"
    );
    assert!(e.tx("undo", None, None).ok);
    assert_eq!(inspect(&mut e, "timeline"), before);
    // Saved and opened again: version 3, the same timeline.
    let saved = std::fs::read_to_string(dir.join("two.cinecut")).unwrap();
    assert!(saved.contains("\"version\": 3"), "{saved}");
    assert!(saved.contains("\"reveal\""));
    let mut again = engine(&dir);
    assert_eq!(inspect(&mut again, "timeline"), before);
    // Other formats: a dissolve of its length, and a message as other lossy exports give.
    let edl = export(&mut again, "two.edl", None);
    assert!(
        edl.text
            .contains("transitions drawn by effects as dissolves"),
        "{}",
        edl.text
    );
    let text = std::fs::read_to_string(dir.join("two.edl")).unwrap();
    assert!(
        text.contains("* CINECUT TRANSITION: reveal() (written as a dissolve)"),
        "{text}"
    );
    let otio = export(&mut again, "two.otio", None);
    assert!(
        otio.text.contains("only in metadata.cinecut"),
        "{}",
        otio.text
    );
    let fcp = export(&mut again, "two.fcpxml", None);
    assert!(fcp.text.contains("only in notes"), "{}", fcp.text);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn watch_and_lint_see_the_clips_an_effect_shows() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("two-watch");
    let mut e = engine(&dir);
    eval(&mut e, OVER);
    eval(
        &mut e,
        REVEAL
            .lines()
            .skip(3)
            .collect::<Vec<_>>()
            .join("\n")
            .as_str(),
    );
    let watch = |e: &mut Engine, target: &str, times: &[&str]| {
        let r = e.watch(
            &WatchReq {
                target: target.into(),
                mode: Some("frames".into()),
                times: Some(times.iter().map(|t| json!(t)).collect()),
                size: Some(320),
                format: Some("png".into()),
                ..WatchReq::default()
            },
            &CancelToken::new(),
        );
        assert!(r.ok, "{}", r.text);
        r
    };
    let png = |r: &Reply, k: usize| {
        let file = dir.join("watched.png");
        std::fs::write(&file, &r.images[k].data).unwrap();
        frames(&file).remove(0)
    };
    // The clip: its own picture and the clip it shows, as a render shows them.
    let r = watch(&mut e, "x", &["0s", "1.5s"]);
    let (a, b) = (png(&r, 0), png(&r, 1));
    assert_eq!(
        (common::read_color(&a), common::read_framecode(&a)),
        ("red", 30)
    );
    assert_eq!(
        (common::read_color(&b), common::read_framecode(&b)),
        ("red", 59)
    );
    // The definitions: neutral pictures, the clips they show each in a colour of their own.
    let r = watch(&mut e, "effect:over", &["0.5s"]);
    assert!(r.text.contains("other=orange"), "{}", r.text);
    let img = png(&r, 0);
    let [r1, g1, b1] = img.get(160, 40);
    assert!(r1 > g1 + 30 && g1 > b1, "orange on top: {r1},{g1},{b1}");
    let [r2, g2, b2] = img.get(160, 140);
    assert!(
        r2.abs_diff(g2) < 10 && g2.abs_diff(b2) < 10,
        "grey below: {r2},{g2},{b2}"
    );
    let r = watch(&mut e, "effect:reveal", &["0.1s", "2.9s"]);
    assert!(r.text.contains("from orange to blue"), "{}", r.text);
    let (early, late) = (png(&r, 0), png(&r, 1));
    let [r1, _, b1] = early.get(300, 90);
    let [r2, _, b2] = late.get(20, 90);
    assert!(r1 > b1 + 30, "from on the right early: {r1},{b1}");
    assert!(b2 > r2 + 30, "to on the left late: {r2},{b2}");
    // A drawing that shows clips is watched as a clip of it; the error says which.
    eval(
        &mut e,
        "effect pair(left, right) {\n  left | transform(scale=0.5, pos=(0.25, 0.5))\n  right | transform(scale=0.5, pos=(0.75, 0.5))\n}\nboth = pair(left=a, right=c, dur=1s)",
    );
    let drawn = (e.project().assets.values())
        .find(|a| a.is_drawn())
        .map(|a| a.id.clone())
        .expect("the drawing of both");
    let r = e.watch(
        &WatchReq {
            target: drawn.clone(),
            ..WatchReq::default()
        },
        &CancelToken::new(),
    );
    assert!(!r.ok, "{}", r.text);
    assert!(
        r.text.contains(&format!(
            "drawing '{drawn}' shows clips, so it is watched as a clip of it: target=\"both\" (its clips: both)"
        )),
        "{}",
        r.text
    );
    watch(&mut e, "both", &["0.5s"]);
    // Lint: a transition that never shows `to`.
    eval(
        &mut e,
        "effect stuck() {\n  from\n  to | opacity(0)\n}\ntimeline(a, stuck(dur=0.5s), c)",
    );
    let lint = inspect(&mut e, "lint");
    assert!(
        lint.contains("EFFECT_EMPTY") && lint.contains("never shows `to`"),
        "{lint}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Top-half frame codes of every frame of `file`.
fn top_codes(file: &Path) -> Vec<u32> {
    frames(file).iter().map(common::read_framecode).collect()
}

/// The clip an effect shows looks as it would alone on V1: at its speed, from footage of
/// another rate, paced by a freeze, with its own effect showing a clip; on V1 and on an overlay.
#[test]
fn a_shown_clip_looks_as_it_would_alone() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("two-alone");
    let mut e = engine(&dir);
    eval(&mut e, OVER);
    eval(&mut e, "red25 = load(\"red25.mp4\")");
    for (k, (input, frames)) in [
        ("red25 | trim(0.2s, 2.2s) | speed(1.5)", 40),
        ("blue | trim(0.5s, 1.5s) | freeze(at=1s, dur=0.5s)", 45),
        ("blue | trim(1s, 3s) | over(other=red | trim(2s, 4s))", 60),
    ]
    .into_iter()
    .enumerate()
    {
        eval(&mut e, &format!("v = {input}\ntimeline(v)"));
        export(&mut e, &format!("alone{k}.mp4"), None);
        let alone = top_codes(&dir.join(format!("alone{k}.mp4")));
        assert_eq!(alone.len(), frames, "{input}");
        eval(
            &mut e,
            &format!("s = red | trim(0s, {frames}f) | over(other=v)\ntimeline(s)"),
        );
        export(&mut e, &format!("shown{k}.mp4"), None);
        assert_eq!(
            top_codes(&dir.join(format!("shown{k}.mp4"))),
            alone,
            "{input}"
        );
        // On an overlay from 0.5 s, over blue.
        eval(
            &mut e,
            &format!(
                "timeline(blue | trim(0s, 4s))\no = place(red | trim(0s, {frames}f) | over(other=v), at=0.5s)"
            ),
        );
        export(&mut e, &format!("placed{k}.mp4"), None);
        let placed = top_codes(&dir.join(format!("placed{k}.mp4")));
        assert_eq!(placed[15..15 + frames], alone[..], "{input}");
        eval(&mut e, "remove(o)");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn previews_read_the_proxies_of_shown_clips() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("two-proxy");
    let mut e = engine(&dir);
    eval(&mut e, OVER);
    let r = e.inspect(
        &InspectReq {
            q: Some("proxy".into()),
            id: Some("blue".into()),
            ..InspectReq::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "final.mp4", None);
    let r = e.export(
        &ExportReq {
            kind: Some("preview".into()),
            out: Some("preview.mp4".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(
        r.ok && r.text.contains("from proxies (1 inputs)"),
        "{}",
        r.text
    );
    assert_eq!(
        top_codes(&dir.join("preview.mp4")),
        top_codes(&dir.join("final.mp4"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Names of the files in `dir`.
fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = (std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// True while a process with `text` in its command line is alive.
fn running(text: &str) -> bool {
    let out = Command::new("pgrep").args(["-f", text]).output().unwrap();
    out.status.success()
}

#[test]
fn a_cancel_or_a_missing_shown_file_leaves_no_file_and_no_process() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("two-cancel");
    let mut e = engine(&dir);
    eval(&mut e, OVER);
    // Long enough to be cancelled while painting: both clips are held for 40 s.
    eval(
        &mut e,
        "take = blue | trim(0s, 4s) | freeze(dur=40s)\nx = red | trim(0s, 4s) | freeze(dur=40s) | over(other=take)\ntimeline(x)",
    );
    let before = files(&dir);
    let cancel = CancelToken::new();
    let c = cancel.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(600));
        c.cancel();
    });
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("film.mp4".into()),
            from: None,
            to: None,
        },
        &cancel,
    );
    t.join().unwrap();
    assert!(!r.ok && r.text.contains("cancel"), "{}", r.text);
    assert_eq!(files(&dir), before, "no output and no working folder");
    let blue = dir.join("blue.mp4");
    assert!(
        !running(&blue.to_string_lossy()),
        "a decoder of the shown clip survived"
    );
    // The file of the shown clip is gone: the error names it, before anything is written.
    std::fs::remove_file(&blue).unwrap();
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("film.mp4".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(!r.ok && r.text.contains("blue.mp4"), "{}", r.text);
    assert!(!dir.join("film.mp4").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `from` and `to` are the frames a dissolve would mix, of paced clips too: the outgoing clip's
/// last frames and the incoming clip's first, each as it looks alone. The sound is the
/// dissolve's crossfade.
#[test]
fn from_and_to_are_the_frames_a_dissolve_mixes() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("two-ends");
    let mut e = engine(&dir);
    eval(&mut e, REVEAL);
    eval(
        &mut e,
        r#"red25 = load("red25.mp4")
a = red25 | trim(0s, 2s) | speed(1.5)
c = blue | trim(1s, 2.5s) | freeze(at=1.2s, dur=0.3s)
effect from_top() {
  to
  from | mask("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h / 2}" fill="white"/></svg>""")
}
effect to_top() {
  from
  to | mask("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h / 2}" fill="white"/></svg>""")
}"#,
    );
    eval(&mut e, "timeline(a)");
    export(&mut e, "a.mp4", None);
    eval(&mut e, "timeline(c)");
    export(&mut e, "c.mp4", None);
    let (a, c) = (top_codes(&dir.join("a.mp4")), top_codes(&dir.join("c.mp4")));
    assert_eq!((a.len(), c.len()), (40, 54));
    for (name, colour, want) in [("from_top", "blue", &a[30..]), ("to_top", "red", &c[..10])] {
        eval(&mut e, &format!("timeline(a, {name}(dur=10f), c)"));
        let out = format!("{name}.mp4");
        let r = export(&mut e, &out, None);
        assert_eq!(r.data["frames"], json!(84));
        let f = frames(&dir.join(&out));
        let shown: Vec<u32> = f[30..40].iter().map(common::read_framecode).collect();
        assert_eq!(shown, want, "{name}");
        for (k, img) in f[30..40].iter().enumerate() {
            assert_eq!(common::read_color(img), colour, "{name} frame {}", 30 + k);
        }
    }
    eval(&mut e, "timeline(a, dissolve(10f), c)");
    export(&mut e, "dissolve.mp4", None);
    for at in [0.9, 1.1, 1.3] {
        let (x, y) = (
            common::decode_audio(&dir.join("dissolve.mp4"), at, 0.2),
            common::decode_audio(&dir.join("to_top.mp4"), at, 0.2),
        );
        assert!(!x.is_empty());
        assert_eq!(x, y, "sound at {at}s");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
