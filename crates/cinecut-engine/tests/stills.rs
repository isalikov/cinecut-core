//! Pictures as clips against real FFmpeg: `load()` of a picture file gives a picture, which
//! renders at its colours on V1 and on an overlay (transparent where it is), lasts as long as its
//! trim says (5 s without one), and refuses what needs time (speed, freeze, slip). Ranges and
//! parts of a film of pictures show the frames of the whole, a reopened project renders the same,
//! and a picture is prepared once into the cache. Turned HEIC pictures go through every part of
//! the engine upright, and drawings show pictures of other colour profiles in sRGB.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Rate;
use cinecut_perception::Image;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

fn engine(dir: &Path, project: Option<&str>) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: project.map(|p| dir.join(p)),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> String {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
}

fn eval_err(e: &mut Engine, code: &str) -> String {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(!r.ok, "expected an error from {code}: {}", r.text);
    r.text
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

/// Output frame k at full size (320x180).
fn frame(e: &Engine, file: &Path, k: i64) -> Image {
    let t = Rate::fps(30).frames_to_time(k);
    extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap()
}

fn mean_diff(a: &Image, b: &Image) -> f64 {
    let sum: u64 = (a.px.iter().zip(&b.px))
        .map(|(x, y)| x.abs_diff(*y) as u64)
        .sum();
    sum as f64 / a.px.len() as f64
}

/// The largest mean difference of a 16x16 block of `a` and `b`: what moved or changed shows
/// here, while the noise of two encodings spreads thin.
fn block_diff(a: &Image, b: &Image) -> f64 {
    let mut worst: f64 = 0.0;
    for by in 0..a.h / 16 {
        for bx in 0..a.w / 16 {
            let mut sum = 0u64;
            for y in by * 16..by * 16 + 16 {
                for x in bx * 16..bx * 16 + 16 {
                    let (p, q) = (a.get(x, y), b.get(x, y));
                    sum += (0..3).map(|i| u64::from(p[i].abs_diff(q[i]))).sum::<u64>();
                }
            }
            worst = worst.max(sum as f64 / (16.0 * 16.0 * 3.0));
        }
    }
    worst
}

fn near(got: [u8; 3], want: [u8; 3], tol: u8, what: &str) {
    let ok = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= tol);
    assert!(ok, "{what}: got {got:?}, want {want:?} ±{tol}");
}

/// Writes a picture made by FFmpeg filter `src` (one frame) to `dir/name` with output options
/// `opts`.
fn picture(dir: &Path, name: &str, src: &str, opts: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let st = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            src,
            "-frames:v",
            "1",
        ])
        .args(opts)
        .arg(&out)
        .status()
        .unwrap();
    assert!(st.success(), "making {name}");
    out
}

/// A 640x360 picture of four flat quarters: orange, teal (top), grey, white (bottom).
fn quarters(dir: &Path, name: &str, opts: &[&str]) -> PathBuf {
    picture(
        dir,
        name,
        "color=c=0xC86432:s=320x180[a];color=c=0x3296A0:s=320x180[b];color=c=0x808080:s=320x180[c];color=c=0xFFFFFF:s=320x180[d];[a][b]hstack[t];[c][d]hstack[u];[t][u]vstack",
        opts,
    )
}

/// The colour at `(x, y)` of the picture at `path` as FFmpeg decodes it (a JPEG is not exactly
/// the colours it was made from).
fn source_rgb(path: &Path, (x, y): (u32, u32)) -> [u8; 3] {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vf", "scale=in_range=pc:out_range=pc,format=rgb24"])
        .args(["-f", "rawvideo", "-"])
        .output()
        .unwrap();
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=width",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    let w: usize = String::from_utf8_lossy(&probe.stdout)
        .trim()
        .parse()
        .unwrap();
    let i = (y as usize * w + x as usize) * 3;
    [out.stdout[i], out.stdout[i + 1], out.stdout[i + 2]]
}

const ORANGE: [u8; 3] = [0xC8, 0x64, 0x32];
const TEAL: [u8; 3] = [0x32, 0x96, 0xA0];
const GREY: [u8; 3] = [0x80, 0x80, 0x80];

#[test]
fn a_picture_is_a_clip_at_its_colours_for_as_long_as_its_trim() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-v1");
    quarters(&dir, "photo.png", &[]);
    quarters(&dir, "photo.jpg", &["-q:v", "1"]);
    let mut e = engine(&dir, Some("p.cinecut"));
    let said = eval(
        &mut e,
        "project(fps=30, size=(320,180))\nphoto = load(\"photo.png\")",
    );
    assert!(
        said.contains("'photo' is a picture (png 640x360)")
            && said.contains("lasts 5s, trimmed any length: photo | trim(0s, 3s)"),
        "{said}"
    );
    eval(
        &mut e,
        "snap = load(\"photo.jpg\")\ntimeline(photo | trim(0s, 1s), snap | trim(10s, 12s), photo)",
    );
    let len = e.project().duration();
    assert_eq!(len, cinecut_model::Time::from_secs(8), "1 s + 2 s + 5 s");
    // No hint that a picture has no sound or another rate.
    let lint = e
        .inspect(
            &InspectReq {
                q: Some("lint".into()),
                ..Default::default()
            },
            &CancelToken::new(),
        )
        .text;
    assert!(
        !lint.contains("NO_AUDIO") && !lint.contains("RATE_CONVERSION"),
        "{lint}"
    );
    export(&mut e, "out.mp4", None);
    let out = dir.join("out.mp4");
    let jpeg = [(80, 45), (480, 45), (80, 270)].map(|at| source_rgb(&dir.join("photo.jpg"), at));
    for (k, want) in [
        (0, [ORANGE, TEAL, GREY]),
        (15, [ORANGE, TEAL, GREY]),
        (45, jpeg),
        (200, [ORANGE, TEAL, GREY]),
    ] {
        let f = frame(&e, &out, k);
        // Quarters fitted into 320x180: each 160x90; flat areas within 3 levels of the source
        // (`extract_frame` reads colours 1 to 3 levels dark on FFmpeg 6.1, 8.0 and 9.1 alike).
        for ((x, y), want) in [(40, 22), (240, 22), (40, 135)].into_iter().zip(want) {
            near(f.get(x, y), want, 3, &format!("frame {k} at {x},{y}"));
        }
    }
    // Ranges show the frames of the whole.
    export(&mut e, "range.mp4", Some(("0.5s", "4s")));
    let whole = frame(&e, &out, 50);
    let part = frame(&e, &dir.join("range.mp4"), 35);
    let d = mean_diff(&whole, &part);
    assert!(d < 1.0, "frame 50 in a range from frame 15: {d:.2}");
}

