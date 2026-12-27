//! Keyframes against real FFmpeg: a volume ramp reads the planned level along its way (and
//! continues in a range that starts inside it), and a picture in picture with keyed scale,
//! position and opacity has the planned box and blend on its key frames and half way, also in
//! a range; out-of-order keys are rejected.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Rate;
use cinecut_perception::Image;
use serde_json::json;
use std::path::Path;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("keys.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) {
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
}

fn frame(e: &Engine, file: &Path, k: i64) -> Image {
    let t = Rate::fps(30).frames_to_time(k);
    extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap()
}

fn near(got: [u8; 3], want: [u8; 3], tol: u8, what: &str) {
    let ok = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= tol);
    assert!(ok, "{what}: got {got:?}, want {want:?} ±{tol}");
}

/// Level (dBFS) of red's 440 Hz tone in `[from, from+0.1)` s.
fn level(file: &Path, from: f64) -> f64 {
    common::tone_db(&common::decode_audio(file, from, 0.1), 48_000, 440.0)
}

/// Red under blue at opacity `a`.
fn blend(a: f64) -> [u8; 3] {
    [(254.0 * (1.0 - a)) as u8, 0, (254.0 * a) as u8]
}

/// The picture on row 100 (its lower, solid half; V1 is solid red there): first and last
/// column and the blend at its centre.
fn check_box(img: &Image, (x0, x1): (u32, u32), a: f64, what: &str) {
    near(img.get((x0 + x1) / 2, 100), blend(a), 16, what);
    near(
        img.get(x0 + 2, 100),
        blend(a),
        16,
        &format!("{what}: left edge inside"),
    );
    near(
        img.get(x1 - 2, 100),
        blend(a),
        16,
        &format!("{what}: right edge inside"),
    );
    if x0 >= 3 {
        near(
            img.get(x0 - 3, 100),
            [254, 0, 0],
            12,
            &format!("{what}: left of it"),
        );
    }
    if x1 + 3 < 320 {
        near(
            img.get(x1 + 3, 100),
            [254, 0, 0],
            12,
            &format!("{what}: right of it"),
        );
    }
}

#[test]
fn keyframes_move_volume_and_pictures_linearly() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("keys");
    let mut e = engine(&dir);
    let c = CancelToken::new();

    // V1 ramps from -20 dB to 0 dB over its first 2 s. A picture in picture over the first
    // 1.5 s grows from 20% to 60%, moves from x 0.25 to 0.75 and fades from 0.2 to 1 opacity
    // over its first second (the 60% box at 0.75 leaves the frame on the right: a warning).
    let r = e.eval(
        r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
timeline(red | trim(0, 3s) | volume(keys=[(0s, -20db), (2s, 0db)]))
pip = place(blue | trim(0, 1.5s) | transform(scale=[(0s, 0.2), (1s, 0.6)], pos=[(0s, (0.25, 0.5)), (1s, (0.75, 0.5))], opacity=[(0s, 0.2), (1s, 1)]) | mute)
"#,
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text
            .contains("V2: pip[00:00.000+45f 100%, (0.5, 0.5), keys: scale, pos, opacity, mute]"),
        "{}",
        r.text
    );
    assert!(
        r.text.contains("WARN OVERLAY_OUTSIDE_FRAME pip") && r.text.contains("at +1s"),
        "{}",
        r.text
    );
    export(&mut e, "keys.mp4", None);
    let out = dir.join("keys.mp4");

    // The ramp: -18.1 dB tone at -15, -10, -5 and 0 dB of gain.
    for (t, want) in [(0.45, -33.1), (0.95, -28.1), (1.45, -23.1), (2.4, -18.1)] {
        let got = level(&out, t);
        assert!((got - want).abs() < 0.7, "{t} s: {got:.1} dB, want {want}");
    }
    // The picture: 64x36 at x 48 (opacity 0.2), 128x72 at x 96 (0.6), 192x108 at x 144 (1),
    // then held.
    check_box(&frame(&e, &out, 0), (48, 111), 0.2, "frame 0");
    check_box(&frame(&e, &out, 15), (96, 223), 0.6, "frame 15 (half way)");
    check_box(&frame(&e, &out, 30), (144, 319), 1.0, "frame 30 (last key)");
    check_box(&frame(&e, &out, 40), (144, 319), 1.0, "frame 40 (held)");
    near(
        frame(&e, &out, 45).get(240, 100),
        [254, 0, 0],
        12,
        "after the item",
    );

    // A range starting at 0.5 s continues both.
    export(&mut e, "range.mp4", Some(("0.5s", "2.5s")));
    let range = dir.join("range.mp4");
    check_box(&frame(&e, &range, 0), (96, 223), 0.6, "range frame 0");
    let got = level(&range, 0.45);
    assert!((got + 28.1).abs() < 0.7, "range at 0.45 s: {got:.1} dB");

    // Keys must increase in time.
    let r = e.eval(
        "append(red | trim(0, 1s) | volume(keys=[(1s, 0db), (0s, -6db)]))",
        &EvalOpts::default(),
        &c,
    );
    assert!(
        !r.ok && r.text.contains("BAD_KEYS") && r.text.contains("rolled back"),
        "{}",
        r.text
    );
}

