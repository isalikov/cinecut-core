//! Operations on the layers of an effect end to end (P12.6) on real FFmpeg output: a picture in
//! a rounded frame over its own blurred copy, a glitch from shifted copies and a push-in on V1,
//! each compared with the same picture computed here from the plain frames; the preview shows
//! the same composition; a mask drawn from a file is kept in the project and drawn from there
//! when the file is gone; a mask that cannot be drawn is refused at eval with its place.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply};
use cinecut_media::CancelToken;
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

fn eval(e: &mut Engine, code: &str) -> Reply {
    e.eval(code, &EvalOpts::default(), &CancelToken::new())
}

fn ok(e: &mut Engine, code: &str) -> String {
    let r = eval(e, code);
    assert!(r.ok, "{code}\n{}", r.text);
    r.text
}

fn export(e: &mut Engine, kind: &str, out: &str) -> Reply {
    let r = e.export(
        &ExportReq {
            kind: Some(kind.into()),
            out: Some(out.into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r
}

const W: usize = 320;
const H: usize = 180;

/// A frame as RGB floats, row-major.
#[derive(Clone)]
struct Frame(Vec<[f64; 3]>);

impl Frame {
    fn at(&self, x: usize, y: usize) -> [f64; 3] {
        self.0[y * W + x]
    }

    /// Bilinear at a point in pixel units (centres at +0.5), edges repeated.
    fn sample(&self, x: f64, y: f64) -> [f64; 3] {
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let clamp = |v: f64, n: usize| (v.max(0.0) as usize).min(n - 1);
        let (xa, xb) = (clamp(x0, W), clamp(x0 + 1.0, W));
        let (ya, yb) = (clamp(y0, H), clamp(y0 + 1.0, H));
        let mut out = [0.0; 3];
        for (c, o) in out.iter_mut().enumerate() {
            let top = self.at(xa, ya)[c] * (1.0 - tx) + self.at(xb, ya)[c] * tx;
            let bottom = self.at(xa, yb)[c] * (1.0 - tx) + self.at(xb, yb)[c] * tx;
            *o = top * (1.0 - ty) + bottom * ty;
        }
        out
    }

    /// A Gaussian blur of `sigma` pixels whose edges go on as they are.
    fn blurred(&self, sigma: f64) -> Frame {
        let r = (sigma * 4.0).ceil() as i64;
        let k: Vec<f64> = (-r..=r)
            .map(|i| (-(i * i) as f64 / (2.0 * sigma * sigma)).exp())
            .collect();
        let sum: f64 = k.iter().sum();
        let pass = |src: &Frame, horizontal: bool| {
            let mut out = vec![[0.0; 3]; W * H];
            for y in 0..H {
                for x in 0..W {
                    let mut acc = [0.0; 3];
                    for (j, kv) in k.iter().enumerate() {
                        let d = j as i64 - r;
                        let (sx, sy) = if horizontal {
                            ((x as i64 + d).clamp(0, W as i64 - 1) as usize, y)
                        } else {
                            (x, (y as i64 + d).clamp(0, H as i64 - 1) as usize)
                        };
                        let v = src.at(sx, sy);
                        for c in 0..3 {
                            acc[c] += v[c] * kv / sum;
                        }
                    }
                    out[y * W + x] = acc;
                }
            }
            Frame(out)
        };
        pass(&pass(self, true), false)
    }
}

/// Every frame of a file, decoded to RGB at 320x180.
fn frames(file: &Path) -> Vec<Frame> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args([
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "320x180", "pipe:1",
        ])
        .output()
        .unwrap();
    out.stdout
        .as_chunks::<{ W * H * 3 }>()
        .0
        .iter()
        .map(|c| {
            Frame(
                c.as_chunks::<3>()
                    .0
                    .iter()
                    .map(|p| p.map(f64::from))
                    .collect(),
            )
        })
        .collect()
}

/// The mean difference of `got` and `want` over the pixels `inside` takes, per channel value.
fn diff(
    got: &Frame,
    want: impl Fn(usize, usize) -> [f64; 3],
    inside: impl Fn(usize, usize) -> bool,
) -> f64 {
    let (mut sum, mut n) = (0.0, 0usize);
    for y in 0..H {
        for x in 0..W {
            if inside(x, y) {
                let (a, b) = (got.at(x, y), want(x, y));
                sum += (0..3).map(|c| (a[c] - b[c]).abs()).sum::<f64>();
                n += 3;
            }
        }
    }
    assert!(n > 0);
    sum / n as f64
}

/// The static bars of `shots.mp4` (3 s to 5 s), plain, in a rounded frame over their blurred
/// copy, in a glitch and pushed in.
const FILM: &str = r##"project(fps=30, size=(320,180))
src = load("shots.mp4")
effect card(r=0.06) {
  picture | blur(h * 0.04)
  picture | transform(scale=0.8) | mask(round=h * r)
}
effect glitch(k=1) {
  picture | shift(r=(4 * k, 0), b=(-4 * k, 0))
  picture | transform(pos=(0.5 + 0.05 * k, 0.5)) | mask("""<svg viewBox="0 0 {w} {h}"><rect x="0" y="{h * 0.6}" width="{w}" height="{h * 0.1}" fill="#fff"/></svg>""")
}
effect push(to=1.25) {
  picture | transform(scale=1 + (to - 1) * p)
}
timeline(src | trim(3s, 4s), src | trim(3s, 4s) | card(), src | trim(3s, 4s) | glitch(), src | trim(3s, 5s) | push())
"##;

#[test]
fn a_card_a_glitch_and_a_push_in_on_v1() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("treated");
    let mut e = engine(&dir, None);
    let text = ok(&mut e, FILM);
    assert!(!text.contains("WARN"), "{text}");
    export(&mut e, "final", "film.mp4");
    let film = frames(&dir.join("film.mp4"));
    assert_eq!(film.len(), 150);
    let plain = &film[15];
    // The bars do not move: the plain part is the same in every frame.
    assert!(diff(&film[2], |x, y| plain.at(x, y), |_, _| true) < 1.0);
    if let Ok(keep) = std::env::var("CINECUT_FX_PNG_DIR") {
        for k in [15, 45, 75, 149] {
            let _ = Command::new("ffmpeg")
                .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"])
                .arg(dir.join("film.mp4"))
                .args(["-vf", &format!("select=eq(n\\,{k})"), "-frames:v", "1"])
                .arg(Path::new(&keep).join(format!("treated_{k}.png")))
                .status();
        }
    }

    // The card: inside a frame of 0.8 the sharp picture made smaller, around it the picture
    // blurred with sigma 7.2 px; corners rounded with a radius of 10.8 px.
    let card = &film[45];
    let blur = plain.blurred(180.0 * 0.04);
    let (x0, y0, x1, y1, r) = (32.0, 18.0, 288.0, 162.0, 10.8);
    // How far a pixel's centre is inside the rounded frame (negative: outside).
    let depth = |x: usize, y: usize| {
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        let cx = px.clamp(x0 + r, x1 - r);
        let cy = py.clamp(y0 + r, y1 - r);
        r - ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
    };
    let sharp = |x: usize, y: usize| {
        let at = |v: f64, c: f64| c + (v - c) / 0.8;
        plain.sample(at(x as f64 + 0.5, 160.0), at(y as f64 + 0.5, 90.0))
    };
    let inside = diff(card, sharp, |x, y| depth(x, y) > 1.5);
    let around = diff(card, |x, y| blur.at(x, y), |x, y| depth(x, y) < -1.5);
    let border = diff(
        card,
        |x, y| blur.at(x, y),
        |x, y| x < 3 || y < 3 || x >= W - 3 || y >= H - 3,
    );
    // The corners: between the rounded frame and a square one.
    let corners = diff(
        card,
        |x, y| blur.at(x, y),
        |x, y| {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            depth(x, y) < -1.0 && px > x0 + 1.0 && px < x1 - 1.0 && py > y0 + 1.0 && py < y1 - 1.0
        },
    );
    // A picture that is not made smaller, or not blurred, is far from these.
    let unscaled = diff(card, |x, y| plain.at(x, y), |x, y| depth(x, y) > 1.5);
    let unblurred = diff(card, |x, y| plain.at(x, y), |x, y| depth(x, y) < -1.5);
    println!(
        "card: inside {inside:.2} (unscaled {unscaled:.2}), around {around:.2} (unblurred {unblurred:.2}), border {border:.2}, corners {corners:.2}"
    );
    assert!(
        inside < 3.0 && unscaled > 3.0 * inside,
        "{inside} {unscaled}"
    );
    assert!(
        around < 3.0 && unblurred > 3.0 * around,
        "{around} {unblurred}"
    );
    assert!(border < 3.0, "no dark edges: {border}");
    assert!(corners < 4.0, "round corners: {corners}");

    // The glitch: the red channel 4 px to the right, the blue 4 px to the left, and a band of
    // the picture 16 px to the right from 108 to 126.
    let glitch = &film[75];
    let split = |x: usize, y: usize| {
        let from = |d: f64| plain.sample(x as f64 + 0.5 - d, y as f64 + 0.5);
        [from(4.0)[0], from(0.0)[1], from(-4.0)[2]]
    };
    // Inside the band, away from its edges and from where the top bars end (at 120: a change
    // of colour from line to line that the 4:2:0 frames of FFmpeg and of the effect carry a
    // little differently).
    let band = |x: usize, y: usize| x >= 20 && ((110..117).contains(&y) || (123..125).contains(&y));
    // Away from the band and its edges (the chroma of 4:2:0 spans two lines).
    let apart = |x: usize, y: usize| !(104..130).contains(&y) && (8..W - 8).contains(&x);
    let shifted = diff(glitch, split, apart);
    let unshifted = diff(glitch, |x, y| plain.at(x, y), apart);
    let moved = diff(
        glitch,
        |x, y| plain.sample(x as f64 + 0.5 - 16.0, y as f64 + 0.5),
        band,
    );
    let unmoved = diff(glitch, |x, y| plain.at(x, y), band);
    println!(
        "glitch: channels {shifted:.2} (unshifted {unshifted:.2}), band {moved:.2} (unmoved {unmoved:.2})"
    );
    assert!(
        shifted < 4.0 && unshifted > 2.0 * shifted,
        "{shifted} {unshifted}"
    );
    assert!(moved < 3.0 && unmoved > 5.0 * moved, "{moved} {unmoved}");

    // The push-in: frame k of 60 (p = k / 59) is the picture made 1 + 0.25 p times larger
    // about the middle, edge to edge, and nothing dark comes in at the edges.
    for k in [0usize, 20, 40, 59] {
        let at = |s: f64| {
            move |x: usize, y: usize| {
                let m = |v: f64, c: f64| c + (v - c) / s;
                plain.sample(m(x as f64 + 0.5, 160.0), m(y as f64 + 0.5, 90.0))
            }
        };
        let s = 1.0 + 0.25 * k as f64 / 59.0;
        let got = &film[90 + k];
        let right = diff(got, at(s), |_, _| true);
        let edges = diff(got, at(s), |x, y| {
            x < 3 || y < 3 || x >= W - 3 || y >= H - 3
        });
        let late = diff(got, at(s + 0.02), |_, _| true);
        println!("push {k}: {right:.2} (scale 0.02 larger {late:.2}), edges {edges:.2}");
        assert!(right < 2.5 && edges < 3.0, "frame {k}: {right} {edges}");
        if k > 0 {
            assert!(late > 1.3 * right, "frame {k}: {right} {late}");
        }
    }

    // The preview shows the same composition (smaller, so within a looser bound).
    export(&mut e, "preview", "preview.mp4");
    let preview = frames(&dir.join("preview.mp4"));
    assert_eq!(preview.len(), film.len());
    for k in [45, 75, 120] {
        let d = diff(&preview[k], |x, y| film[k].at(x, y), |_, _| true);
        assert!(d < 8.0, "preview frame {k}: {d:.2}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A folder with a drawing for a mask: a hole in the middle.
fn mask_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cinecut-treated-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("masks")).unwrap();
    std::fs::write(
        d.join("masks/hole.svg"),
        r##"<svg viewBox="0 0 {w} {h}"><circle cx="{w / 2}" cy="{h / 2}" r="{h * size}" fill="#fff"/></svg>"##,
    )
    .unwrap();
    d.canonicalize().unwrap()
}

const HOLE: &str = r##"project(fps=30, size=(320,180))
effect hole(s=0.3) {
  fill("#204080")
  picture | mask("masks/hole.svg", size=s)
}
card = draw("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h}" fill="#ffffff"/></svg>""", dur=1s) | hole()
timeline(card)
"##;

fn watch_png(e: &mut Engine, target: &str) -> Reply {
    let req = cinecut_engine::WatchReq {
        target: target.into(),
        mode: Some("frames".into()),
        times: Some(vec![serde_json::json!("0.5s")]),
        size: Some(320),
        format: Some("png".into()),
        ..cinecut_engine::WatchReq::default()
    };
    let r = e.watch(&req, &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r
}

#[test]
fn a_mask_from_a_file_is_kept_in_the_project() {
    let dir = mask_dir("kept");
    let mut e = engine(&dir, None);
    ok(&mut e, HOLE);
    let r = e.tx("save", None, Some("edit.cinecut"));
    assert!(r.ok, "{}", r.text);
    let saved = std::fs::read_to_string(dir.join("edit.cinecut")).unwrap();
    assert!(
        saved.contains("\"masks/hole.svg\": \"<svg viewBox=") && saved.contains("r=\\\"{h * size}"),
        "{saved}"
    );
    let first = watch_png(&mut e, "card");
    // The file is gone: the project still draws the mask as it was.
    std::fs::remove_file(dir.join("masks/hole.svg")).unwrap();
    let mut again = engine(&dir, Some("edit.cinecut"));
    let lint = again.inspect(
        &InspectReq {
            q: Some("lint".into()),
            ..InspectReq::default()
        },
        &CancelToken::new(),
    );
    assert!(!lint.text.contains("ERROR"), "{}", lint.text);
    let second = watch_png(&mut again, "card");
    assert_eq!(first.images[0].data, second.images[0].data);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_mask_that_cannot_be_drawn_is_refused_at_eval() {
    let dir = mask_dir("refused");
    let mut e = engine(&dir, None);
    let bad = HOLE.replace(
        "picture | mask(\"masks/hole.svg\", size=s)",
        "picture | mask(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><foreignObject width=\"{10 * s}\" height=\"10\"/></svg>\"\"\")",
    );
    let r = eval(&mut e, &bad);
    assert!(!r.ok, "{}", r.text);
    let first = r.text.lines().next().unwrap_or_default();
    // The element is named at its place in the script.
    assert_eq!(
        first,
        "ERR line 6:111: hole on clip 'card', frame 0: line 4:48: <foreignObject> is not drawn: HTML and other foreign content are not drawn; write the text with <text>",
    );
    // A value out of range names the operation, its place and the frame (eval looks at the
    // first, middle and last frames of each use).
    let far = HOLE.replace(
        "picture | mask(\"masks/hole.svg\", size=s)",
        "picture | blur(w * p * s * 4)",
    );
    let r = eval(&mut e, &far);
    assert!(!r.ok, "{}", r.text);
    assert_eq!(
        r.text.lines().next().unwrap_or_default(),
        "ERR line 6:111: hole on clip 'card', frame 15: line 4:18: blur: radius 198.6207 is outside 0..80 (0.25 of the frame's larger side)"
    );
    let _ = std::fs::remove_dir_all(dir);
}
