//! Operations on the pixels of layers (P12.6), through the public API: the order they are
//! written in, where layers end, previews that are the same composition, the clip's picture and
//! its bars, what is left untouched, threads, and what lint reads.
//!
//! `CINECUT_FX_PNG_DIR=/some/dir` writes the pictures drawn here as PNGs, to look at.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

use cinecut_effects::{
    Canvas, Composer, Facts, Library, Painter, Part, Picture, Planes, Rect, Shows, check, yuv,
};
use cinecut_lang::fx::{Effect, Files, Stage};
use cinecut_model::effect::{EffectDef, EffectUse};
use cinecut_model::plan::{Paint, PaintInput, Seek, SourcePicture};
use cinecut_model::time::{FLICKS, Rate, Speed, Time};
use std::collections::BTreeMap;
use std::sync::Arc;

const FPS: Rate = Rate { num: 25, den: 1 };
const FRAME: (u32, u32) = (320, 180);

fn stage(frames: i64) -> Stage {
    Stage {
        width: FRAME.0,
        height: FRAME.1,
        fps: FPS,
        frames,
    }
}

fn seconds(s: f64) -> Time {
    Time((s * FLICKS as f64).round() as i64)
}

fn painter(source: &str, size: (u32, u32)) -> Painter {
    let effect = Effect::compile(source, &Files::default())
        .unwrap_or_else(|e| panic!("{}: {}", e.place, e.message));
    let bound = effect.bind(&BTreeMap::new(), stage(50)).unwrap();
    Painter::new(bound, Arc::new(Library::new()), size)
}

/// The effect `body` (its lines) at `at` seconds, at `size`.
fn paint_at(body: &str, size: (u32, u32), at: f64) -> Canvas {
    let p = painter(&format!("effect e() {{\n{body}\n}}"), size);
    let mut c = Canvas::default();
    p.paint(seconds(at), &mut c)
        .unwrap_or_else(|e| panic!("{}: {}", e.place, e.message));
    c
}

fn paint(body: &str) -> Canvas {
    paint_at(body, FRAME, 0.0)
}

fn px(c: &Canvas, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * c.w + x) * 4) as usize;
    [c.px[i], c.px[i + 1], c.px[i + 2], c.px[i + 3]]
}

/// The box `[x0, y0, x1, y1)` of the pixels whose alpha is above `min`.
fn opaque_box(c: &Canvas, min: u8) -> [u32; 4] {
    let mut b = [u32::MAX, u32::MAX, 0, 0];
    for y in 0..c.h {
        for x in 0..c.w {
            if px(c, x, y)[3] > min {
                b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)];
            }
        }
    }
    b
}

/// Writes `c` as a PNG when `CINECUT_FX_PNG_DIR` is set.
fn keep(name: &str, c: &Canvas) {
    let Ok(dir) = std::env::var("CINECUT_FX_PNG_DIR") else {
        return;
    };
    let file = std::fs::File::create(format!("{dir}/treat_{name}.png")).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), c.w, c.h);
    enc.set_color(png::ColorType::Rgba);
    let mut w = enc.write_header().unwrap();
    // Straight alpha for viewers.
    let straight: Vec<u8> =
        c.px.as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let a = u32::from(p[3]);
                let s = |v: u8| {
                    (u32::from(v) * 255 + a / 2)
                        .checked_div(a)
                        .map_or(0, |v| v.min(255) as u8)
                };
                [s(p[0]), s(p[1]), s(p[2]), p[3]]
            })
            .collect();
    w.write_image_data(&straight).unwrap();
}