#[test]
fn pictures_refuse_what_needs_time() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-time");
    quarters(&dir, "photo.png", &[]);
    let mut e = engine(&dir, None);
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\nphoto = load(\"photo.png\")",
    );
    for op in ["speed(2)", "freeze(at=0s, dur=1s)"] {
        let r = eval_err(&mut e, &format!("x = photo | {op}"));
        assert!(r.contains("is a picture: it has no time"), "{op}: {r}");
    }
    eval(&mut e, "c = photo | trim(0s, 3s)\ntimeline(c)");
    let r = eval_err(&mut e, "slip(c, 1s)");
    assert!(r.contains("no time to slip"), "{r}");
    // A trim of any length; music needs sound.
    eval(&mut e, "long = photo | trim(0s, 40s)\ntimeline(long)");
    let r = eval_err(&mut e, "music(photo)");
    assert!(r.contains("picture") || r.contains("sound"), "{r}");
    // What changes only lengths works as on footage.
    eval(
        &mut e,
        "a = photo | trim(0s, 2s)\nb = photo | trim(0s, 2s)\ntimeline(a, b)\nroll(a, b, 15f)\nb = b | trim_out(+1s)\nsplit(a, at=1s)",
    );
    let len = e.project().duration();
    assert_eq!(len, cinecut_model::Time::from_secs(5), "2.5 s + 2.5 s");
    let clips = e.project().main_track().items.len();
    assert_eq!(clips, 3, "a_a, a_b, b");
}

#[test]
fn a_transparent_picture_is_transparent_on_an_overlay_and_over_black_on_v1() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-alpha");
    quarters(&dir, "photo.png", &[]);
    // 200x200: the left half opaque red, the right half transparent (red there too).
    picture(
        &dir,
        "logo.png",
        "color=c=red:s=200x200,format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(lt(X,100),255,0)'",
        &[],
    );
    let mut e = engine(&dir, Some("p.cinecut"));
    let said = eval(
        &mut e,
        "project(fps=30, size=(320,180))\nphoto = load(\"photo.png\")\nlogo = load(\"logo.png\")\ntimeline(photo | trim(0s, 2s), logo | trim(0s, 1s))\nplace(logo | trim(0s, 2s) | transform(scale=0.5, pos=(0.5, 0.5)), at=0s)\nplace(photo | trim(0s, 1s) | transform(scale=0.3, pos=(0.85, 0.2)), at=2s, track=\"V3\")",
    );
    assert!(said.contains("transparent"), "{said}");
    export(&mut e, "out.mp4", None);
    let out = dir.join("out.mp4");
    let f = frame(&e, &out, 10);
    // The logo, fitted into the frame (180x180) at half: 90x90 in the middle, x 115..205.
    near(f.get(130, 60), [254, 0, 0], 3, "the opaque half");
    near(
        f.get(190, 60),
        TEAL,
        3,
        "the photo through the transparent half",
    );
    // Within 3: `extract_frame` reads colours 1 to 3 levels dark.
    near(f.get(40, 22), ORANGE, 3, "the photo beside the logo");
    // On V1 the transparent half is black.
    let f = frame(&e, &out, 75);
    near(f.get(100, 90), [254, 0, 0], 3, "the opaque half on V1");
    near(f.get(200, 90), [0, 0, 0], 3, "the transparent half on V1");
    // A picture laid over it keeps its colours (FFmpeg 8 and later laid pictures 16 levels too
    // dark over a premultiplied one).
    near(
        f.get(240, 20),
        ORANGE,
        3,
        "a photo over the transparent one on V1",
    );
    // A reopened project renders the same; the pictures were prepared once.
    drop(e);
    let mut e = engine(&dir, Some("p.cinecut"));
    let json = std::fs::read_to_string(dir.join("p.cinecut")).unwrap();
    assert!(
        json.contains("\"version\": 4") && json.contains("\"picture\""),
        "{json}"
    );
    export(&mut e, "again.mp4", None);
    for k in [10, 75] {
        let d = mean_diff(&frame(&e, &out, k), &frame(&e, &dir.join("again.mp4"), k));
        assert!(d < 0.01, "frame {k} after reopening: {d:.3}");
    }
    let stills = std::fs::read_dir(dir.join(".cache/v1/stills"))
        .unwrap()
        .count();
    assert_eq!(stills, 2, "one prepared copy per picture");
}

#[test]
fn parts_of_a_film_of_pictures_have_the_frames_of_the_whole() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-parts");
    quarters(&dir, "a.png", &[]);
    // Smooth pictures: two encodings of sharp edges differ more than a part boundary may.
    picture(
        &dir,
        "b.png",
        "gradients=s=480x270:c0=0x204080:c1=0xC0A060:x0=0:y0=0:x1=480:y1=270:n=2",
        &[],
    );
    picture(
        &dir,
        "c.jpg",
        "gradients=s=270x480:c0=0xE0E0E0:c1=0x406020:x0=0:y0=0:x1=0:y1=480:n=2",
        &["-q:v", "2"],
    );
    let mut e = engine(&dir, None);
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\na = load(\"a.png\")\nb = load(\"b.png\")\nc = load(\"c.jpg\")\ntimeline(a | trim(0s, 1s), dissolve(0.5s), b | trim(0s, 1s), c | trim(0s, 1s) | fade_in(0.5s), a | trim(0s, 1s), b | trim(0s, 1s))\nplace(c | trim(0s, 3s) | transform(scale=0.3, pos=(0.8, 0.3)), at=0.5s)\nplace(b | trim(0s, 3s) | transform(scale=[(0s, 0.2), (3s, 0.4)], pos=[(0s, (0.2, 0.7)), (3s, (0.3, 0.6))]), at=1s, track=\"V3\")",
    );
    export(&mut e, "whole.mp4", None);
    e.set_render_input_limit(3);
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("split.mp4".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    assert!(r.data["parts"].as_u64().unwrap() >= 3, "{}", r.data);
    for k in (0..135).step_by(7) {
        let d = mean_diff(
            &frame(&e, &dir.join("whole.mp4"), k),
            &frame(&e, &dir.join("split.mp4"), k),
        );
        let b = block_diff(
            &frame(&e, &dir.join("whole.mp4"), k),
            &frame(&e, &dir.join("split.mp4"), k),
        );
        assert!(d < 1.0 && b < 6.0, "frame {k}: {d:.2}, a block {b:.2}");
    }
    // A range from inside the moving overlay continues it.
    export(&mut e, "range.mp4", Some(("50f", "100f")));
    for k in [0, 13, 49] {
        let d = mean_diff(
            &frame(&e, &dir.join("whole.mp4"), 50 + k),
            &frame(&e, &dir.join("range.mp4"), k),
        );
        let b = block_diff(
            &frame(&e, &dir.join("whole.mp4"), 50 + k),
            &frame(&e, &dir.join("range.mp4"), k),
        );
        assert!(
            d < 1.0 && b < 6.0,
            "frame {} in a range from frame 50: {d:.2}, a block {b:.2}",
            50 + k
        );
    }
}

