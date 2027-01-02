//! Colour grading against real FFmpeg: each grade control and a `.cube` LUT (a red/blue swap,
//! full and half mix) on V1 clips, an overlay graded on its own, and a grade of the whole
//! frame, read back as pixels and compared with Cinecut's own arithmetic
//! (`perception::look::look_rgb`) applied to the ungraded render; a missing or changed LUT is a
//! lint error.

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
use cinecut_model::look::Grade;
use cinecut_perception::look::{Cube, look_rgb, parse_cube};
use std::path::Path;
use std::process::Command;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir.to_path_buf())).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> cinecut_engine::Reply {
    e.eval(code, &EvalOpts::default(), &CancelToken::new())
}

fn export(e: &mut Engine, out: &str) {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
}

/// The pixel at (x, y) of the frame at `secs` of a 320x180 render.
fn pixel(e: &Engine, file: &Path, secs: f64, x: u32, y: u32) -> [f64; 3] {
    let t = Rate::fps(25).frames_to_time((secs * 25.0).round() as i64);
    let img = extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap();
    img.get(x, y).map(|v| v as f64 / 255.0)
}

fn expect(got: [f64; 3], want: [f64; 3], what: &str) {
    let ok = got
        .iter()
        .zip(want)
        .all(|(g, w)| (g - w).abs() * 255.0 <= 4.0);
    assert!(
        ok,
        "{what}: got {:?}, want {:?}",
        got.map(|v| (v * 255.0).round()),
        want.map(|v| (v * 255.0).round())
    );
}

fn swap_cube() -> String {
    let mut s = String::from("TITLE \"swap\"\nLUT_3D_SIZE 17\n");
    for b in 0..17 {
        for g in 0..17 {
            for r in 0..17 {
                s.push_str(&format!(
                    "{} {} {}\n",
                    b as f64 / 16.0,
                    g as f64 / 16.0,
                    r as f64 / 16.0
                ));
            }
        }
    }
    s
}