#[test]
fn a_growing_picture_fades_and_grows() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("keys-fade");
    let mut e = engine(&dir);
    // The picture grows from 20% to 60% over 1 s, fades in over 0.5 s and is half opaque: a
    // fade or an opacity after the growing scale failed ("Invalid argument").
    let r = e.eval(
        r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
timeline(red | trim(0, 4s))
pip = place(blue | trim(0, 1.5s) | transform(scale=[(0s, 0.2), (1s, 0.6)], opacity=0.5) | fade_in(0.5s) | mute)
"#,
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "grow.mp4", None);
    let out = dir.join("grow.mp4");
    // Along the 15-frame fade, frame k shows k * (65536 / 15) / 65535 of the opacity.
    for k in [3, 7, 11] {
        near(
            frame(&e, &out, k).get(160, 100),
            blend(0.5 * k as f64 * 4369.0 / 65535.0),
            16,
            &format!("frame {k} (fading in)"),
        );
    }
    check_box(&frame(&e, &out, 15), (96, 223), 0.5, "frame 15 (half way)");
    check_box(&frame(&e, &out, 30), (64, 255), 0.5, "frame 30 (last key)");
    check_box(&frame(&e, &out, 40), (64, 255), 0.5, "frame 40 (held)");
}

/// First and last column of blue on row 100 within `cols` (V1 is red there).
fn blue_span(img: &Image, cols: std::ops::Range<u32>) -> Option<(u32, u32)> {
    let blue: Vec<u32> = cols
        .filter(|&x| {
            let [r, _, b] = img.get(x, 100);
            b > r
        })
        .collect();
    Some((*blue.first()?, *blue.last()?))
}

/// Where blue is wanted in a frame: a range of columns and the first and last column in it.
type Boxes<'a> = &'a [(std::ops::Range<u32>, (u32, u32))];