#[test]
fn a_picture_is_watched_inspected_and_analysed_as_one_frame() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-watch");
    quarters(&dir, "photo.png", &[]);
    let mut e = engine(&dir, None);
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\nphoto = load(\"photo.png\")\nshort = photo | trim(0s, 2s)\ntimeline(short)",
    );
    let c = CancelToken::new();
    let watch = |e: &mut Engine, v: serde_json::Value| {
        let req: cinecut_engine::WatchReq = serde_json::from_value(v).unwrap();
        e.watch(&req, &c)
    };
    // A sheet of a picture is one frame, at its colours.
    let r = watch(&mut e, json!({"target": "photo", "format": "png"}));
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("640x360 upright"), "{}", r.text);
    assert_eq!(r.images.len(), 1);
    let r = watch(
        &mut e,
        json!({"target": "short", "mode": "frames", "times": ["1s"], "format": "png", "size": 320}),
    );
    assert!(r.ok, "{}", r.text);
    let png = dir.join("seen.png");
    std::fs::write(&png, &r.images[0].data).unwrap();
    let f = extract_frame(
        e.backend().unwrap(),
        &png,
        cinecut_model::Time::ZERO,
        320,
        180,
        &c,
    )
    .unwrap();
    near(f.get(40, 120), GREY, 2, "watched grey");
    let r = watch(&mut e, json!({"target": "short", "mode": "audio"}));
    assert!(
        !r.ok && r.text.contains("is a picture and has no sound"),
        "{}",
        r.text
    );
    // Inspect says what it is; analysis is one shot that does not move.
    let r = e.inspect(
        &InspectReq {
            q: Some("asset".into()),
            id: Some("photo".into()),
            analyze: true,
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.contains("picture png 640x360 upright") && r.text.contains("#1 00:00.000-00:05.000"),
        "{}",
        r.text
    );
    assert!(r.text.contains("motion 0.0"), "{}", r.text);
    let r = e.inspect(
        &InspectReq {
            q: Some("status".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.text.contains("1 assets (1 picture)"), "{}", r.text);
}

/// The centre of the dark pixels of `f` (weighted by darkness), in pixels.
fn centroid(f: &Image) -> [f64; 2] {
    let (mut sx, mut sy, mut sw) = (0.0, 0.0, 0.0);
    for y in 0..f.h {
        for x in 0..f.w {
            let [r, g, b] = f.get(x, y);
            let dark = 255.0 - (f64::from(r) + f64::from(g) + f64::from(b)) / 3.0;
            if dark > 8.0 {
                sx += dark * (f64::from(x) + 0.5);
                sy += dark * (f64::from(y) + 0.5);
                sw += dark;
            }
        }
    }
    [sx / sw, sy / sw]
}

/// Standard deviation of the brightness of `f` in the rect `[x0, x1) x [y0, y1)`.
fn contrast(f: &Image, (x0, x1): (u32, u32), (y0, y1): (u32, u32)) -> f64 {
    let v: Vec<f64> = (y0..y1)
        .flat_map(|y| (x0..x1).map(move |x| (x, y)))
        .map(|(x, y)| {
            let [r, g, b] = f.get(x, y);
            (f64::from(r) + f64::from(g) + f64::from(b)) / 3.0
        })
        .collect();
    let m = v.iter().sum::<f64>() / v.len() as f64;
    (v.iter().map(|a| (a - m) * (a - m)).sum::<f64>() / v.len() as f64).sqrt()
}

#[test]
fn a_zoom_into_a_photo_shows_its_own_detail_and_moves_without_steps() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-zoom");
    // Twice the frame: stripes one pixel wide, which the frame's size cannot hold, and a disc.
    picture(
        &dir,
        "stripes.png",
        "color=c=white:s=640x360,format=gray,geq=lum='255*mod(X\\,2)'",
        &[],
    );
    picture(
        &dir,
        "disc.png",
        "color=c=white:s=640x360,format=gray,geq=lum='if(lt(hypot(X-450\\,Y-100)\\,40)\\,0\\,255)'",
        &[],
    );
    let mut e = engine(&dir, None);
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\nstripes = load(\"stripes.png\")\ndisc = load(\"disc.png\")\neffect close(s=2) {\n  picture | transform(scale=s)\n}\neffect slow(to=1.25) {\n  picture | transform(scale=lerp(1, to, p))\n}\ntimeline(stripes | trim(0s, 1s), stripes | trim(0s, 1s) | close(), disc | trim(0s, 2s) | slow())",
    );
    export(&mut e, "out.mp4", None);
    let out = dir.join("out.mp4");
    // Fitted into the frame the stripes are grey; twice as large they are the photo's own.
    let wide = contrast(&frame(&e, &out, 15), (100, 220), (60, 120));
    let close = contrast(&frame(&e, &out, 45), (100, 220), (60, 120));
    assert!(wide < 10.0, "fitted: {wide:.1}");
    assert!(close > 80.0, "at twice the size: {close:.1}");
    // The disc's centre (65 px right of the frame's at scale 1) moves by the same amount every
    // frame, 65 x 0.25 / 59 = 0.275 px: no steps.
    let xs: Vec<f64> = (60..120)
        .map(|k| centroid(&frame(&e, &out, k))[0])
        .collect();
    let steps: Vec<f64> = xs.windows(2).map(|w| w[1] - w[0]).collect();
    let mean = steps.iter().sum::<f64>() / steps.len() as f64;
    let worst = steps.iter().map(|d| (d - mean).abs()).fold(0.0, f64::max);
    eprintln!("disc: step {mean:.4} px, worst deviation {worst:.4} px");
    assert!((mean - 0.275).abs() < 0.01, "mean step {mean:.3}");
    assert!(worst < 0.08, "steps {steps:?}");
}

#[test]
fn keys_of_a_photo_on_an_overlay_move_it_without_steps() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-overlay-keys");
    picture(
        &dir,
        "disc.png",
        "color=c=white:s=640x360,format=gray,geq=lum='if(lt(hypot(X-450\\,Y-100)\\,40)\\,0\\,255)'",
        &[],
    );
    picture(&dir, "white.png", "color=c=white:s=64x36", &[]);
    let mut e = engine(&dir, None);
    // A slow zoom and a slow pan of the photo on V2, over white.
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\ndisc = load(\"disc.png\")\nwhite = load(\"white.png\")\ntimeline(white | trim(0s, 4s))\nplace(disc | trim(0s, 2s) | transform(scale=[(0s, 1), (2s, 1.25)]), at=0s)\nplace(disc | trim(0s, 2s) | transform(scale=0.5, pos=[(0s, (0.3, 0.5)), (2s, (0.4, 0.5))]), at=2s)",
    );
    export(&mut e, "out.mp4", None);
    let out = dir.join("out.mp4");
    for (what, from, want) in [("zoom", 0, 65.0 * 0.25 / 60.0), ("pan", 60, 32.0 / 60.0)] {
        let xs: Vec<f64> = (from + 1..from + 59)
            .map(|k| centroid(&frame(&e, &out, k))[0])
            .collect();
        let steps: Vec<f64> = xs.windows(2).map(|w| w[1] - w[0]).collect();
        let mean = steps.iter().sum::<f64>() / steps.len() as f64;
        let worst = steps.iter().map(|d| (d - mean).abs()).fold(0.0, f64::max);
        eprintln!("{what}: step {mean:.4} px (want {want:.4}), worst deviation {worst:.4} px");
        assert!((mean - want).abs() < 0.02, "{what}: mean step {mean:.3}");
        assert!(worst < 0.08, "{what}: steps {steps:.3?}");
    }
}