#[test]
fn grades_and_luts_change_pixels_as_computed() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("grade");
    // A BT.709 source of (192, 96, 64).
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("color=c=0xC06040:s=320x180:r=25:d=3,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p")
        .args(["-c:v", "libx264", "-crf", "0", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"])
        .arg(dir.join("warm.mp4"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::write(dir.join("swap.cube"), swap_cube()).unwrap();
    let swap: Cube = parse_cube(&swap_cube()).unwrap();

    let mut e = engine(&dir);
    let r = eval(
        &mut e,
        r#"project(fps=25, size=(320,180))
w = load("warm.mp4")
plain = w | trim(0, 0.4s)
bright = w | trim(0, 0.4s) | grade(exposure=1)
punchy = w | trim(0, 0.4s) | grade(contrast=1.5)
grey = w | trim(0, 0.4s) | grade(saturation=0)
warmer = w | trim(0, 0.4s) | grade(temp=0.8)
swapped = w | trim(0, 0.4s) | lut("swap.cube")
half = w | trim(0, 0.4s) | grade(saturation=0.5) | lut("swap.cube", mix=0.5)
timeline(plain, bright, punchy, grey, warmer, swapped, half)
pip = place(w | trim(0, 2.8s) | transform(scale=0.25, pos=(0.85, 0.2)) | grade(saturation=0), at=0s)"#,
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "graded.mp4");
    let out = dir.join("graded.mp4");
    let base = pixel(&e, &out, 0.2, 100, 120);
    let g = |f: fn(&mut Grade)| {
        let mut x = Grade::default();
        f(&mut x);
        x
    };
    for (i, (what, grade, lut)) in [
        ("exposure=1", g(|x| x.exposure = 1.0), None),
        ("contrast=1.5", g(|x| x.contrast = 1.5), None),
        ("saturation=0", g(|x| x.saturation = 0.0), None),
        ("temp=0.8", g(|x| x.temp = 0.8), None),
        ("swap LUT", Grade::default(), Some((&swap, 1.0))),
        (
            "saturation=0.5 + half swap",
            g(|x| x.saturation = 0.5),
            Some((&swap, 0.5)),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let got = pixel(&e, &out, 0.4 * (i + 1) as f64 + 0.2, 100, 120);
        expect(got, look_rgb(&grade, lut, base), what);
    }
    // The picture in picture is grey, the frame around it keeps its colour.
    let pip = pixel(&e, &out, 0.2, 272, 36);
    expect(
        pip,
        look_rgb(&g(|x| x.saturation = 0.0), None, base),
        "graded overlay",
    );

    // A grade of the whole frame: every clip and the overlay, darker by a stop.
    let r = eval(&mut e, "grade(exposure=-1)");
    assert!(r.ok, "{}", r.text);
    export(&mut e, "frame.mp4");
    let out = dir.join("frame.mp4");
    let dark = g(|x| x.exposure = -1.0);
    expect(
        pixel(&e, &out, 0.2, 100, 120),
        look_rgb(&dark, None, base),
        "frame grade",
    );
    expect(
        pixel(&e, &out, 0.2, 272, 36),
        look_rgb(
            &dark,
            None,
            look_rgb(&g(|x| x.saturation = 0.0), None, base),
        ),
        "frame grade over the graded overlay",
    );

    // The LUT file changed, then went missing: errors until lut() is run again.
    std::fs::write(
        dir.join("swap.cube"),
        swap_cube().replace("TITLE \"swap\"", "TITLE \"other\""),
    )
    .unwrap();
    let lint = |e: &mut Engine| {
        e.inspect(
            &InspectReq {
                q: Some("lint".into()),
                ..Default::default()
            },
            &CancelToken::new(),
        )
        .text
    };
    assert!(lint(&mut e).contains("LUT_CHANGED"), "{}", lint(&mut e));
    std::fs::remove_file(dir.join("swap.cube")).unwrap();
    assert!(lint(&mut e).contains("MISSING_LUT"), "{}", lint(&mut e));
    assert!(
        !eval(&mut e, "x = 1s").ok,
        "a missing LUT blocks strict evaluation"
    );
}

/// Patches of four colours side by side, 80 x 180 each, of `bits` per value: lossless H.264 for
/// 8 bits, FFV1 for 10.
fn patches(dir: &Path, name: &str, bits: u32) {
    let graph = "color=c=0xC06040:s=80x180:r=25:d=3[a];color=c=0x204080:s=80x180:r=25:d=3[b];color=c=0x808080:s=80x180:r=25:d=3[c];color=c=0xE0D0B0:s=80x180:r=25:d=3[d];[a][b][c][d]hstack=4,scale=out_color_matrix=bt709:out_range=tv";
    let mut c = Command::new("ffmpeg");
    c.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-filter_complex", graph]);
    if bits == 8 {
        c.args(["-c:v", "libx264", "-crf", "0", "-pix_fmt", "yuv420p"]);
    } else {
        c.args(["-c:v", "ffv1", "-pix_fmt", "yuv420p10le"]);
    }
    let o = c
        .args([
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ])
        .arg(dir.join(name))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// The middle of each patch at `secs`.
fn patch_colours(e: &Engine, file: &Path, secs: f64) -> Vec<[f64; 3]> {
    (0..4)
        .map(|i| pixel(e, file, secs, 40 + 80 * i, 90))
        .collect()
}

fn expect_all(got: &[[f64; 3]], want: &[[f64; 3]], what: &str) {
    for (k, (g, w)) in got.iter().zip(want).enumerate() {
        expect(*g, *w, &format!("{what}, patch {k}"));
    }
}

#[test]
fn wheels_and_curves_change_pixels_as_computed() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("wheels");
    patches(&dir, "p8.mp4", 8);
    patches(&dir, "p10.mkv", 10);
    let mut e = engine(&dir);
    let r = eval(
        &mut e,
        r#"project(fps=25, size=(320,180))
p = load("p8.mp4")
q = load("p10.mkv")
effect warmth() {
  picture | grade(lift=(-0.03, 0, 0.04), gamma=(1.1, 1, 0.9), gain=(1.08, 1, 0.92), saturation=1.3)
}
plain = p | trim(0, 0.4s)
s = p | trim(0, 0.4s) | grade(curve=[(0.25, 0.15), (0.75, 0.85)])
steep = p | trim(0, 0.4s) | grade(curve=[(0.4, 0.1), (0.45, 0.9)], curve_b=[(0.5, 0.3)])
wheels = p | trim(0, 0.4s) | grade(lift=(-0.03, 0, 0.04), gamma=(1.1, 1, 0.9), gain=(1.08, 1, 0.92), saturation=1.3)
fx = p | trim(0, 0.4s) | warmth()
strong = p | trim(0, 0.8s) | grade(gamma=3, contrast=1.5, saturation=0.5)
deep = q | trim(0, 0.4s) | grade(gamma=0.5, lift=0.05)
deep_plain = q | trim(0, 0.4s)
timeline(plain, s, steep, wheels, fx, strong, deep, deep_plain)
split(strong, at=0.4s)
pip = place(p | trim(0, 2.8s) | transform(scale=0.25, pos=(0.85, 0.2)) | grade(gain=0.5), at=0s, track="V2")"#,
    );
    assert!(r.ok, "{}", r.text);
    // Neutral values store nothing: the clip has no look.
    let r = eval(
        &mut e,
        "n = p | trim(0, 0.4s) | grade(lift=0, gamma=1, gain=(1, 1, 1), curve=[])",
    );
    assert!(r.ok, "{}", r.text);
    let json = e.project().to_json();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(v["clips"]["n"].get("look").is_none(), "{}", v["clips"]["n"]);
    assert_eq!(v["version"], 6);
    export(&mut e, "wheels.mp4");
    let out = dir.join("wheels.mp4");
    // OTIO keeps the wheels and curves in the clip's metadata.
    let r = e.export(
        &ExportReq {
            kind: Some("otio".into()),
            out: Some("wheels.otio".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let otio = std::fs::read_to_string(dir.join("wheels.otio")).unwrap();
    assert!(
        otio.contains(r#""curve_b": ["#) && otio.contains(r#""gain": ["#),
        "{otio}"
    );
    // Grades that are exactly an ASC CDL are written as one (D73): on V1 wheels, the two pieces
    // of strong and deep; s and steep have curves. OTIO adds pip on V2.
    assert!(
        r.text
            .contains("grades: 5 clip grade(s) also as an ASC CDL in metadata.cdl, 2 not a CDL"),
        "{}",
        r.text
    );
    let doc: serde_json::Value = serde_json::from_str(&otio).unwrap();
    let v1 = doc["tracks"]["children"][0]["children"].as_array().unwrap();
    let wheels_clip = v1.iter().find(|c| c["name"] == "wheels").unwrap();
    assert_eq!(wheels_clip["metadata"]["cdl"]["asc_sat"], 1.3);
    assert!(
        v1.iter().find(|c| c["name"] == "s").unwrap()["metadata"]
            .get("cdl")
            .is_none()
    );
    let r = e.export(
        &ExportReq {
            kind: Some("edl".into()),
            out: Some("wheels.edl".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text
            .contains("grades: 4 clip grade(s) as ASC CDL, 2 not a CDL"),
        "{}",
        r.text
    );
    let edl = std::fs::read_to_string(dir.join("wheels.edl")).unwrap();
    let event = edl
        .split("\n\n")
        .find(|e| e.contains("* CINECUT CLIP: wheels"))
        .unwrap();
    assert!(
        event.contains(
            "*ASC_SOP (1.11 1.0 0.88)(-0.03 0.0 0.04)(0.909091 1.0 1.111111)\n*ASC_SAT 1.3"
        ),
        "{event}"
    );
    let event = edl
        .split("\n\n")
        .find(|e| e.contains("* CINECUT CLIP: steep"))
        .unwrap();
    assert!(
        event.contains("* CINECUT GRADE: not written, an ASC CDL cannot carry curve, curve_b")
            && !event.contains("ASC_"),
        "{event}"
    );
    let base = patch_colours(&e, &out, 0.2);
    let deep_base = patch_colours(&e, &out, 3.4);
    let g = |f: fn(&mut Grade)| {
        let mut x = Grade::default();
        f(&mut x);
        x
    };
    let wheels = g(|x| {
        x.lift = [-0.03, 0.0, 0.04];
        x.gamma = [1.1, 1.0, 0.9];
        x.gain = [1.08, 1.0, 0.92];
        x.saturation = 1.3;
    });
    let strong = g(|x| {
        x.gamma = [3.0; 3];
        x.contrast = 1.5;
        x.saturation = 0.5;
    });
    let through = |grade: &Grade, base: &[[f64; 3]]| -> Vec<[f64; 3]> {
        base.iter().map(|c| look_rgb(grade, None, *c)).collect()
    };
    for (at, what, grade) in [
        (
            0.6,
            "S-curve",
            g(|x| x.curve = vec![[0.25, 0.15], [0.75, 0.85]]),
        ),
        (
            1.0,
            "steep curve, blue curve",
            g(|x| {
                x.curve = vec![[0.4, 0.1], [0.45, 0.9]];
                x.curve_b = vec![[0.5, 0.3]];
            }),
        ),
        (1.4, "wheels", wheels.clone()),
        (1.8, "the same wheels in an effect", wheels),
        (2.2, "strong gamma, first half of a split", strong.clone()),
        (2.6, "strong gamma, second half", strong),
    ] {
        let want = through(&grade, &base);
        // The overlay covers the top right corner only; the patches lie below it.
        expect_all(&patch_colours(&e, &out, at), &want, what);
    }
    // A 10-bit source.
    let deep = g(|x| {
        x.gamma = [0.5; 3];
        x.lift = [0.05; 3];
    });
    expect_all(
        &patch_colours(&e, &out, 3.0),
        &through(&deep, &deep_base),
        "10-bit source",
    );
    // The overlay at half its gain (its first patch, a quarter of the size).
    expect(
        pixel(&e, &out, 0.2, 242, 36),
        look_rgb(&g(|x| x.gain = [0.5; 3]), None, base[0]),
        "graded overlay",
    );

    // A range from inside the split clip has the colours of the whole.
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("range.mp4".into()),
            from: Some("2s".into()),
            to: Some("3s".into()),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let range = dir.join("range.mp4");
    for k in 0..4 {
        let (a, b) = (
            pixel(&e, &out, 2.6, 40 + 80 * k, 90),
            pixel(&e, &range, 0.6, 40 + 80 * k, 90),
        );
        expect(a, b, "a range");
    }
    // Parts of the whole have its colours too.
    e.set_render_input_limit(3);
    export(&mut e, "parts.mp4");
    for at in [0.6, 1.4, 2.6, 3.4] {
        expect_all(
            &patch_colours(&e, &dir.join("parts.mp4"), at),
            &patch_colours(&e, &out, at),
            &format!("parts at {at}s"),
        );
    }

    // A curve on the whole frame, over the clips and the overlay.
    let frame = g(|x| x.curve = vec![[0.5, 0.65]]);
    let r = eval(&mut e, "grade(curve=[(0.5, 0.65)])");
    assert!(r.ok, "{}", r.text);
    export(&mut e, "frame.mp4");
    expect_all(
        &patch_colours(&e, &dir.join("frame.mp4"), 0.2),
        &through(&frame, &base),
        "a curve on the whole frame",
    );
}

#[test]
fn hostile_wheels_and_curves_are_refused() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("wheels-hostile");
    let mut e = engine(&dir);
    let r = eval(
        &mut e,
        "project(fps=25, size=(320,180))\nr = load(\"red.mp4\")",
    );
    assert!(r.ok, "{}", r.text);
    for (code, says) in [
        ("grade(gamma=0)", "grade gamma=0 must be within 0.25..4"),
        ("grade(lift=0.6)", "grade lift=0.6 must be within -0.5..0.5"),
        (
            "grade(gain=1000000)",
            "grade gain=1000000 must be within 0..4",
        ),
        (
            "grade(lift=0.3, gain=0.2)",
            "gain 0.2 must be above lift 0.3",
        ),
        (
            "grade(curve=[(0.5, 0.5), (0.4, 0.6)])",
            "x must rise from point to point, 0.4 comes after 0.5",
        ),
        ("grade(curve_g=[(0.5, 2)])", "must lie within 0..1"),
        ("grade(lift=(1, 2))", "lift must be a number or (r, g, b)"),
        ("grade(curve=0.5)", "curve must be points [(x, y), ...]"),
        ("grade(curve=[(0.5, \"a\")])", "curve must be a number"),
    ] {
        let r = eval(
            &mut e,
            &format!("c = r | trim(0, 1s) | {code}\ntimeline(c)"),
        );
        assert!(!r.ok, "{code} was accepted");
        assert!(r.text.contains(says), "{code}: {}", r.text);
    }
    let points: Vec<String> = (1..=17)
        .map(|k| format!("({}, 0.5)", f64::from(k) / 18.0))
        .collect();
    let r = eval(&mut e, &format!("grade(curve=[{}])", points.join(", ")));
    assert!(!r.ok && r.text.contains("at most 16"), "{}", r.text);
    // In an effect, at the frame where a value leaves its range.
    let r = eval(
        &mut e,
        "effect dim() {\n  picture | grade(gamma=1 + p * 4)\n}\nc = r | trim(0, 1s) | dim()\ntimeline(c)",
    );
    assert!(!r.ok, "a gamma that leaves its range was accepted");
    assert!(
        r.text.contains("gamma") && r.text.contains("0.25..4"),
        "{}",
        r.text
    );
}

/// Runs FFmpeg with a filter graph that makes `out`.
fn made(dir: &Path, graph: &str, args: &[&str], out: &str) {
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-filter_complex", graph])
        .args(args)
        .arg(dir.join(out))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// The pixel at (x, y) of the frame at `secs` of a render of `size`.
fn pixel_of(e: &Engine, file: &Path, size: (u32, u32), secs: f64, x: u32, y: u32) -> [f64; 3] {
    let t = Rate::fps(25).frames_to_time((secs * 25.0).round() as i64);
    let img = extract_frame(
        e.backend().unwrap(),
        file,
        t,
        size.0,
        size.1,
        &CancelToken::new(),
    )
    .unwrap();
    img.get(x, y).map(|v| v as f64 / 255.0)
}

fn black(got: [f64; 3], what: &str) {
    expect(got, [0.0; 3], what);
}

/// A clip's look grades its picture: the bars beside a 4:3 picture in a 16:9 film and what a
/// picture or a drawing leaves transparent stay black, on V1 as on V2, in transitions, ranges
/// and parts; the picture's own pixels are those of the same clip in a film without bars.
#[test]
fn looks_leave_bars_and_empty_places_black() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("grade-bars");
    // Three patches of 80 x 180: footage, an opaque picture, and a picture whose right half is
    // transparent.
    let three = "color=c=0xC06040:s=80x180:r=25:d=3[a];color=c=0x204080:s=80x180:r=25:d=3[b];color=c=0x808080:s=80x180:r=25:d=3[c];[a][b][c]hstack=3";
    made(
        &dir,
        &format!("{three},scale=out_color_matrix=bt709:out_range=tv"),
        &[
            "-c:v",
            "libx264",
            "-crf",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ],
        "square.mp4",
    );
    made(
        &dir,
        &format!("{three},format=rgb24"),
        &["-frames:v", "1"],
        "square.png",
    );
    made(
        &dir,
        "color=c=0xC06040:s=120x180,format=rgba[a];color=c=black@0:s=120x180,format=rgba[b];[a][b]hstack=2",
        &["-frames:v", "1"],
        "hole.png",
    );
    let lift = Grade {
        lift: [0.2; 3],
        ..Grade::default()
    };
    let film = |w: u32| {
        format!(
            r##"project(fps=25, size=({w},180))
sq = load("square.mp4")
pic = load("square.png")
hole = load("hole.png")
card = draw("""<svg viewBox="0 0 {{w}} {{h}}"><rect width="{{w / 2}}" height="{{h}}" fill="#808080"/></svg>""", dur=1s)
timeline(sq | trim(0, 1s) | grade(lift=0.2), dissolve(0.4s), pic | trim(0, 1.4s) | grade(lift=0.2), hole | trim(0, 1s) | grade(lift=0.2), card | grade(lift=0.2))"##
        )
    };
    let mut e = engine(&dir);
    let r = eval(&mut e, &film(320));
    assert!(r.ok, "{}", r.text);
    export(&mut e, "bars.mp4");
    let mut alone = engine(&dir);
    let r = eval(&mut alone, &film(240));
    assert!(r.ok, "{}", r.text);
    export(&mut alone, "alone.mp4");
    let (bars, own) = (dir.join("bars.mp4"), dir.join("alone.mp4"));
    // Read through the engine that is not used again.
    let wide = |file: &Path, secs: f64, x: u32| pixel_of(&alone, file, (320, 180), secs, x, 90);
    let narrow = |secs: f64, x: u32| pixel_of(&alone, &own, (240, 180), secs, x, 90);
    // Footage at 0.2 s, the dissolve at 0.8 s, the picture at 1.5 s, the transparent picture at
    // 2.5 s, the drawing at 3.5 s (it has the frame's size: no bars).
    for secs in [0.2, 0.8, 1.5, 2.5] {
        for x in [10, 310] {
            black(wide(&bars, secs, x), &format!("the bar at x {x}, {secs} s"));
        }
    }
    for secs in [0.2, 0.8, 1.5] {
        for x in [40, 120, 200] {
            expect(
                wide(&bars, secs, x + 40),
                narrow(secs, x),
                &format!("the picture at x {x}, {secs} s"),
            );
        }
    }
    expect(
        wide(&bars, 2.5, 100),
        narrow(2.5, 60),
        "the opaque half of the picture",
    );
    black(wide(&bars, 2.5, 220), "the transparent half of the picture");
    black(narrow(2.5, 180), "the transparent half without bars");
    let grey = look_rgb(&lift, None, [128.0 / 255.0; 3]);
    expect(wide(&bars, 3.5, 80), grey, "the drawing");
    black(wide(&bars, 3.5, 240), "what the drawing leaves empty");

    // A range from inside the dissolve to the transparent picture, and parts of the whole.
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("range.mp4".into()),
            from: Some("0.8s".into()),
            to: Some("2.6s".into()),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let range = dir.join("range.mp4");
    for (secs, at) in [(0.0, 0.8), (0.7, 1.5), (1.7, 2.5)] {
        black(
            wide(&range, secs, 10),
            &format!("the bar of the range at {at} s"),
        );
        expect(
            wide(&range, secs, 80),
            wide(&bars, at, 80),
            &format!("the range at {at} s"),
        );
    }
    black(wide(&range, 1.7, 220), "the transparent half in the range");
    e.set_render_input_limit(3);
    export(&mut e, "parts.mp4");
    let parts = dir.join("parts.mp4");
    for secs in [0.2, 0.8, 1.5, 2.5, 3.5] {
        black(
            wide(&parts, secs, 310),
            &format!("the bar in parts at {secs} s"),
        );
        for x in [80, 220] {
            expect(
                wide(&parts, secs, x),
                wide(&bars, secs, x),
                &format!("parts at x {x}, {secs} s"),
            );
        }
    }

    // On V2: the graded footage over a black V1 frame keeps the bars black, its picture as on V1.
    made(
        &dir,
        "color=c=black:s=320x180:r=25:d=3,scale=out_color_matrix=bt709:out_range=tv",
        &[
            "-c:v",
            "libx264",
            "-crf",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ],
        "black.mp4",
    );
    let mut v2 = engine(&dir);
    let r = eval(
        &mut v2,
        r#"project(fps=25, size=(320,180))
sq = load("square.mp4")
bk = load("black.mp4")
timeline(bk | trim(0, 1s))
up = place(sq | trim(0, 1s) | grade(lift=0.2), at=0s, track="V2")"#,
    );
    assert!(r.ok, "{}", r.text);
    export(&mut v2, "v2.mp4");
    let v2 = dir.join("v2.mp4");
    for x in [10, 310] {
        black(wide(&v2, 0.2, x), &format!("the bar on V2 at x {x}"));
    }
    for x in [40, 120, 200] {
        expect(
            wide(&v2, 0.2, x + 40),
            narrow(0.2, x),
            &format!("the picture on V2 at x {x}"),
        );
    }
}
