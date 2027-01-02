//! `| deflicker()` against real FFmpeg: footage of a scene under light that pulses 100 times a
//! second, read line by line, is rendered as the same scene under steady light: on V1 and V2, at
//! other speeds and rates, under effects, cropped, 10-bit, filmed upright, from MPEG-TS and from
//! proxies; a range and a film in parts give the whole's frames; footage without flicker comes
//! out as it went in; the option is kept in the project, undone and taken off.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply};
use cinecut_media::CancelToken;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const W: usize = 320;
const H: usize = 180;

/// A scene that moves slowly, at 640x360 and `rate`, under light of `deep` modulation (0: steady)
/// whose bands follow `along` (`Y/H` down the frame, `X/W` across it): a linear gain on the light
/// is a power of it on the encoded values, above the offset of the BT.709 curve.
fn scene(rate: &str, secs: u32, deep: f64, along: &str) -> String {
    let c = |n: &str| {
        format!(
            "{n}='clip(({n}(X,Y)+25)*pow(1+{deep}*cos(2*PI*(100*T+1.6*{along}+0.13)),0.45)-25,0,255)'"
        )
    };
    format!(
        "gradients=s=640x360:r={rate}:d={secs}:c0=0x405060:c1=0xa08060:c2=0x305030:n=3:seed=5:speed=0.01,\
         drawbox=x=90:y=60:w=120:h=200:c=0xb0a890:t=fill,drawbox=x=400:y=100:w=90:h=180:c=0x283040:t=fill,\
         format=gbrp,geq={}:{}:{},scale=out_color_matrix=bt709:out_range=tv",
        c("r"),
        c("g"),
        c("b")
    )
}

/// Each scene twice: `lit-*` under light that pulses, `even-*` under steady light.
fn footage() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let mut jobs = Vec::new();
        for (kind, deep) in [("lit", 0.3), ("even", 0.0)] {
            for (name, rate, along, fmt) in [
                ("30.mp4", "30000/1001", "Y/H", "yuv420p"),
                ("25.mp4", "25", "Y/H", "yuv420p"),
                ("60.mp4", "60", "Y/H", "yuv420p10le"),
                ("up.mp4", "30", "X/W", "yuv420p"),
                ("30.ts", "30", "Y/H", "yuv420p"),
                ("hlg.mp4", "30", "Y/H", "yuv420p10le"),
                ("gaps.mp4", "30", "Y/H", "yuv420p"),
            ] {
                // At 25 fps light of 100 Hz stands still; the lamps of a country with 120.
                let graph = match name {
                    "25.mp4" => scene(rate, 4, deep, along).replace("(100*T", "(120*T"),
                    // A phone that leaves frames out.
                    "gaps.mp4" => scene(rate, 4, deep, along) + ",select='mod(n,7)*mod(n,11)'",
                    _ => scene(rate, 4, deep, along),
                };
                let (space, primaries, curve) = match name {
                    "hlg.mp4" => ("bt2020nc", "bt2020", "arib-std-b67"),
                    _ => ("bt709", "bt709", "bt709"),
                };
                jobs.push(common::job(&[
                    "-f",
                    "lavfi",
                    "-i",
                    &graph,
                    "-c:v",
                    "libx264",
                    "-crf",
                    "12",
                    "-preset",
                    "veryfast",
                    "-g",
                    "30",
                    "-pix_fmt",
                    fmt,
                    "-fps_mode",
                    "passthrough",
                    "-colorspace",
                    space,
                    "-color_primaries",
                    primaries,
                    "-color_trc",
                    curve,
                    "-color_range",
                    "tv",
                    &format!("{kind}-{name}"),
                ]));
            }
        }
        common::kept("deflicker", &jobs)
    })
}

/// Whether this FFmpeg can tone-map HDR.
fn tonemaps() -> bool {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-filters"])
        .output()
        .unwrap();
    let can = String::from_utf8_lossy(&out.stdout).contains(" zscale ");
    assert!(
        can || std::env::var("CINECUT_EXPECT_TONEMAP").as_deref() != Ok("1"),
        "this FFmpeg has no zscale"
    );
    can
}