#[test]
fn a_dissolve_between_two_photos_mixes_them() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-dissolve");
    picture(&dir, "orange.png", "color=c=0xC86432:s=640x360", &[]);
    picture(
        &dir,
        "teal.jpg",
        "color=c=0x3296A0:s=360x640",
        &["-q:v", "2"],
    );
    let mut e = engine(&dir, None);
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\na = load(\"orange.png\")\nb = load(\"teal.jpg\")\ntimeline(a | trim(0s, 2s), dissolve(1s), b | trim(0s, 2s))",
    );
    export(&mut e, "out.mp4", None);
    let out = dir.join("out.mp4");
    let teal = source_rgb(&dir.join("teal.jpg"), (180, 320));
    // The upright portrait photo is fitted between bars; the middle of the dissolve is half of
    // each where both are, half of the orange over the bars beside it.
    let f = frame(&e, &out, 45);
    let mid: [u8; 3] =
        std::array::from_fn(|i| ((u16::from(ORANGE[i]) + u16::from(teal[i])) / 2) as u8);
    near(f.get(160, 90), mid, 3, "half of each");
    let half: [u8; 3] = ORANGE.map(|c| c / 2);
    near(f.get(20, 90), half, 3, "half of the orange over the bars");
    near(
        frame(&e, &out, 80).get(160, 90),
        teal,
        3,
        "the teal photo after it",
    );
}

#[test]
fn drawings_show_pictures_larger_than_they_take_from_a_prepared_copy() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-image");
    // 6000x4000: more pixels than drawings take as they are (4096 x 4096).
    picture(
        &dir,
        "big.png",
        "color=c=0xC86432:s=3000x2000[a];color=c=0x3296A0:s=3000x2000[b];color=c=0x808080:s=3000x2000[c];color=c=0xFFFFFF:s=3000x2000[d];[a][b]hstack[t];[c][d]hstack[u];[t][u]vstack",
        &[],
    );
    // The same at 600x400, which drawings take as it is.
    let st = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(dir.join("big.png"))
        .args(["-vf", "scale=600:400", "-pix_fmt", "rgb24"])
        .arg(dir.join("small.png"))
        .status()
        .unwrap();
    assert!(st.success());
    let mut e = engine(&dir, None);
    let svg = "\"\"\"<svg viewBox=\"0 0 {w} {h}\"><image href=\"{img}\" width=\"{w}\" height=\"{h}\"/></svg>\"\"\"";
    eval(
        &mut e,
        &format!(
            "project(fps=30, size=(300,200))\nbig = draw({svg}, dur=1s, img=image(\"big.png\"))\nsmall = draw({svg}, dur=1s, img=image(\"small.png\"))\ntimeline(big, small)"
        ),
    );
    export(&mut e, "out.mp4", None);
    let at = |k: i64| {
        let t = Rate::fps(30).frames_to_time(k);
        extract_frame(
            e.backend().unwrap(),
            &dir.join("out.mp4"),
            t,
            300,
            200,
            &CancelToken::new(),
        )
        .unwrap()
    };
    let (big, small) = (at(10), at(40));
    for (x, y) in [(75, 50), (225, 50), (75, 150), (225, 150)] {
        near(
            big.get(x, y),
            small.get(x, y),
            1,
            &format!("the large picture at {x},{y}"),
        );
    }
    let stills = std::fs::read_dir(dir.join(".cache/v1/stills"))
        .unwrap()
        .count();
    assert_eq!(stills, 1, "one prepared copy");
}

#[test]
fn pictures_go_to_otio_fcpxml_and_edl_as_stills() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-interchange");
    quarters(&dir, "photo.png", &[]);
    let mut e = engine(&dir, None);
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\nphoto = load(\"photo.png\")\ntimeline(photo | trim(0s, 2s), photo | trim(0s, 7s))\nplace(photo | trim(0s, 1s), at=1s)",
    );
    for kind in ["otio", "fcpxml", "edl"] {
        let out = format!("film.{kind}");
        let r = e.export(
            &ExportReq {
                kind: Some(kind.into()),
                out: Some(out.clone()),
                ..Default::default()
            },
            &CancelToken::new(),
        );
        assert!(r.ok, "{kind}: {}", r.text);
        let text = std::fs::read_to_string(dir.join(&out)).unwrap();
        match kind {
            "otio" => {
                let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                let clips = &v["tracks"]["children"][0]["children"];
                let refs = &clips[1]["media_references"]["DEFAULT_MEDIA"];
                assert!(
                    refs["target_url"].as_str().unwrap().ends_with("photo.png"),
                    "{refs}"
                );
                assert!(
                    refs["available_range"].is_null(),
                    "no length of its own: {refs}"
                );
                // 7 s of a picture, longer than the 5 s a clip of it lasts untrimmed.
                assert_eq!(clips[1]["source_range"]["duration"]["value"], json!(210.0));
            }
            "fcpxml" => {
                assert!(text.contains("<format id=\"r2f\" name=\"FFVideoFormatRateUndefined\" width=\"640\" height=\"360\"/>"), "{text}");
                assert!(
                    text.contains("duration=\"0s\" hasVideo=\"1\" format=\"r2f\""),
                    "{text}"
                );
                assert!(text.contains("<video ref=\"r2\" name=\"clip_2\" offset=\"2s\" start=\"0s\" duration=\"7s\"></video>"), "{text}");
                assert!(text.contains("<video ref=\"r2\" lane=\"1\""), "{text}");
                assert!(!text.contains("<asset-clip"), "{text}");
            }
            _ => {
                assert!(text.contains("* FROM CLIP NAME: photo.png"), "{text}");
                assert!(
                    text.contains("00:00:00:00 00:00:07:00 01:00:02:00 01:00:09:00"),
                    "{text}"
                );
            }
        }
    }
}

/// The box of the pixels further than 40 levels from `bg`: (x0, y0, x1, y1), ends included.
fn bbox(f: &Image, bg: [u8; 3]) -> (u32, u32, u32, u32) {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..f.h {
        for x in 0..f.w {
            let p = f.get(x, y);
            if (0..3).any(|i| p[i].abs_diff(bg[i]) > 40) {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            }
        }
    }
    (x0, y0, x1, y1)
}