/// A drawing with detail everywhere: stripes, a disc, a frame.
const PATTERN: &str = r##"  draw("""<svg viewBox="0 0 320 180">
<rect width="320" height="180" fill="#204060"/>
<g fill="#e0c040">{for i in range(16)}<rect x="{i * 20}" y="0" width="7" height="180"/>{end}</g>
<circle cx="160" cy="90" r="50" fill="#c03030"/>
<rect x="10" y="10" width="300" height="160" fill="none" stroke="#ffffff" stroke-width="3"/>
</svg>""")"##;

#[test]
fn operations_that_change_nothing_keep_the_bytes() {
    let plain = paint(PATTERN);
    for ops in [
        "transform()",
        "transform(scale=1, rotate=360, crop=(0, 0, 0, 0))",
        "blur(0)",
        "sharpen(0)",
        "pixelate(1)",
        "vignette(0)",
        "grain(0)",
        "shift(r=(0, 0))",
        "blend(\"normal\")",
        "blend(\"multiply\")",
    ] {
        assert!(
            paint(&format!("{PATTERN} | {ops}")).px == plain.px,
            "{ops} changed the picture"
        );
    }
    // The opacity of transform is opacity.
    assert!(
        paint(&format!("{PATTERN} | transform(opacity=0.4)")).px
            == paint(&format!("{PATTERN} | opacity(0.4)")).px
    );
}

#[test]
fn operations_apply_in_the_order_written() {
    // Corners rounded by 40, then made half as large: the corner keeps a quarter disc of 20.
    let first = paint("  fill(\"#ffffff\") | mask(round=40) | transform(scale=0.5)");
    // Made half as large, then rounded by 40: a larger cut.
    let then = paint("  fill(\"#ffffff\") | transform(scale=0.5) | mask(round=40)");
    keep("order_mask_then_scale", &first);
    keep("order_scale_then_mask", &then);
    // Both are 160 x 90 in the middle (made smaller, their edges are soft over a pixel).
    assert_eq!(opaque_box(&first, 127), [80, 45, 240, 135]);
    assert_eq!(opaque_box(&then, 127), [80, 45, 240, 135]);
    // 6 pixels in from the corner along the diagonal: inside the small arc, outside the large.
    let a = px(&first, 86, 51)[3];
    let b = px(&then, 86, 51)[3];
    assert!(a > 128 && b == 0, "{a} {b}");
    assert_eq!(px(&first, 160, 90), [255; 4]);
}

#[test]
fn transforms_scale_turn_move_and_cut() {
    let square = "  draw(\"\"\"<svg viewBox=\"0 0 320 180\"><rect x=\"150\" y=\"80\" width=\"20\" height=\"20\" fill=\"#fff\"/></svg>\"\"\")";
    // About the centre of the layer (the frame).
    let push = paint(&format!("{square} | transform(scale=2)"));
    assert_eq!(opaque_box(&push, 127), [140, 70, 180, 110]);
    // The centre moved to a place in the frame.
    let moved = paint(&format!("{square} | transform(pos=(0.25, 0.75))"));
    assert_eq!(opaque_box(&moved, 0), [70, 125, 90, 145]);
    assert_eq!(px(&moved, 80, 135), [255; 4]);
    // Clockwise: a bar at the top goes to the right.
    let bar = "  draw(\"\"\"<svg viewBox=\"0 0 320 180\"><rect x=\"150\" y=\"10\" width=\"20\" height=\"30\" fill=\"#fff\"/></svg>\"\"\")";
    let turned = paint(&format!("{bar} | transform(rotate=90)"));
    keep("turned", &turned);
    assert_eq!(opaque_box(&turned, 0), [210, 80, 240, 100]);
    // Mirrored across.
    let left = "  draw(\"\"\"<svg viewBox=\"0 0 320 180\"><rect x=\"10\" y=\"10\" width=\"30\" height=\"20\" fill=\"#fff\"/></svg>\"\"\")";
    assert_eq!(
        opaque_box(&paint(&format!("{left} | transform(scale=(-1, 1))")), 0),
        [280, 10, 310, 30]
    );
    // The crop cuts the sides of the layer, which stays where it was.
    let cut = paint("  fill(\"#ffffff\") | transform(crop=(0.25, 0, 0, 0.5))");
    assert_eq!(opaque_box(&cut, 0), [80, 0, 320, 90]);
    assert_eq!(px(&cut, 80, 0), [255; 4]);
    // ...and moves with it: cut, then made smaller about what is left.
    let cut = paint("  fill(\"#ffffff\") | transform(crop=(0.5, 0, 0, 0), scale=0.5)");
    assert_eq!(opaque_box(&cut, 127), [200, 45, 280, 135]);
    // A slow move is smooth: a quarter of a pixel is a quarter of the way.
    let edge = "  draw(\"\"\"<svg viewBox=\"0 0 320 180\"><rect width=\"160\" height=\"180\" fill=\"#fff\"/></svg>\"\"\")";
    let alpha = |dx: f64| {
        let c = paint(&format!(
            "{edge} | transform(pos=({} / w, 0.5))",
            160.0 + dx
        ));
        px(&c, 160, 90)[3]
    };
    assert_eq!(
        [alpha(0.0), alpha(0.25), alpha(0.5), alpha(1.0)],
        [0, 64, 128, 255]
    );
}

#[test]
fn masks_keep_what_their_drawing_covers() {
    // A drawing's default fill is black, which is opaque: that is all a mask needs.
    let half = "mask(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><rect width=\"{w / 2}\" height=\"{h}\"/></svg>\"\"\"";
    let kept = paint(&format!("  fill(\"#ff0000\") | {half})"));
    assert_eq!(px(&kept, 100, 90), [255, 0, 0, 255]);
    assert_eq!(px(&kept, 200, 90), [0; 4]);
    let inverted = paint(&format!("  fill(\"#ff0000\") | {half}, invert=true)"));
    assert_eq!(px(&inverted, 100, 90), [0; 4]);
    assert_eq!(px(&inverted, 200, 90), [255, 0, 0, 255]);
    // Values go into the mask's template like into a drawing's.
    let named = paint(
        "  fill(\"#ffffff\") | mask(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><circle cx=\"{x}\" cy=\"90\" r=\"20\"/></svg>\"\"\", x=w * 0.75)",
    );
    assert_eq!(opaque_box(&named, 0), [220, 70, 260, 110]);
    // Round corners of the frame, and of a picture made smaller.
    let round = paint("  fill(\"#ffffff\") | mask(round=30)");
    assert_eq!((px(&round, 0, 0)[3], px(&round, 30, 0)[3]), (0, 255));
    assert_eq!(px(&round, 0, 30)[3], 255);
}

#[test]
fn blend_modes_meet_the_layers_below() {
    let mode = |m: &str| {
        let c = paint(&format!(
            "  fill(\"#808080\")\n  fill(\"#404040\") | blend(\"{m}\")"
        ));
        px(&c, 10, 10)
    };
    assert_eq!(mode("multiply"), [32, 32, 32, 255]);
    assert_eq!(mode("screen"), [160, 160, 160, 255]);
    assert_eq!(mode("add"), [192, 192, 192, 255]);
    assert_eq!(mode("difference"), [64, 64, 64, 255]);
    assert_eq!(mode("darken"), [64, 64, 64, 255]);
    // Opacity first, then the mode: half the way to multiply.
    let c = paint("  fill(\"#808080\")\n  fill(\"#404040\") | blend(\"multiply\") | opacity(0.5)");
    assert_eq!(px(&c, 10, 10), [80, 80, 80, 255]);
}

#[test]
fn shift_moves_the_channels_apart() {
    let line = "  draw(\"\"\"<svg viewBox=\"0 0 320 180\"><rect x=\"100\" width=\"1\" height=\"180\" fill=\"#fff\"/></svg>\"\"\")";
    let c = paint(&format!("{line} | shift(r=(4, 0), b=(-4, 0))"));
    keep("shift", &c);
    assert_eq!(px(&c, 104, 50), [255, 0, 0, 255]);
    assert_eq!(px(&c, 100, 50), [0, 255, 0, 255]);
    assert_eq!(px(&c, 96, 50), [0, 0, 255, 255]);
    assert_eq!(px(&c, 102, 50), [0; 4]);
}

#[test]
fn pixelate_vignette_and_grain() {
    let blocks = paint(&format!("{PATTERN} | pixelate(16)"));
    keep("pixelate", &blocks);
    // Blocks of 16, one centred on the frame (152..168 x 82..98): pixels change only where a
    // block ends, and they do change there.
    let mut changes = 0;
    for y in 0..179 {
        for x in 0..319 {
            if px(&blocks, x, y) != px(&blocks, x + 1, y) {
                assert_eq!((x + 1) % 16, 152 % 16, "{x},{y}");
                changes += 1;
            }
            if px(&blocks, x, y) != px(&blocks, x, y + 1) {
                assert_eq!((y + 1) % 16, 82 % 16, "{x},{y}");
            }
        }
    }
    assert!(changes > 100, "{changes}");
    let dark = paint("  fill(\"#c8c8c8\") | vignette(0.6, size=0.3)");
    keep("vignette", &dark);
    assert_eq!(px(&dark, 160, 90), [200, 200, 200, 255]);
    assert!(px(&dark, 0, 0)[0] <= 82, "{:?}", px(&dark, 0, 0));
    // Grain: new on every frame, the same frame the same.
    let g = |at: f64| paint_at("  fill(\"#808080\") | grain(0.3)", FRAME, at);
    let (a, b) = (g(0.0), g(0.04));
    assert!(a.px == g(0.0).px);
    assert!(a.px != b.px);
    let still = |at: f64| paint_at("  fill(\"#808080\") | grain(0.3, seed=1)", FRAME, at);
    assert!(still(0.0).px == still(1.0).px);
}

#[test]
fn previews_are_the_same_composition() {
    // At half the size, lengths are halved: the preview is the frame made smaller.
    for ops in [
        "blur(6)",
        "transform(scale=0.7, rotate=12, pos=(0.4, 0.55))",
        "shift(r=(6, 0), b=(-6, 2))",
        "mask(round=40) | vignette(0.5)",
        "sharpen(1, radius=4)",
        "grain(0.2, size=4)",
    ] {
        let body = format!("{PATTERN} | {ops}");
        let big = paint(&body);
        let small = paint_at(&body, (160, 90), 0.0);
        let mut total = 0u64;
        for y in 0..90 {
            for x in 0..160 {
                let s = px(&small, x, y);
                for (c, v) in s.iter().enumerate() {
                    let mean: u32 = [(0, 0), (1, 0), (0, 1), (1, 1)]
                        .iter()
                        .map(|(i, j)| u32::from(px(&big, 2 * x + i, 2 * y + j)[c]))
                        .sum::<u32>()
                        / 4;
                    total += u64::from(mean.abs_diff(u32::from(*v)));
                }
            }
        }
        let mean = total as f64 / (160.0 * 90.0 * 4.0);
        assert!(mean < 6.0, "{ops}: {mean}");
    }
}

#[test]
fn every_thread_draws_the_same_bytes() {
    let source = format!(
        "effect e() {{\n{PATTERN} | blur(3 + 5 * p) | transform(scale=1 + 0.2 * p, rotate=10 * p) | shift(r=(3 * p, 0))\n  picture\n}}"
    );
    let source = source.replace("  picture\n", "");
    let p = painter(&source, FRAME);
    let frames: Vec<Vec<u8>> = (0..12)
        .map(|f| {
            let mut c = Canvas::default();
            p.paint(seconds(f64::from(f) / 25.0), &mut c).unwrap();
            c.px
        })
        .collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..4)
            .map(|k| {
                let (p, frames) = (&p, &frames);
                s.spawn(move || {
                    for f in (0..12).rev().filter(|f| f % 4 == k) {
                        let mut c = Canvas::default();
                        p.paint(seconds(f64::from(f) / 25.0), &mut c).unwrap();
                        assert!(c.px == frames[f as usize], "frame {f}");
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    });
}

// ---- over the clip's picture ----

fn def(source: &str) -> EffectDef {
    EffectDef {
        source: source.to_string(),
        drawings: BTreeMap::new(),
        images: BTreeMap::new(),
        fonts: BTreeMap::new(),
        luts: BTreeMap::new(),
    }
}

fn footage(effects: &[(&str, &str)], frames: i64) -> Paint {
    Paint {
        clip: "c1".into(),
        fps: FPS,
        frame: FRAME,
        drawing: None,
        fx: effects
            .iter()
            .map(|(n, _)| EffectUse::new(*n, BTreeMap::new()))
            .collect(),
        effects: effects
            .iter()
            .map(|(n, s)| (n.to_string(), def(s)))
            .collect(),
        src_in: Time::ZERO,
        speed: Speed::ONE,
        pace: None,
        src_len: FPS.frames_to_time(frames),
        clip_frames: frames,
        inputs: vec![PaintInput {
            asset: "a1".into(),
            path: "/footage/a.mov".into(),
            fingerprint: "0000000000000001-1".into(),
            src_in: Time::ZERO,
            speed: Speed::ONE,
            pace: None,
            size: FRAME,
            picture: SourcePicture::default(),
            seek: Seek::Frame,
        }],
        look: None,
        crop: [0.0; 4],
        clips: Vec::new(),
        placed: None,
    }
}

fn composer(p: &Paint, alpha: bool) -> Composer {
    Composer::new(p, Arc::new(Library::new()), FRAME, alpha)
        .unwrap_or_else(|e| panic!("{}: {}", e.place, e.message))
}

/// Planes of a picture with detail: smooth luma with fine stripes, two chroma ramps; the bars
/// outside `inside` black.
fn planes(inside: Rect) -> Vec<u8> {
    let (w, h) = (FRAME.0 as usize, FRAME.1 as usize);
    let (cw, ch) = (w / 2, h / 2);
    let mut out = Vec::with_capacity(yuv::frame_len(FRAME.0, FRAME.1, false));
    let within = |x: usize, y: usize| {
        x >= inside.x as usize
            && x < (inside.x + inside.w) as usize
            && y >= inside.y as usize
            && y < (inside.y + inside.h) as usize
    };
    for y in 0..h {
        for x in 0..w {
            let v = if within(x, y) {
                40 + (x * 150 / w) + if x % 9 < 3 { 30 } else { 0 }
            } else {
                16
            };
            out.push(v as u8);
        }
    }
    for y in 0..ch {
        for x in 0..cw {
            out.push(if within(2 * x, 2 * y) {
                (70 + x) as u8
            } else {
                128
            });
        }
    }
    for y in 0..ch {
        for x in 0..cw {
            out.push(if within(2 * x, 2 * y) {
                (200 - y) as u8
            } else {
                128
            });
        }
    }
    out
}

fn run(c: &Composer, n: i64, input: &[u8], inside: Rect) -> Vec<u8> {
    let mut out = vec![0x5a; c.frame_len()];
    let picture = Picture {
        planes: Planes {
            w: FRAME.0,
            h: FRAME.1,
            data: input,
            alpha: false,
        },
        inside,
    };
    c.paint(n, Some(picture), &mut out)
        .unwrap_or_else(|e| panic!("{}: {}", e.place, e.message));
    out
}

/// The alpha plane of a yuva420p frame.
fn alpha_plane(frame: &[u8]) -> &[u8] {
    let n = (FRAME.0 * FRAME.1) as usize;
    &frame[frame.len() - n..]
}

#[test]
fn a_blurred_picture_keeps_its_edges_and_bars() {
    // Bars left and right: the picture is a rect, and blurring it leaves it one.
    let inside = Rect {
        x: 40,
        y: 0,
        w: 240,
        h: 180,
    };
    let input = planes(inside);
    let p = footage(&[("soft", "effect soft() {\n  picture | blur(6)\n}")], 10);
    let out = run(&composer(&p, true), 0, &input, inside);
    let a = alpha_plane(&out);
    for y in 0..180usize {
        for x in 0..320usize {
            let want = if (40..280).contains(&x) { 255 } else { 0 };
            assert_eq!(a[y * 320 + x], want, "{x},{y}");
        }
    }
    // On V1, the bars stay black and the picture's edge does not darken.
    let out = run(&composer(&p, false), 0, &input, inside);
    for y in [10usize, 90, 170] {
        assert_eq!(out[y * 320 + 20], 16);
        // The first column keeps the picture's brightness there (58 and stripes): blurred
        // with the black bars it would be far darker.
        let edge = out[y * 320 + 40];
        assert!(edge >= 58, "{edge}");
    }
    // Made smaller first, the picture is a shape whose edges soften.
    let p = footage(
        &[(
            "soft",
            "effect soft() {\n  picture | transform(scale=0.5) | blur(6)\n}",
        )],
        10,
    );
    let out = run(&composer(&p, true), 0, &input, inside);
    let a = alpha_plane(&out);
    assert_eq!(a[90 * 320 + 160], 255);
    let row: Vec<u8> = a[90 * 320..91 * 320].to_vec();
    assert!(row.iter().any(|&v| v > 0 && v < 255), "{row:?}");
}

#[test]
fn a_zoomed_picture_fills_the_frame_and_stays_opaque_when_blurred() {
    let full = Rect::full(FRAME.0, FRAME.1);
    let input = planes(full);
    let p = footage(
        &[
            (
                "push",
                "effect push() {\n  picture | transform(scale=1 + 0.1 * p)\n}",
            ),
            ("soft", "effect soft() {\n  picture | blur(3)\n}"),
        ],
        25,
    );
    let c = composer(&p, true);
    for n in [0, 12, 24] {
        let out = run(&c, n, &input, full);
        assert!(alpha_plane(&out).iter().all(|&a| a == 255), "frame {n}");
    }
}

#[test]
fn what_no_layer_changes_is_copied() {
    // A small square moved to the top left corner: everything else is the footage, bit for bit.
    let full = Rect::full(FRAME.0, FRAME.1);
    let input = planes(full);
    let p = footage(
        &[(
            "mark",
            r##"effect mark() {
  picture
  draw("""<svg viewBox="0 0 320 180"><rect x="150" y="80" width="20" height="20" fill="#fff"/></svg>""") | transform(pos=(0.25, 0.25), rotate=30)
}"##,
        )],
        10,
    );
    let out = run(&composer(&p, false), 0, &input, full);
    let n = (FRAME.0 * FRAME.1) as usize;
    for y in 0..180usize {
        for x in 0..320usize {
            if !(56..106).contains(&x) || !(20..70).contains(&y) {
                assert_eq!(out[y * 320 + x], input[y * 320 + x], "{x},{y}");
            }
        }
    }
    assert!(out[45 * 320 + 80] > 200, "the square is there");
    // Chroma far from it is copied too.
    assert_eq!(out[n + 80 * 160 + 140], input[n + 80 * 160 + 140]);
    // A picture whose operations change nothing (a transform that leaves it in the middle,
    // operations of no strength) is the footage, bit for bit, and lint calls it unchanged.
    let same = footage(
        &[(
            "same",
            "effect same() {\n  picture | transform(pos=(0.5, 0.5), rotate=360) | blur(0) | shift(r=(0, 0))\n}",
        )],
        10,
    );
    assert!(run(&composer(&same, false), 0, &input, full) == input);
    assert_eq!(facts(&same).effects[0].shows, Shows::PictureOnly);
}

#[test]
fn a_picture_in_a_rounded_frame_over_its_blurred_copy() {
    let full = Rect::full(FRAME.0, FRAME.1);
    let input = planes(full);
    let p = footage(
        &[(
            "card",
            "effect card() {\n  picture | blur(h * 0.03)\n  picture | transform(scale=0.8) | mask(round=h * 0.05)\n}",
        )],
        10,
    );
    let out = run(&composer(&p, true), 0, &input, full);
    assert!(alpha_plane(&out).iter().all(|&a| a == 255));
    // Inside the frame, the sharp picture made smaller: its stripes are there.
    let row = |y: usize| &out[y * 320..(y + 1) * 320];
    let detail = |r: &[u8], x0: usize, x1: usize| {
        (r[x0..x1].windows(2))
            .map(|p| p[0].abs_diff(p[1]))
            .max()
            .unwrap()
    };
    assert!(detail(row(90), 120, 200) > 15, "{:?}", &row(90)[120..200]);
    // Around it, the blurred copy: stripes gone.
    assert!(detail(row(5), 120, 200) <= 2, "{:?}", &row(5)[120..200]);
    // The corner of the frame (at 32, 18) is round: just inside it, the blurred copy shows.
    let corner = out[19 * 320 + 33];
    let blurred = out[5 * 320 + 33];
    assert!(
        i32::from(corner).abs_diff(i32::from(blurred)) < 6,
        "{corner} {blurred}"
    );
}

// ---- lint ----

fn facts(p: &Paint) -> Facts {
    composer(p, false)
        .facts(0)
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn lint_reads_layers_where_their_operations_put_them() {
    let title = r##"draw("""<svg viewBox="0 0 320 180"><text x="40" y="100" font-size="20" fill="#fff">Title</text></svg>""")"##;
    let one = |body: &str| {
        facts(&footage(
            &[("e", &format!("effect e() {{\n  picture\n  {body}\n}}"))],
            10,
        ))
    };
    let plain = one(title);
    let small = one(&format!("{title} | transform(scale=0.5)"));
    assert_eq!(small.texts.len(), 1);
    assert_eq!(small.texts[0].font_px, plain.texts[0].font_px / 2.0);
    // Halfway to the centre (160, 90).
    let (a, b) = (plain.texts[0].rect, small.texts[0].rect);
    assert!(
        (b[0] - (160.0 + (a[0] - 160.0) / 2.0)).abs() < 0.01,
        "{a:?} {b:?}"
    );
    // Moved out of the frame: no text, and what it draws lies outside.
    let away = one(&format!("{title} | transform(pos=(2, 0.5))"));
    assert!(away.texts.is_empty());
    assert_eq!(
        away.effects[0].shows,
        Shows::PictureOnly,
        "the picture is there, unchanged"
    );
    let alone = facts(&footage(
        &[(
            "e",
            &format!("effect e() {{\n  {title} | transform(pos=(2, 0.5))\n}}"),
        )],
        10,
    ));
    assert_eq!(alone.effects[0].shows, Shows::Nothing);
    assert!(alone.effects[0].outside.is_some());
    // Letters of a mask are a text the picture shows through; inverted, they are a hole.
    let letters = r##"mask("""<svg viewBox="0 0 320 180"><text x="20" y="120" font-size="80">BIG</text></svg>""""##;
    let through = facts(&footage(
        &[("e", &format!("effect e() {{\n  picture | {letters})\n}}"))],
        10,
    ));
    assert_eq!(through.texts.len(), 1);
    assert_eq!(
        (through.texts[0].text.as_str(), through.texts[0].font_px),
        ("BIG", 80.0)
    );
    assert_eq!(through.texts[0].place.span.line, 2);
    let hole = facts(&footage(
        &[(
            "e",
            &format!("effect e() {{\n  picture | {letters}, invert=true)\n}}"),
        )],
        10,
    ));
    assert!(hole.texts.is_empty());
    // What each part shows.
    let shows = |body: &str| {
        facts(&footage(
            &[("e", &format!("effect e() {{\n  {body}\n}}"))],
            10,
        ))
        .effects
    };
    let part = |shows| Part {
        shows,
        outside: None,
        inputs: Vec::new(),
    };
    assert_eq!(
        shows("picture | transform()"),
        vec![part(Shows::PictureOnly)]
    );
    assert_eq!(
        shows("picture | blend(\"multiply\")"),
        vec![part(Shows::PictureOnly)]
    );
    assert_eq!(shows("picture | blur(2)"), vec![part(Shows::Something)]);
    assert_eq!(
        shows("picture | transform(scale=0.5)"),
        vec![part(Shows::Something)]
    );
    assert_eq!(
        shows("picture | mask(\"<svg/>\")"),
        vec![part(Shows::Nothing)]
    );
    assert_eq!(
        shows("picture | transform(crop=(0.5, 0, 0.5, 0))"),
        vec![part(Shows::Nothing)]
    );
    assert_eq!(
        shows("picture | transform(pos=(-1, 0.5))"),
        vec![part(Shows::Nothing)]
    );
}

#[test]
fn eval_checks_the_drawings_of_masks() {
    let source = r##"effect e() {
  picture | mask("""<svg viewBox="0 0 320 180">