/// Files of the footage in a folder of the test's own, with an engine there.
fn setup(tag: &str, names: &[&str]) -> (common::TestDir, Engine) {
    let dir = std::env::temp_dir().join(format!("cinecut-flicker-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for n in names {
        for kind in ["lit", "even"] {
            let f = format!("{kind}-{n}");
            std::fs::copy(footage().join(&f), dir.join(&f)).unwrap();
        }
    }
    let dir = common::TestDir::own(dir.canonicalize().unwrap());
    let e = engine(&dir);
    (dir, e)
}

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("film.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> Reply {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r
}

fn inspect(e: &mut Engine, q: &str, id: Option<&str>) -> String {
    let r = e.inspect(
        &InspectReq {
            q: Some(q.into()),
            id: id.map(String::from),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

/// The frames of a render of the timeline (`kind`: `preview` or `final`), RGB at `W`x`H`.
fn render(e: &mut Engine, dir: &Path, kind: &str, range: Option<(&str, &str)>) -> Vec<Vec<u8>> {
    let out = format!("out-{kind}.mp4");
    let r = e.export(
        &ExportReq {
            kind: Some(kind.into()),
            out: Some(out.clone()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(dir.join(out))
        .args([
            "-vf",
            &format!("scale={W}:{H}:flags=area:in_color_matrix=bt709"),
        ])
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
        .output()
        .unwrap();
    assert!(out.status.success());
    (out.stdout.as_chunks::<{ W * H * 3 }>().0.iter())
        .map(|f| f.to_vec())
        .collect()
}

/// How much more the light of film `a` changes than that of `b` (levels of 255): the difference of
/// the two in tiles of 20x10 pixels, less its mean over time.
fn swing(a: &[Vec<u8>], b: &[Vec<u8>]) -> f64 {
    assert_eq!(a.len(), b.len(), "frames");
    let tiles = (W / 20) * (H / 10) * 3;
    let of = |f: &[u8]| -> Vec<f64> {
        let mut t = vec![0.0; tiles];
        for (i, v) in f.iter().enumerate() {
            let (x, y, c) = (i / 3 % W, i / 3 / W, i % 3);
            t[((y / 10) * (W / 20) + x / 20) * 3 + c] += f64::from(*v) / 200.0;
        }
        t
    };
    let d: Vec<Vec<f64>> = (a.iter().zip(b))
        .map(|(a, b)| of(a).iter().zip(of(b)).map(|(x, y)| x - y).collect())
        .collect();
    let n = d.len() as f64;
    let var: f64 = (0..tiles)
        .map(|i| {
            let m = d.iter().map(|f| f[i]).sum::<f64>() / n;
            d.iter().map(|f| (f[i] - m).powi(2)).sum::<f64>() / n
        })
        .sum();
    (var / tiles as f64).sqrt()
}

/// The largest mean difference of a frame of `a` from the same of `b`, in levels.
fn apart(a: &[Vec<u8>], b: &[Vec<u8>]) -> f64 {
    assert_eq!(a.len(), b.len(), "frames");
    (a.iter().zip(b))
        .map(|(a, b)| {
            a.iter()
                .zip(b)
                .map(|(x, y)| f64::from(x.abs_diff(*y)))
                .sum::<f64>()
                / a.len() as f64
        })
        .fold(0.0, f64::max)
}

/// `film` with `CLIP` the footage `name` under pulsing light, the same deflickered, and under
/// steady light: the change of the first is at least `least` times that of the second.
fn evened(e: &mut Engine, dir: &Path, name: &str, film: &str, kind: &str, least: f64) {
    let mut of = |file: &str, clip: &str| {
        let id: String = (file.chars())
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        if !e.project().assets.contains_key(&id) {
            eval(e, &format!("{id} = load(\"{file}\")"));
        }
        let clip = format!("({id} | {clip})");
        eval(e, &film.replace("CLIP", &clip));
        let frames = render(e, dir, kind, None);
        assert!(e.tx("undo", None, None).ok);
        frames
    };
    let even = of(&format!("even-{name}"), "trim(0s, 3.9s)");
    let lit = of(&format!("lit-{name}"), "trim(0s, 3.9s)");
    let mended = of(&format!("lit-{name}"), "trim(0s, 3.9s) | deflicker()");
    let (before, after) = (swing(&lit, &even), swing(&mended, &even));
    println!(
        "{name:8} {before:6.3} -> {after:.3} ({:.1}x)  {film}",
        before / after
    );
    assert!(
        before > 1.0,
        "{name}: the footage does not flicker ({before})"
    );
    assert!(after * least < before, "{name} {film}: {before} -> {after}");
}

const SET: &str = "project(fps=30, size=(320, 180))\n";

#[test]
fn light_that_pulses_is_evened_out() {
    if !common::ffmpeg_available() {
        return;
    }
    let (dir, mut e) = setup("rates", &["30.mp4", "25.mp4", "60.mp4", "up.mp4", "30.ts"]);
    eval(&mut e, SET);
    for name in ["30.mp4", "25.mp4", "60.mp4", "up.mp4", "30.ts"] {
        evened(&mut e, &dir, name, "timeline(CLIP)", "final", 8.0);
    }
}

#[test]
fn hdr_and_uneven_footage_is_evened_out() {
    if !common::ffmpeg_available() {
        return;
    }
    let (dir, mut e) = setup("kinds", &["hlg.mp4", "gaps.mp4"]);
    eval(&mut e, SET);
    evened(&mut e, &dir, "gaps.mp4", "timeline(CLIP)", "final", 6.0);
    if tonemaps() {
        evened(&mut e, &dir, "hlg.mp4", "timeline(CLIP)", "final", 6.0);
    }
}

/// Footage with transparency keeps it: where it is clear, what lies under it shows.
#[test]
fn transparent_footage_stays_transparent() {
    if !common::ffmpeg_available() {
        return;
    }
    let (dir, mut e) = setup("alpha", &["30.mp4"]);
    for kind in ["lit", "even"] {
        let made = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(dir.join(format!("{kind}-30.mp4")))
            .args([
                "-vf",
                "format=yuva420p,geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='255*gt(X,W/2)'",
            ])
            .args(["-c:v", "ffv1"])
            .arg(dir.join(format!("{kind}-clear.mkv")))
            .status()
            .unwrap();
        assert!(made.success());
    }
    eval(&mut e, SET);
    let film = "timeline(gap(4s))\nplace(CLIP, at=0s, track=\"V2\")";
    evened(&mut e, &dir, "clear.mkv", film, "final", 6.0);
    eval(&mut e, &film.replace("CLIP", "lit_clear_mkv | deflicker()"));
    let frames = render(&mut e, &dir, "final", None);
    let left = |f: &[u8]| (0..H).all(|y| f[(y * W + 20) * 3] < 4);
    assert!(
        frames.iter().take(100).all(|f| left(f)),
        "black shows where it is clear"
    );
}

#[test]
fn it_is_evened_out_wherever_the_clip_is_shown() {
    if !common::ffmpeg_available() {
        return;
    }
    let (dir, mut e) = setup("places", &["30.mp4"]);
    eval(&mut e, SET);
    eval(
        &mut e,
        "effect warm() {\n  picture\n  draw(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><rect width=\"40\" height=\"40\" fill=\"#fa0\"/></svg>\"\"\")\n}",
    );
    for film in [
        "timeline(CLIP | speed(0.5))",
        "timeline(CLIP | speed(keys=[(0s, 1), (2s, 2)]))",
        "timeline(CLIP | grade(exposure=0.3))",
        "timeline(CLIP | transform(scale=1.5))",
        "timeline(CLIP | warm())",
        "timeline(gap(1s), CLIP | trim(0s, 2s), dissolve(0.5s), CLIP | trim(2s, 3.8s))",
        "timeline(gap(4s))\nplace(CLIP | transform(scale=0.8), at=0s, track=\"V2\")",
    ] {
        evened(&mut e, &dir, "30.mp4", film, "final", 6.0);
    }
}

#[test]
fn ranges_parts_and_proxies_show_the_same() {
    if !common::ffmpeg_available() {
        return;
    }
    let (dir, mut e) = setup("ranges", &["30.mp4"]);
    eval(&mut e, SET);
    eval(
        &mut e,
        "lit_30_mp4 = load(\"lit-30.mp4\")\nc = lit_30_mp4 | trim(0.5s, 3.5s) | deflicker()\ntimeline(c)",
    );
    let whole = render(&mut e, &dir, "final", None);
    let range = render(&mut e, &dir, "final", Some(("1s", "2s")));
    assert!(apart(&range, &whole[30..60]) < 1.0, "a range");
    eval(&mut e, "split(c, at=1.3s)");
    let split = render(&mut e, &dir, "final", None);
    assert!(apart(&split, &whole) < 1.0, "a split");
    // The gains are those of the source's frames, in whatever size they are read.
    inspect(&mut e, "proxy", Some("lit_30_mp4"));
    evened(&mut e, &dir, "30.mp4", "timeline(CLIP)", "preview", 6.0);
}

#[test]
fn footage_without_flicker_is_left_as_it_is() {
    if !common::ffmpeg_available() {
        return;
    }
    let (dir, mut e) = setup("none", &["30.mp4"]);
    eval(&mut e, SET);
    eval(&mut e, "a = load(\"even-30.mp4\")\ntimeline(a)");
    let plain = render(&mut e, &dir, "final", None);
    eval(&mut e, "timeline(a | deflicker())");
    assert_eq!(render(&mut e, &dir, "final", None), plain);
    let lint = inspect(&mut e, "lint", None);
    assert!(lint.contains("NO_FLICKER"), "{lint}");
}

#[test]
fn the_option_is_kept_undone_and_taken_off() {
    if !common::ffmpeg_available() {
        return;
    }
    let (dir, mut e) = setup("option", &["30.mp4"]);
    let r = eval(
        &mut e,
        &format!("{SET}a = load(\"lit-30.mp4\")\nc = a | trim(0s, 2s) | deflicker()\ntimeline(c)"),
    );
    assert!(r.text.contains("deflicker"), "{}", r.text);
    let version = |e: &Engine| e.project().format_version();
    assert_eq!(version(&e), 7);
    render(&mut e, &dir, "final", None);
    let lint = inspect(&mut e, "lint", None);
    assert!(
        lint.contains("DEFLICKERED") && lint.contains("10.1 times"),
        "{lint}"
    );
    drop(e);
    let mut e = engine(&dir);
    assert!(e.project().clips.values().any(|c| c.deflicker), "reopened");
    eval(&mut e, "c = c | deflicker(false)\ntimeline(c)");
    assert_eq!(version(&e), 1);
    // A picture has no light that pulses.
    let r = e.eval(
        "d = draw(\"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 9 9'/>\", dur=1s)\nx = d | deflicker()",
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(!r.ok && r.text.contains("is for footage"), "{}", r.text);
}