#[test]
fn a_key_on_a_photo_overlay_does_not_make_it_jump() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-rest");
    quarters(&dir, "photo.png", &[]);
    picture(&dir, "black.png", "color=c=black:s=64x36", &[]);
    let mut e = engine(&dir, None);
    // The same overlay twice: placed by FFmpeg (no keys), then by the painter (keys that hold
    // the same values).
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\nphoto = load(\"photo.png\")\nblack = load(\"black.png\")\ntimeline(black | trim(0s, 2s))\nplace(photo | trim(0s, 1s) | transform(scale=0.47, pos=(0.31, 0.43)), at=0s)\nplace(photo | trim(0s, 1s) | transform(scale=[(0s, 0.47), (1s, 0.47)], pos=[(0s, (0.31, 0.43)), (1s, (0.31, 0.43))]), at=1s)",
    );
    export(&mut e, "out.mp4", None);
    let out = dir.join("out.mp4");
    let (still, keyed) = (frame(&e, &out, 15), frame(&e, &out, 45));
    let (a, b) = (bbox(&still, [0; 3]), bbox(&keyed, [0; 3]));
    // Where it lies: the middle of what it covers, weighted by brightness (the same colours).
    let middle = |f: &Image| {
        let (mut sx, mut sy, mut sw) = (0.0, 0.0, 0.0);
        for y in 0..f.h {
            for x in 0..f.w {
                let w = f64::from(f.get(x, y).into_iter().max().unwrap_or(0));
                sx += w * (f64::from(x) + 0.5);
                sy += w * (f64::from(y) + 0.5);
                sw += w;
            }
        }
        [sx / sw, sy / sw]
    };
    let (ma, mb) = (middle(&still), middle(&keyed));
    eprintln!("without keys {a:?} {ma:.2?}, with keys {b:?} {mb:.2?}");
    // FFmpeg rounds the size and the corner to even pixels, the painter does not: within a pixel.
    assert!(
        (ma[0] - mb[0]).abs() <= 1.0 && (ma[1] - mb[1]).abs() <= 1.0,
        "{ma:?} {mb:?}"
    );
    for (p, q) in [(a.0, b.0), (a.1, b.1), (a.2, b.2), (a.3, b.3)] {
        assert!(p.abs_diff(q) <= 2, "without keys {a:?}, with keys {b:?}");
    }
    // The middle of each quarter: the same colour.
    let (cx, cy) = ((a.0 + a.2) / 2, (a.1 + a.3) / 2);
    let (qw, qh) = ((a.2 - a.0) / 4, (a.3 - a.1) / 4);
    for (x, y) in [
        (cx - qw, cy - qh),
        (cx + qw, cy - qh),
        (cx - qw, cy + qh),
        (cx + qw, cy + qh),
    ] {
        near(keyed.get(x, y), still.get(x, y), 2, &format!("at {x},{y}"));
    }
}

#[test]
fn a_picture_is_prepared_at_what_its_clips_can_show() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-sizes");
    // 1500x1000 pictures in a 320x180 film: covering it, 270x180 of them is 320x213.
    picture(&dir, "plain.png", "color=c=0xC86432:s=1500x1000", &[]);
    picture(&dir, "big.png", "color=c=0x3296A0:s=1500x1000", &[]);
    picture(&dir, "keyed.png", "color=c=0x808080:s=1500x1000", &[]);
    // Stripes 2 px wide: grey 40 and 215.
    picture(
        &dir,
        "stripes.png",
        "color=c=black:s=1500x1000,format=gray,geq=lum='if(lt(mod(X\\,4)\\,2)\\,40\\,215)'",
        &[],
    );
    let mut e = engine(&dir, None);
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\nplain = load(\"plain.png\")\nbig = load(\"big.png\")\nkeyed = load(\"keyed.png\")\nstripes = load(\"stripes.png\")\ntimeline(plain | trim(0s, 3s))\nplace(big | trim(0s, 1s) | transform(scale=4), at=0s)\nplace(keyed | trim(0s, 1s) | transform(scale=[(0s, 1), (1s, 3)]), at=1s)\nplace(stripes | trim(0s, 1s) | transform(crop=(0.4, 0.4, 0.4, 0.4)), at=2s)",
    );
    export(&mut e, "out.mp4", None);
    let mut sizes: Vec<(u32, u32)> = std::fs::read_dir(dir.join(".cache/v1/stills"))
        .unwrap()
        .map(|f| {
            let name = f.unwrap().file_name().to_string_lossy().into_owned();
            // <fingerprint>-<w>x<h>-p<version>.png
            let dims = name.rsplit('-').nth(1).unwrap().to_string();
            let (w, h) = dims.split_once('x').unwrap();
            (w.parse().unwrap(), h.parse().unwrap())
        })
        .collect();
    sizes.sort();
    // plain on V1: twice the frame covered, 640x427. big at scale 4 and keyed up to 3: four
    // times, 1280x854. stripes, a fifth of each side left by the crop: five times, so eight,
    // which the picture itself is smaller than.
    assert_eq!(
        sizes,
        vec![(640, 427), (1280, 854), (1280, 854), (1500, 1000)],
        "{sizes:?}"
    );
    // The stripes are shown (the crop is 300x200 of the picture, 270x180 in the film: 0.9 of a
    // pixel of the picture per pixel of the film), and a range shows the frames of the whole.
    let out = dir.join("out.mp4");
    let f = frame(&e, &out, 75);
    let c = contrast(&f, (100, 220), (40, 140));
    assert!(c > 30.0, "stripes: contrast {c:.1}");
    export(&mut e, "range.mp4", Some(("2.2s", "2.8s")));
    let part = frame(&e, &dir.join("range.mp4"), 9);
    // Stripes of one pixel and a half are where encoding differs most: compare blocks of 16x16 pixels.
    let (d, b) = (mean_diff(&f, &part), block_diff(&f, &part));
    let c2 = contrast(&part, (100, 220), (40, 140));
    eprintln!("frame 75, whole against range: mean {d:.2}, blocks {b:.2}, contrast {c:.1} {c2:.1}");
    assert!(
        b < 6.0 && (c - c2).abs() < 5.0,
        "frame 75 in a range from frame 66: {d:.2} {b:.2}"
    );
}

/// The quarters of the HEIC test pictures (`cinecut-media/tests/data/stills/make.py`, which made
/// them with macOS's sips): top left, top right, bottom left, bottom right, as stored.
const QUAD: [[u8; 3]; 4] = [[220, 40, 40], [40, 200, 60], [40, 60, 220], [230, 230, 230]];

/// Which stored quarter is seen top left, top right, bottom left and bottom right under EXIF
/// orientation `n` (TIFF 6.0: where the 0th row and the 0th column go).
fn seen(n: u16) -> [usize; 4] {
    match n {
        1 => [0, 1, 2, 3],
        2 => [1, 0, 3, 2],
        3 => [3, 2, 1, 0],
        4 => [2, 3, 0, 1],
        5 => [0, 2, 1, 3],
        6 => [2, 0, 3, 1],
        7 => [3, 1, 2, 0],
        8 => [1, 3, 0, 2],
        _ => unreachable!(),
    }
}

/// The middles of the quarters of the box `b` (as `bbox` gives it).
fn quarter_middles(b: (u32, u32, u32, u32)) -> [(u32, u32); 4] {
    let (x0, y0, x1, y1) = b;
    let (qx, qy) = ((x1 + 1 - x0) / 4, (y1 + 1 - y0) / 4);
    [
        (x0 + qx, y0 + qy),
        (x1 - qx, y0 + qy),
        (x0 + qx, y1 - qy),
        (x1 - qx, y1 - qy),
    ]
}