/// Exports `film` (after the project and the two sources) and gives the columns of blue at
/// each frame of `want` in each range of columns, with what differs by more than 2 px.
fn spans(tag: &str, film: &str, want: &[(i64, Boxes)]) -> Vec<String> {
    let dir = common::workdir(&format!("keys-{tag}"));
    let mut e = engine(&dir);
    let r = e.eval(
        &format!(
            "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n{film}"
        ),
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{tag}: {}", r.text);
    export(&mut e, "out.mp4", None);
    let mut wrong = Vec::new();
    for (k, boxes) in want {
        let img = frame(&e, &dir.join("out.mp4"), *k);
        for (cols, (x0, x1)) in boxes.iter() {
            let got = blue_span(&img, cols.clone());
            if !got.is_some_and(|(a, b)| a.abs_diff(*x0) <= 2 && b.abs_diff(*x1) <= 2) {
                wrong.push(format!(
                    "{tag}, frame {k}: blue in columns {got:?}, want ({x0}, {x1})"
                ));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    wrong
}

#[test]
fn a_growing_picture_keeps_growing() {
    if !common::ffmpeg_available() {
        return;
    }
    // A `scale` that converts after the growing one keeps the size of the first frame: FFmpeg 9
    // put one there when it blended the overlays in 4:4:4 (it chose that after a dissolve, a
    // wipe or a slide on V1), and a look or tone mapping of the picture brought their own. The
    // export was verified all the same.
    let grow = "transform(scale=[(0s, 0.2), (1s, 0.6)])";
    let pip = format!("pip = place(blue | trim(0, 1.5s) | {grow} | mute)");
    let cut = |t: &str| format!("timeline(red | trim(0, 2s), {t}, red | trim(2s, 4s))");
    let reveal = "effect reveal() {\n  from\n  to | mask(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><rect width=\"{w * p}\" height=\"{h}\" fill=\"white\"/></svg>\"\"\")\n}\n";
    let keep = "effect keep() {\n  picture\n}\n";
    let card = "card = draw(\"<svg viewBox='0 0 {w} {h}'><rect width='{w}' height='{h}' fill='#0000ff'/></svg>\", dur=1.5s)\n";
    let films = [
        ("none", format!("timeline(red | trim(0, 4s))\n{pip}")),
        ("dissolve", format!("{}\n{pip}", cut("dissolve(0.5s)"))),
        ("wipe", format!("{}\n{pip}", cut("wipe(0.5s)"))),
        ("slide", format!("{}\n{pip}", cut("slide(0.5s)"))),
        ("dip", format!("{}\n{pip}", cut("dip(0.5s)"))),
        ("own", format!("{reveal}{}\n{pip}", cut("reveal(dur=0.5s)"))),
        (
            "sequence",
            format!(
                "s = sequence(red | trim(0, 2s), dissolve(0.5s), red | trim(2s, 4s))\ntimeline(s)\n{pip}"
            ),
        ),
        (
            "grade",
            format!(
                "timeline(red | trim(0, 4s))\npip = place(blue | trim(0, 1.5s) | grade(exposure=0.3) | {grow} | mute)"
            ),
        ),
        (
            "grade-dissolve",
            format!(
                "{}\npip = place(blue | trim(0, 1.5s) | grade(exposure=0.3) | {grow} | mute)",
                cut("dissolve(0.5s)")
            ),
        ),
        (
            "effect-dissolve",
            format!(
                "{keep}{}\npip = place(blue | trim(0, 1.5s) | keep() | {grow} | mute)",
                cut("dissolve(0.5s)")
            ),
        ),
        (
            "drawing-grade",
            format!(
                "{card}timeline(red | trim(0, 4s))\npip = place(card | grade(exposure=0.3) | {grow})"
            ),
        ),
    ];
    // 64, 128 and 192 px wide at frames 0, 15 and 30, then held.
    let all = 0..320;
    let want: [(i64, &[_]); 4] = [
        (0, &[(all.clone(), (128, 191))]),
        (15, &[(all.clone(), (96, 223))]),
        (30, &[(all.clone(), (64, 255))]),
        (40, &[(all.clone(), (64, 255))]),
    ];
    let mut wrong = Vec::new();
    for (tag, film) in &films {
        wrong.extend(spans(&format!("grow-{tag}"), film, &want));
    }
    // Two growing pictures over a dissolve, side by side on V2 and V3: 64, 96, 128 px.
    let two = format!(
        "{}\nleft = place(blue | trim(0, 1.5s) | transform(scale=[(0s, 0.2), (1s, 0.4)], pos=(0.25, 0.5)) | mute)\nright = place(blue | trim(0, 1.5s) | transform(scale=[(0s, 0.2), (1s, 0.4)], pos=(0.75, 0.5)) | mute, track=\"V3\")",
        cut("dissolve(0.5s)")
    );
    let (l, r) = (0..160, 160..320);
    let want: [(i64, &[_]); 3] = [
        (0, &[(l.clone(), (48, 111)), (r.clone(), (208, 271))]),
        (15, &[(l.clone(), (32, 127)), (r.clone(), (192, 287))]),
        (30, &[(l.clone(), (16, 143)), (r.clone(), (176, 303))]),
    ];
    wrong.extend(spans("grow-two", &two, &want));
    // A picture that only moves over a dissolve: 96 px wide, from x 0.25 to 0.75.
    let moving = format!(
        "{}\npip = place(blue | trim(0, 1.5s) | transform(scale=0.3, pos=[(0s, (0.25, 0.5)), (1s, (0.75, 0.5))]) | mute)",
        cut("dissolve(0.5s)")
    );
    let want: [(i64, &[_]); 3] = [
        (0, &[(all.clone(), (32, 127))]),
        (15, &[(all.clone(), (112, 207))]),
        (30, &[(all.clone(), (192, 287))]),
    ];
    wrong.extend(spans("move", &moving, &want));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // A picture that only fades by keys over a dissolve: from 0.2 to 1 of its opacity.
    let dir = common::workdir("keys-opacity");
    let mut e = engine(&dir);
    let r = e.eval(
        &format!(
            "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n{}\npip = place(blue | trim(0, 1.5s) | transform(scale=0.4, opacity=[(0s, 0.2), (1s, 1)]) | mute)",
            cut("dissolve(0.5s)")
        ),
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "opacity.mp4", None);
    let out = dir.join("opacity.mp4");
    check_box(&frame(&e, &out, 0), (96, 223), 0.2, "frame 0");
    check_box(&frame(&e, &out, 15), (96, 223), 0.6, "frame 15");
    check_box(&frame(&e, &out, 30), (96, 223), 1.0, "frame 30");
    let _ = std::fs::remove_dir_all(&dir);
}