<rect width="10" height="10" fill="nonsense"/>
</svg>""")
}"##;
    let effect = Effect::compile(source, &Files::default()).unwrap();
    let bound = effect.bind(&BTreeMap::new(), stage(10)).unwrap();
    let e = check(&bound, &Library::new(), Time::ZERO).unwrap_err();
    assert!(e.message.contains("nonsense"), "{e}");
    assert_eq!(e.place.span.line, 3, "{e}");
}

/// Milliseconds per 1080p frame on one thread, median of 15 frames spread over the clip, for
/// each operation alone, the effects of the plan's acceptance and effects at the limits (run
/// with `--release --ignored --nocapture`).
#[test]
#[ignore = "a measurement"]
fn time_of_operations_at_1080p() {
    let size = (1920u32, 1080u32);
    let (w, h) = (size.0 as usize, size.1 as usize);
    // Luma: a ramp, fine stripes and noise; chroma: ramps.
    let mut input = Vec::with_capacity(yuv::frame_len(size.0, size.1, false));
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for y in 0..h {
        for x in 0..w {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let v = 30
                + (x + y) * 150 / (w + h)
                + if x % 7 < 2 { 25 } else { 0 }
                + (seed % 20) as usize;
            input.push(v as u8);
        }
    }
    for k in 0..2 {
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                input.push((60 + (if k == 0 { x } else { y }) * 120 / (w / 2)) as u8);
            }
        }
    }
    // A drawing whose text changes on every frame, so that it is drawn every time (a text that
    // repeats is drawn once): the blur of SVG over the whole frame (P12.1: 36 fps), and ours.
    let svg_blur = r##"draw("""<svg viewBox="0 0 {w} {h}"><defs><linearGradient id="g"><stop offset="0" stop-color="#123"/><stop offset="1" stop-color="#fc0"/></linearGradient><filter id="b" x="0" y="0" width="1" height="1"><feGaussianBlur stdDeviation="8"/></filter></defs><rect width="{w}" height="{h - frame * 0.001}" fill="url(#g)" filter="url(#b)"/></svg>""")"##;
    let svg_plain = r##"draw("""<svg viewBox="0 0 {w} {h}"><defs><linearGradient id="g"><stop offset="0" stop-color="#123"/><stop offset="1" stop-color="#fc0"/></linearGradient></defs><rect width="{w}" height="{h - frame * 0.001}" fill="url(#g)"/></svg>""")"##;
    let circle = r##"mask("""<svg viewBox="0 0 {w} {h}"><circle cx="{w / 2}" cy="{h / 2}" r="{h * 0.4}" fill="#fff"/></svg>""")"##;
    let band = r##"mask("""<svg viewBox="0 0 {w} {h}"><rect x="0" y="{h * 0.6}" width="{w}" height="{h * 0.1}" fill="#fff"/></svg>""")"##;
    let many = |op: &str, n: usize| vec![op; n].join(" | ");
    let cases: Vec<(String, String)> = vec![
        ("identity (picture)".into(), "picture".into()),
        (
            "a full-frame drawing, drawn every frame".into(),
            format!("picture\n  {svg_plain}"),
        ),
        (
            "the same with SVG's blur 8 (resvg)".into(),
            format!("picture\n  {svg_blur}"),
        ),
        (
            "the same, then blur(8)".into(),
            format!("picture\n  {svg_plain} | blur(8)"),
        ),
        (
            "transform(scale=1.2)".into(),
            "picture | transform(scale=1.2)".into(),
        ),
        (
            "transform(scale=0.8)".into(),
            "picture | transform(scale=0.8)".into(),
        ),
        (
            "transform(scale=0.3)".into(),
            "picture | transform(scale=0.3)".into(),
        ),
        (
            "transform(rotate=10)".into(),
            "picture | transform(rotate=10)".into(),
        ),
        (
            "transform(rotate=10, scale=0.5)".into(),
            "picture | transform(rotate=10, scale=0.5)".into(),
        ),
        (
            "transform(pos=(0.6, 0.5)) whole pixels".into(),
            "picture | transform(pos=(0.6, 0.5))".into(),
        ),
        (
            "transform(crop=(0.1, 0.1, 0.1, 0.1))".into(),
            "picture | transform(crop=(0.1, 0.1, 0.1, 0.1))".into(),
        ),
        (
            "transform(opacity=0.5)".into(),
            "picture | transform(opacity=0.5)".into(),
        ),
        ("mask(round=54)".into(), "picture | mask(round=54)".into()),
        ("mask(circle drawing)".into(), format!("picture | {circle}")),
        (
            "blend(\"multiply\") over the picture".into(),
            "picture\n  picture | blend(\"multiply\")".into(),
        ),
        (
            "blend(\"soft_light\") over the picture".into(),
            "picture\n  picture | blend(\"soft_light\")".into(),
        ),
        ("blur(1)".into(), "picture | blur(1)".into()),
        ("blur(2)".into(), "picture | blur(2)".into()),
        ("blur(4)".into(), "picture | blur(4)".into()),
        ("blur(7.9)".into(), "picture | blur(7.9)".into()),
        ("blur(8)".into(), "picture | blur(8)".into()),
        ("blur(40)".into(), "picture | blur(40)".into()),
        ("blur(480), the limit".into(), "picture | blur(480)".into()),
        ("sharpen(1)".into(), "picture | sharpen(1)".into()),
        (
            "sharpen(1, radius=6)".into(),
            "picture | sharpen(1, radius=6)".into(),
        ),
        ("pixelate(24)".into(), "picture | pixelate(24)".into()),
        ("vignette()".into(), "picture | vignette()".into()),
        ("grain(0.1)".into(), "picture | grain(0.1)".into()),
        (
            "grain(0.1, size=3)".into(),
            "picture | grain(0.1, size=3)".into(),
        ),
        (
            "shift(r=(6, 0), b=(-6, 0))".into(),
            "picture | shift(r=(6, 0), b=(-6, 0))".into(),
        ),
        (
            "shift(r=(2.5, 1.5))".into(),
            "picture | shift(r=(2.5, 1.5))".into(),
        ),
        (
            "card: rounded frame over its blurred copy".into(),
            "picture | blur(h * 0.04)\n  picture | transform(scale=0.8) | mask(round=h * 0.05)"
                .into(),
        ),
        (
            "glitch: shifted copies".into(),
            format!(
                "picture | shift(r=(12, 0), b=(-12, 0))\n  picture | transform(pos=(0.55, 0.5)) | {band}"
            ),
        ),
        (
            "push-in: transform(scale=1 + 0.25 p)".into(),
            "picture | transform(scale=1 + 0.25 * p)".into(),
        ),
        (
            "limit: 32 x blur(480)".into(),
            format!(
                "picture | {}\n  picture | {}",
                many("blur(480)", 16),
                many("blur(480)", 16)
            ),
        ),
        (
            "limit: 32 x blur(7.9)".into(),
            format!(
                "picture | {}\n  picture | {}",
                many("blur(7.9)", 16),
                many("blur(7.9)", 16)
            ),
        ),
        (
            "limit: 32 x transform(rotate=10), grain(0.1)".into(),
            format!(
                "picture | {}\n  picture | {}",
                many("transform(rotate=10) | grain(0.1)", 8),
                many("transform(rotate=10) | grain(0.1)", 8)
            ),
        ),
        (
            "limit: 32 x sharpen(1, radius=480)".into(),
            format!(
                "picture | {}\n  picture | {}",
                many("sharpen(1, radius=480)", 16),
                many("sharpen(1, radius=480)", 16)
            ),
        ),
    ];
    let full = Rect::full(size.0, size.1);
    println!("| operation | ms per frame | fps |\n|---|---|---|");
    for (name, body) in cases {
        if std::env::var("ONLY").is_ok_and(|o| !name.starts_with(&o)) {
            continue;
        }
        let source = format!("effect e() {{\n  {body}\n}}");
        let mut p = footage(&[("e", &source)], 100);
        p.frame = size;
        p.inputs[0].size = size;
        let c = Composer::new(&p, Arc::new(Library::new()), size, false)
            .unwrap_or_else(|e| panic!("{name}: {}: {}", e.place, e.message));
        let mut out = vec![0; c.frame_len()];
        let mut times: Vec<f64> = (0..15)
            .map(|k| {
                let pic = Picture {
                    planes: Planes {
                        w: size.0,
                        h: size.1,
                        data: &input,
                        alpha: false,
                    },
                    inside: full,
                };
                let t = std::time::Instant::now();
                c.paint(k * 7 + 1, Some(pic), &mut out)
                    .unwrap_or_else(|e| panic!("{name}: {}: {}", e.place, e.message));
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!("| {name} | {:.1} | {:.0} |", times[7], 1000.0 / times[7]);
    }
}