/// What `f` shows apart from black is a picture of the four quarters `want`, `size` pixels
/// large (within two).
fn shows_quarters(f: &Image, want: [[u8; 3]; 4], size: (u32, u32), tol: u8, what: &str) {
    let b = bbox(f, [0; 3]);
    let (w, h) = (b.2 + 1 - b.0, b.3 + 1 - b.1);
    assert!(
        w.abs_diff(size.0) <= 2 && h.abs_diff(size.1) <= 2,
        "{what}: {w}x{h} at {b:?}, not {}x{}",
        size.0,
        size.1
    );
    for (k, (x, y)) in quarter_middles(b).into_iter().enumerate() {
        near(f.get(x, y), want[k], tol, &format!("{what}, quarter {k}"));
    }
}

/// The colours seen of a picture of `QUAD` stored under orientation `n`.
fn turned(n: u16) -> [[u8; 3]; 4] {
    seen(n).map(|q| QUAD[q])
}

#[test]
fn turned_and_heic_pictures_go_through_the_whole_engine() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-heic");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cinecut-media/tests/data/stills");
    let mut names: Vec<String> = (1..=8).map(|n| format!("o{n}.heic")).collect();
    names.extend(["grid.heic", "alpha.heic", "p3.heic", "ten.heic"].map(String::from));
    for n in &names {
        std::fs::copy(data.join(n), dir.join(n)).unwrap();
    }
    picture(&dir, "black.png", "color=c=black:s=64x36", &[]);
    picture(&dir, "white.png", "color=c=white:s=64x36", &[]);
    let mut e = engine(&dir, None);
    let said = eval(
        &mut e,
        "project(fps=30, size=(320,180))\no1 = load(\"o1.heic\")\no2 = load(\"o2.heic\")\no3 = load(\"o3.heic\")\no4 = load(\"o4.heic\")\no5 = load(\"o5.heic\")\no6 = load(\"o6.heic\")\no7 = load(\"o7.heic\")\no8 = load(\"o8.heic\")\ngrid = load(\"grid.heic\")\nalpha = load(\"alpha.heic\")\np3 = load(\"p3.heic\")\nten = load(\"ten.heic\")\nblack = load(\"black.png\")\nwhite = load(\"white.png\")",
    );
    assert!(
        said.contains("'o6' is a picture (heic 64x96)")
            && said.contains("'o3' is a picture (heic 96x64)")
            && said.contains("'alpha' is a picture (heic 600x100, transparent)"),
        "{said}"
    );
    // V1: the eight orientations, the grid, 10 bits, Display P3 and alpha (each a second); then
    // the turned picture zoomed by an effect, black under two overlays, white under the
    // transparent one, and two drawings of image().
    let svg = "\"\"\"<svg viewBox=\"0 0 {w} {h}\"><image href=\"{img}\" width=\"{w}\" height=\"{h}\"/></svg>\"\"\"";
    eval(
        &mut e,
        &format!(
            "effect close(s=2) {{\n  picture | transform(scale=s)\n}}\nturned = o6 | trim(0s, 1s)\nshown = draw({svg}, dur=1s, img=image(\"o6.heic\"))\nshown_p3 = draw({svg}, dur=1s, img=image(\"p3.heic\"))\ntimeline(o1 | trim(0s, 1s), o2 | trim(0s, 1s), o3 | trim(0s, 1s), o4 | trim(0s, 1s), o5 | trim(0s, 1s), turned, o7 | trim(0s, 1s), o8 | trim(0s, 1s), grid | trim(0s, 1s), ten | trim(0s, 1s), p3 | trim(0s, 1s), alpha | trim(0s, 1s), o6 | trim(0s, 1s) | close(), black | trim(0s, 2s), white | trim(0s, 1s), shown, shown_p3)\nplace(o6 | trim(0s, 1s) | transform(scale=[(0s, 0.5), (1s, 0.6)]), at=13s)\nplace(o6 | trim(0s, 1s) | transform(crop=(0.5, 0, 0, 0)), at=14s)\nplace(alpha | trim(0s, 1s), at=15s)"
        ),
    );
    export(&mut e, "out.mp4", None);
    let out = dir.join("out.mp4");
    let at = |s: i64| frame(&e, &out, s * 30 + 15);
    // Fitted into 320x180: a picture stored 96x64 is 270x180, one turned a quarter 120x180.
    for n in 1..=8u16 {
        let size = if n >= 5 { (120, 180) } else { (270, 180) };
        shows_quarters(
            &at(i64::from(n) - 1),
            turned(n),
            size,
            8,
            &format!("o{n}.heic"),
        );
    }
    shows_quarters(&at(8), QUAD, (320, 174), 8, "grid.heic");
    shows_quarters(&at(9), QUAD, (270, 180), 8, "ten.heic");
    shows_quarters(&at(10), QUAD, (270, 180), 8, "p3.heic in sRGB");
    // Alpha (the quarters 255, 128, 64 and 0) over black on V1: 320x54 at y 63.
    let f = at(11);
    for (k, (x, y), a) in [
        (0, (80, 76), 255u16),
        (1, (240, 76), 128),
        (2, (80, 103), 64),
        (3, (240, 103), 0),
    ] {
        let want = QUAD[k].map(|c| (u16::from(c) * a / 255) as u8);
        near(
            f.get(x, y),
            want,
            8,
            &format!("alpha.heic over black, quarter {k}"),
        );
    }
    // An effect painting the turned picture at twice its size: 240x360 about the middle, so the
    // middles of the frame's quarters show the picture's quarters.
    let f = at(12);
    for (k, (x, y)) in [(100, 45), (220, 45), (100, 135), (220, 135)]
        .into_iter()
        .enumerate()
    {
        near(
            f.get(x, y),
            turned(6)[k],
            8,
            &format!("o6 in an effect, quarter {k}"),
        );
    }
    // An overlay with keys on its scale (placed by the painter): half of 120x180 at 13.5 s.
    shows_quarters(
        &at(13),
        turned(6),
        (66, 99),
        8,
        "o6 on an overlay with keys",
    );
    // A crop of the right half counts from the upright picture: its top right and bottom
    // right quarters (red and green), 60x180; the stored picture's right half would be green
    // and white.
    let f = at(14);
    let b = bbox(&f, [0; 3]);
    assert!(
        (b.2 + 1 - b.0).abs_diff(60) <= 2 && (b.3 + 1 - b.1).abs_diff(180) <= 2,
        "the cropped overlay: {b:?}"
    );
    let x = (b.0 + b.2) / 2;
    let t = turned(6);
    near(f.get(x, 45), t[1], 8, "the crop's top");
    near(f.get(x, 135), t[3], 8, "the crop's bottom");
    // The transparent picture on an overlay over white.
    let f = at(15);
    for (k, (x, y), a) in [
        (0, (80, 76), 255u16),
        (1, (240, 76), 128),
        (2, (80, 103), 64),
        (3, (240, 103), 0),
    ] {
        let want = QUAD[k].map(|c| ((u16::from(c) * a + 255 * (255 - a)) / 255) as u8);
        near(
            f.get(x, y),
            want,
            8,
            &format!("alpha.heic over white, quarter {k}"),
        );
    }
    // image() draws the turned picture upright and the Display P3 one in sRGB.
    shows_quarters(&at(16), turned(6), (120, 180), 8, "o6.heic in image()");
    shows_quarters(&at(17), QUAD, (270, 180), 8, "p3.heic in image()");

    // Watched: upright, at its colours.
    let c = CancelToken::new();
    let req: cinecut_engine::WatchReq = serde_json::from_value(
        json!({"target": "turned", "mode": "frames", "times": ["0.5s"], "format": "png", "size": 320}),
    )
    .unwrap();
    let r = e.watch(&req, &c);
    assert!(r.ok, "{}", r.text);
    let png = dir.join("seen.png");
    std::fs::write(&png, &r.images[0].data).unwrap();
    // At its own size (watch does not enlarge a picture).
    let f = extract_frame(
        e.backend().unwrap(),
        &png,
        cinecut_model::Time::ZERO,
        64,
        96,
        &c,
    )
    .unwrap();
    // Below the caption at its top.
    for (k, (x, y)) in [(16, 40), (48, 40), (16, 72), (48, 72)]
        .into_iter()
        .enumerate()
    {
        near(
            f.get(x, y),
            turned(6)[k],
            8,
            &format!("o6.heic watched, quarter {k}"),
        );
    }
    // Inspected and analysed by its upright size, its profile named.
    for (id, says) in [
        ("o6", "picture heic 64x96 upright"),
        ("p3", "picture heic 96x64 upright, Display P3 (test)"),
    ] {
        let r = e.inspect(
            &InspectReq {
                q: Some("asset".into()),
                id: Some(id.into()),
                analyze: true,
                ..Default::default()
            },
            &c,
        );
        assert!(r.ok, "{}", r.text);
        assert!(
            r.text.contains(says) && r.text.contains("motion 0.0"),
            "{}",
            r.text
        );
    }
}

/// sRGB's colorants (red, green, blue; D50) as the most common sRGB profile, `sRGB
/// IEC61966-2.1`, states them: to four places.
const SRGB_D50: [[f64; 3]; 3] = [
    [0.4361, 0.2225, 0.0139],
    [0.3851, 0.7169, 0.0971],
    [0.1431, 0.0606, 0.7141],
];

/// Display P3's colorants (the same way, as `make.py` computes them).
const P3_D50: [[f64; 3]; 3] = [
    [0.515_102, 0.241_182, -0.001_050],
    [0.291_965, 0.692_236, 0.041_882],
    [0.157_153, 0.066_582, 0.784_378],
];

/// An ICC display profile (version 4.3, RGB, matrix and sRGB's curve, no date, maker or device)
/// named `name`, of colorants `xyz`: what `cinecut-media/tests/data/stills/make.py` writes.
fn icc_profile(name: &str, xyz: [[f64; 3]; 3]) -> Vec<u8> {
    let s15 = |v: f64| ((v * 65536.0).round() as i32).to_be_bytes();
    let xyz_tag = |v: [f64; 3]| {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        v.iter().for_each(|&c| t.extend_from_slice(&s15(c)));
        t
    };
    let text: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut desc = b"mluc\0\0\0\0\0\0\0\x01\0\0\0\x0cenUS".to_vec();
    desc.extend_from_slice(&(text.len() as u32).to_be_bytes());
    desc.extend_from_slice(&28u32.to_be_bytes());
    desc.extend_from_slice(&text);
    let mut curve = b"para\0\0\0\0\0\x03\0\0".to_vec();
    for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
        curve.extend_from_slice(&s15(v));
    }
    let d50 = [0.9642, 1.0, 0.8249];
    let tags = [
        (*b"desc", desc),
        (*b"wtpt", xyz_tag(d50)),
        (*b"rXYZ", xyz_tag(xyz[0])),
        (*b"gXYZ", xyz_tag(xyz[1])),
        (*b"bXYZ", xyz_tag(xyz[2])),
        (*b"rTRC", curve.clone()),
        (*b"gTRC", curve.clone()),
        (*b"bTRC", curve),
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
    p.extend_from_slice(&[4, 0x30, 0, 0]);
    p.extend_from_slice(b"mntrRGB XYZ ");
    p.extend_from_slice(&[0; 12]);
    p.extend_from_slice(b"acsp");
    p.extend_from_slice(&[0; 28]);
    d50.iter().for_each(|&v| p.extend_from_slice(&s15(v)));
    p.extend_from_slice(&[0; 48]);
    p.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    p.extend_from_slice(&table);
    p.extend_from_slice(&body);
    p
}

/// CRC-32 of PNG chunks.
fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= u32::from(b);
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

/// `data` as a zlib stream of stored (not compressed) blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = data.chunks(65535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let n = b.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &v in data {
        a = (a + u32::from(v)) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    z
}

/// The PNG or JPEG file at `path` with the ICC profile `icc` embedded (PNG: an `iCCP` chunk
/// after the header; JPEG: an `APP2` segment after JFIF's `APP0`).
fn with_profile(path: &Path, icc: &[u8]) {
    let d = std::fs::read(path).unwrap();
    let out = if d.starts_with(b"\x89PNG") {
        let mut body = b"ICC\0\0".to_vec();
        body.extend_from_slice(&zlib_stored(icc));
        let mut chunk = (body.len() as u32).to_be_bytes().to_vec();
        let typed = [b"iCCP".as_slice(), &body].concat();
        chunk.extend_from_slice(&typed);
        chunk.extend_from_slice(&crc32(&typed).to_be_bytes());
        [&d[..33], &chunk, &d[33..]].concat()
    } else {
        let at = if d[2..4] == [0xFF, 0xE0] {
            4 + usize::from(u16::from_be_bytes([d[4], d[5]]))
        } else {
            2
        };
        let mut app2 = b"ICC_PROFILE\0\x01\x01".to_vec();
        app2.extend_from_slice(icc);
        let mut seg = vec![0xFF, 0xE2];
        seg.extend_from_slice(&(app2.len() as u16 + 2).to_be_bytes());
        seg.extend_from_slice(&app2);
        [&d[..at], &seg, &d[at..]].concat()
    };
    std::fs::write(path, out).unwrap();
}

/// The objects of `v` whose `path` ends with `name`, without `prepared`: what 0.7.0 wrote.
fn forget_prepared(v: &mut serde_json::Value, name: &str) -> usize {
    match v {
        serde_json::Value::Object(m) => {
            let mut n = 0;
            if m.get("path")
                .and_then(|p| p.as_str())
                .is_some_and(|p| p.ends_with(name))
            {
                n += usize::from(m.remove("prepared").is_some());
            }
            n + m
                .values_mut()
                .map(|x| forget_prepared(x, name))
                .sum::<usize>()
        }
        serde_json::Value::Array(a) => a.iter_mut().map(|x| forget_prepared(x, name)).sum(),
        _ => 0,
    }
}

/// The JPEG at `path` with an `APP1` segment stating EXIF orientation `n`, after its start.
fn with_orientation(path: &Path, n: u16) {
    let d = std::fs::read(path).unwrap();
    let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
    tiff.extend_from_slice(&n.to_be_bytes());
    tiff.extend_from_slice(&[0; 6]);
    let app1 = [b"Exif\0\0".as_slice(), &tiff].concat();
    let mut seg = vec![0xFF, 0xE1];
    seg.extend_from_slice(&(app1.len() as u16 + 2).to_be_bytes());
    seg.extend_from_slice(&app1);
    std::fs::write(path, [&d[..2], &seg, &d[2..]].concat()).unwrap();
}

#[test]
fn drawings_show_pictures_of_other_profiles_in_srgb() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("stills-profiles");
    // 64x64 of one colour, stored as values of Display P3 (PNG, JPEG) and of sRGB (PNG).
    let src = "color=c=0xC86432:s=64x64";
    let p3_png = picture(&dir, "p3.png", src, &["-pix_fmt", "rgb24"]);
    let p3_jpg = picture(&dir, "p3.jpg", src, &["-q:v", "1"]);
    let srgb_png = picture(&dir, "srgb.png", src, &["-pix_fmt", "rgb24"]);
    with_profile(&p3_png, &icc_profile("Display P3 (test)", P3_D50));
    with_profile(&p3_jpg, &icc_profile("Display P3 (test)", P3_D50));
    with_profile(&srgb_png, &icc_profile("sRGB (test)", SRGB_D50));
    let srgb_bytes = std::fs::read(&srgb_png).unwrap();
    // 64x32, orange on the left and teal on the right, held turned a quarter clockwise (EXIF 6):
    // upright 32x64, orange at the top.
    let turned = picture(
        &dir,
        "turned.jpg",
        "color=c=0xC86432:s=32x32[a];color=c=0x3296A0:s=32x32[b];[a][b]hstack",
        &["-q:v", "1"],
    );
    with_orientation(&turned, 6);

    let svg = "\"\"\"<svg viewBox=\"0 0 {w} {h}\"><image href=\"{img}\" width=\"{w}\" height=\"{h}\"/></svg>\"\"\"";
    let line = |id: &str, file: &str| format!("{id} = draw({svg}, dur=1s, img=image(\"{file}\"))");
    let mut e = engine(&dir, Some("p.cinecut"));
    eval(
        &mut e,
        &format!(
            "project(fps=30, size=(320,180))\n{}\n{}\n{}\n{}\ntimeline(a, b, c, d)",
            line("a", "p3.png"),
            line("b", "p3.jpg"),
            line("c", "srgb.png"),
            line("d", "turned.jpg")
        ),
    );
    let c = CancelToken::new();
    // A point of a drawing as watch draws it (a PNG, not encoded).
    let drawn_at = |e: &mut Engine, id: &str, (x, y): (u32, u32)| {
        let req: cinecut_engine::WatchReq = serde_json::from_value(
            json!({"target": id, "mode": "frames", "times": ["0.5s"], "format": "png", "size": 320}),
        )
        .unwrap();
        let r = e.watch(&req, &c);
        assert!(r.ok, "{}", r.text);
        let png = dir.join(format!("{id}.png"));
        std::fs::write(&png, &r.images[0].data).unwrap();
        extract_frame(
            e.backend().unwrap(),
            &png,
            cinecut_model::Time::ZERO,
            320,
            180,
            &c,
        )
        .unwrap()
        .get(x, y)
    };
    let drawn = |e: &mut Engine, id: &str| drawn_at(e, id, (160, 90));
    let b = e.backend().unwrap().clone();
    let read = |p: &Path| {
        let s = cinecut_media::still::read(&b, p, None, &c).unwrap();
        let i = ((32 * s.width + 32) * 4) as usize;
        [s.rgba[i], s.rgba[i + 1], s.rgba[i + 2]]
    };
    // The P3 files in sRGB (as the reader converts them, which its own tests hold to
    // ColorSync), far from the values stored.
    for (id, path) in [("a", &p3_png), ("b", &p3_jpg)] {
        let stored = source_rgb(path, (32, 32));
        let srgb = read(path);
        assert!(
            (0..3).any(|i| stored[i].abs_diff(srgb[i]) > 10),
            "{id}: stored {stored:?}, in sRGB {srgb:?}"
        );
        near(drawn(&mut e, id), srgb, 2, &format!("{id} drawn in sRGB"));
    }
    // A file with an sRGB profile: drawn as stored, from its own bytes (no copy), its
    // fingerprint the file's.
    near(drawn(&mut e, "c"), ORANGE, 1, "the sRGB file as stored");
    assert_eq!(std::fs::read(&srgb_png).unwrap(), srgb_bytes);
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("p.cinecut")).unwrap()).unwrap();
    let text = json.to_string();
    let fp = cinecut_media::probe::fingerprint(&srgb_png).unwrap();
    assert!(text.contains(&fp), "{text}");
    // The turned JPEG drawn upright (90x180 in the middle), from a copy.
    near(
        drawn_at(&mut e, "d", (160, 45)),
        ORANGE,
        4,
        "the turned JPEG's top",
    );
    near(
        drawn_at(&mut e, "d", (160, 135)),
        TEAL,
        4,
        "the turned JPEG's bottom",
    );
    assert_eq!(text.matches("\"prepared\":true").count(), 3, "{text}");
    let copies = std::fs::read_dir(dir.join(".cache/v1/stills"))
        .unwrap()
        .count();
    assert_eq!(copies, 3, "copies of the P3 files and the turned one only");

    // A project of 0.7.0 (nothing said of a copy) opens and draws the P3 file as it did, as if it
    // were sRGB; its export is fresh until the statement naming the file runs again.
    drop(e);
    let mut old = json;
    assert!(
        old["version"].as_u64() < Some(4),
        "no picture clips: the version of 0.7.0"
    );
    assert_eq!(forget_prepared(&mut old, "p3.png"), 1);
    std::fs::write(
        dir.join("p.cinecut"),
        serde_json::to_string_pretty(&old).unwrap(),
    )
    .unwrap();
    let mut e = engine(&dir, Some("p.cinecut"));
    near(
        drawn(&mut e, "a"),
        source_rgb(&p3_png, (32, 32)),
        2,
        "the 0.7.0 project's P3 file as stored",
    );
    export(&mut e, "out.mp4", None);
    let status = |e: &mut Engine| {
        e.inspect(
            &InspectReq {
                q: Some("status".into()),
                ..Default::default()
            },
            &CancelToken::new(),
        )
        .text
    };
    assert!(
        status(&mut e).contains("export: fresh (out.mp4"),
        "{}",
        status(&mut e)
    );
    eval(&mut e, &line("a", "p3.png"));
    assert!(
        status(&mut e).contains("export: stale (out.mp4"),
        "{}",
        status(&mut e)
    );
    near(
        drawn(&mut e, "a"),
        read(&p3_png),
        2,
        "drawn in sRGB once evaluated again",
    );
}
