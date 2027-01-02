//! Following objects through a film (D67), against real FFmpeg. Two objects move across
//! footage, one hidden for 0.4 s; an effect draws a mark at each follow's place. In every frame
//! of the film each mark lies on its object (or is missing where the object is hidden): in a
//! trimmed clip, at 2x and 0.5x, across a freeze, in both halves of a split, in turned phone
//! footage, in 25 fps footage in a 30 fps film, in a sequence used twice, and on an overlay with
//! a crop; one follow serves many clips, and one effect reads two follows. A range and a render
//! in parts show the marks of the whole. Eval's reply and `inspect q=effects` give the follows'
//! stretches as text and as data. The `hide` of EFFECTS.md leaves no face open in any frame:
//! before and after the follow's range, at its one lost frame at 0.5x, at 2x, held and at 25 fps,
//! and in dissolves.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::watch::WatchReq;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply};
use cinecut_media::CancelToken;
use cinecut_media::process::Progress;
use cinecut_model::follow::{QUANTUM, Seen};
use cinecut_model::{FLICKS, PlacedKind, Time};
use cinecut_perception::Image;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

const W: usize = 480;
const H: usize = 270;

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `walk.mp4` (30 fps) and `walk25.mp4` (25 fps), 2.8 s at 480x270 over a grey pattern: object
/// A (orange) moves right along the top at 150 px/s, object B (teal) left along the bottom, and
/// a grey box hides B from 1.5 to 1.9 s. `turned.mp4` is `walk.mp4` shown turned by 90°, as a
/// phone films upright.
fn footage() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let object = |body: &str, grid: &str, rate: u32| {
            format!(
                "color=c={body}:s=36x36:r={rate},drawgrid=w=9:h=9:t=2:c={grid},drawbox=x=10:y=10:w=16:h=16:c=0x102060:t=fill"
            )
        };
        let mut jobs = Vec::new();
        for (name, rate) in [("walk", 30), ("walk25", 25)] {
            let scene = format!(
                "testsrc2=s=480x270:r={rate}:d=2.8,hue=s=0[bg];{}[a];{}[b];[bg][a]overlay=x='round(8+150*t)':y='round(40+30*sin(2.5*t))':shortest=1[ba];[ba][b]overlay=x='round(436-150*t)':y='round(180+25*sin(3*t))':shortest=1,drawbox=x=140:y=150:w=116:h=96:c=0x808080:t=fill:enable='between(t,1.5,1.9)',format=yuv420p",
                object("0xd04020", "0xf0e040", rate),
                object("0x1090b0", "0x30e0ff", rate)
            );
            jobs.push(common::job(&[
                "-f",
                "lavfi",
                "-i",
                &scene,
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "14",
                "-g",
                "30",
                "-threads",
                "2",
                &format!("{name}.mp4"),
            ]));
        }
        jobs.push(common::job(&[
            "-display_rotation",
            "90",
            "-i",
            "walk.mp4",
            "-c",
            "copy",
            "turned.mp4",
        ]));
        common::kept("follow", &jobs)
    })
}

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("follow.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn workdir(tag: &str) -> PathBuf {
    let src = footage();
    let dir = std::env::temp_dir().join(format!("cinecut-follow-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["walk.mp4", "walk25.mp4", "turned.mp4"] {
        std::fs::copy(src.join(f), dir.join(f)).unwrap();
    }
    dir.canonicalize().unwrap()
}

fn eval(e: &mut Engine, code: &str) -> Reply {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) -> String {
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
    r.text
}

/// A group of pixels: how many, and their middle.
#[derive(Debug, Clone, Copy, Default)]
struct Blob {
    n: usize,
    x: f64,
    y: f64,
}

impl Blob {
    fn dist(&self, o: &Blob) -> f64 {
        (self.x - o.x).hypot(self.y - o.y)
    }
}

/// The largest group of touching pixels among `px` (indices into a frame): stray pixels where
/// colours bleed into each other are left out.
fn largest(px: &[usize]) -> Blob {
    let mut in_set = vec![false; W * H];
    for &i in px {
        in_set[i] = true;
    }
    let mut best: Vec<usize> = Vec::new();
    for &start in px {
        if !in_set[start] {
            continue;
        }
        in_set[start] = false;
        let mut group = vec![start];
        let mut k = 0;
        while k < group.len() {
            let i = group[k];
            k += 1;
            let (x, y) = (i % W, i / W);
            let near = [
                (x > 0).then(|| i - 1),
                (x + 1 < W).then(|| i + 1),
                (y > 0).then(|| i - W),
                (y + 1 < H).then(|| i + W),
            ];
            for j in near.into_iter().flatten() {
                if in_set[j] {
                    in_set[j] = false;
                    group.push(j);
                }
            }
        }
        if group.len() > best.len() {
            best = group;
        }
    }
    let n = best.len();
    if n == 0 {
        return Blob::default();
    }
    let sum = |f: &dyn Fn(usize) -> usize| best.iter().map(|&i| f(i) as f64 + 0.5).sum::<f64>();
    Blob {
        n,
        x: sum(&|i| i % W) / n as f64,
        y: sum(&|i| i / W) / n as f64,
    }
}

/// What a frame shows: objects A and B (without their dark middles) and the marks drawn at
/// their places (green for A, magenta for B).
#[derive(Debug, Clone, Copy, Default)]
struct Shown {
    a: Blob,
    b: Blob,
    mark_a: Blob,
    mark_b: Blob,
}

/// Every frame of `file` as it is stored (also footage of a variable rate), in order.
fn measure(file: &Path) -> Vec<Shown> {
    let mut child = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args([
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut buf = vec![0u8; W * H * 3];
    let mut frames = Vec::new();
    while out.read_exact(&mut buf).is_ok() {
        let mut kinds: [Vec<usize>; 4] = Default::default();
        for (i, px) in buf.as_chunks::<3>().0.iter().enumerate() {
            let [r, g, b] = px.map(i32::from);
            let kind = if g - r > 150 && g - b > 150 {
                2
            } else if r - g > 150 && b - g > 150 {
                3
            } else if r - b > 100 {
                0
            } else if b - r > 100 {
                1
            } else {
                continue;
            };
            kinds[kind].push(i);
        }
        let [a, b, mark_a, mark_b] = kinds.map(|px| largest(&px));
        frames.push(Shown {
            a,
            b,
            mark_a,
            mark_b,
        });
    }
    assert!(child.wait().unwrap().success());
    frames
}

/// The box of object `i` (0: A, 1: B) in frame `k` of `file`, as measured: centre and size as
/// fractions of the picture, written as `follow()` takes it.
fn box_at(file: &Path, k: usize, i: usize) -> [f64; 4] {
    let s = measure(file)[k];
    let b = if i == 0 { s.a } else { s.b };
    assert!(b.n > 1000, "{s:?}");
    [
        b.x / W as f64,
        b.y / H as f64,
        36.0 / W as f64,
        36.0 / H as f64,
    ]
}

/// `box=(…)` of `r`.
fn text(r: [f64; 4]) -> String {
    let [x, y, w, h] = r.map(|v| format!("{v:.5}"));
    format!("box=({x}, {y}, {w}, {h})")
}

/// The film: the same effect on clips of every kind of time map, turned and 25 fps footage, a
/// sequence used twice and, over a gap, an overlay with a crop. The boxes are where the objects
/// are in the footage; in the turned footage, a point (x, y) of the picture shows at (y, 1 - x).
fn film(dir: &Path) -> String {
    let walk = dir.join("walk.mp4");
    let walk25 = dir.join("walk25.mp4");
    let (a, b, b2) = (
        box_at(&walk, 15, 0),
        box_at(&walk, 15, 1),
        box_at(&walk, 69, 1),
    );
    let turn = |[x, y, w, h]: [f64; 4]| [y, 1.0 - x, h, w];
    let (a25, b25, b25_2) = (
        box_at(&walk25, 12, 0),
        box_at(&walk25, 12, 1),
        box_at(&walk25, 58, 1),
    );
    format!(
        r##"project(fps=30, size=(480,270))
walk = load("walk.mp4")
turned = load("turned.mp4")
walk25 = load("walk25.mp4")
a = follow(walk, {}, at=0.5s, from=0s, to=2.8s)
b = follow(walk, {}, at=0.5s, from=0s, to=2.8s)
b = follow(b, {}, at=2.3s)
ta = follow(turned, {}, at=0.5s, from=0s, to=2.8s)
tb = follow(turned, {}, at=0.5s, from=0s, to=2.8s)
tb = follow(tb, {}, at=2.3s)
a25 = follow(walk25, {}, at=0.48s, from=0s, to=2.8s)
b25 = follow(walk25, {}, at=0.48s, from=0s, to=2.8s)
b25 = follow(b25, {}, at=2.32s)
effect marks(a, b) {{
  picture
  draw("""<svg viewBox="0 0 {{w}} {{h}}">{{if a.seen}}<rect x="{{w * a.x - 4}}" y="{{h * a.y - 4}}" width="8" height="8" fill="#00ff00"/>{{end}}{{if b.seen}}<rect x="{{w * b.x - 4}}" y="{{h * b.y - 4}}" width="8" height="8" fill="#ff00ff"/>{{end}}</svg>""")
}}
plain = walk | trim(0.2s, 1.2s) | marks(a=a, b=b)
fast = walk | trim(0.4s, 2.4s) | speed(2) | marks(a=a, b=b)
slow = walk | trim(1.3s, 1.8s) | speed(0.5) | marks(a=a, b=b)
held = walk | trim(0.6s, 1.4s) | freeze(at=1s, dur=0.3s) | marks(a=a, b=b)
cut = walk | trim(1.6s, 2.6s) | marks(a=a, b=b)
up = turned | trim(0.3s, 1.3s) | marks(a=ta, b=tb)
pal = walk25 | trim(1.2s, 2.2s) | marks(a=a25, b=b25)
s1 = walk | trim(2s, 2.5s) | marks(a=a, b=b)
s2 = walk | trim(0.1s, 0.4s) | marks(a=a, b=b)
sq = sequence(s1, s2)
timeline(plain, fast, slow, held, cut, up, pal, sq, gap(1s), sq)
split(cut, at=0.5s)
pip = place(walk | trim(0.2s, 1.2s) | marks(a=a, b=b) | transform(crop=(0.1, 0.05, 0.3, 0.05), scale=0.6), at=7.9s)
"##,
        text(a),
        text(b),
        text(b2),
        text(turn(a)),
        text(turn(b)),
        text(turn(b2)),
        text(a25),
        text(b25),
        text(b25_2),
    )
}

/// Where a clip's footage shows in the film: the clip, the rect of its picture (x, y, w, h in
/// pixels) and how large the footage shows.
#[derive(Debug, Clone)]
struct Shows {
    clip: String,
    rect: [f64; 4],
    scale: f64,
}

/// What each frame of the film shows (`None`: a gap).
fn expected(e: &Engine) -> Vec<Option<Shows>> {
    let p = e.project();
    let mut out = Vec::new();
    for x in p.layout() {
        let s = match &x.kind {
            // Upright 270x480 fitted to 152x270 in the middle.
            PlacedKind::Clip { clip, asset, .. } if asset == "turned" => Some(Shows {
                clip: clip.clone(),
                rect: [164.0, 0.0, 152.0, 270.0],
                scale: 270.0 / 480.0,
            }),
            PlacedKind::Clip { clip, .. } => Some(Shows {
                clip: clip.clone(),
                rect: [0.0, 0.0, 480.0, 270.0],
                scale: 1.0,
            }),
            _ => None,
        };
        out.extend((0..x.frames).map(|_| s.clone()));
    }
    for o in p.overlay_layout() {
        // The crop leaves 288x243 of the picture, fitted to 320x270 and made 0.6 as large.
        let s = Shows {
            clip: o.clip.clone(),
            rect: [144.0, 54.0, 192.0, 162.0],
            scale: 270.0 / 243.0 * 0.6,
        };
        for k in o.start..o.start + o.frames {
            out[k as usize] = Some(s.clone());
        }
    }
    out
}

/// For each clip and object: frames checked, the largest distance of a mark from its object,
/// and the mean offset (x, y).
#[derive(Debug, Clone, Copy, Default)]
struct Fit {
    frames: usize,
    largest: f64,
    sum: (f64, f64),
}

/// Every mark on the picture lies on its object, and an object wholly in view has its mark
/// unless it is hidden. Within a frame a mark may be off by measuring (marks and objects at
/// fractions of a pixel, found by their colour): by 2 px, or 3 px in a picture shown smaller than
/// 0.75, whose objects are measured in fewer, blurred pixels (up to 2.2 px off in the turned
/// clip on FFmpeg 8.0, whose places are exact). Over a clip a mark must be off by less than 0.4
/// of the object's move in a frame on average, which a mark one frame early or late is off by:
/// the objects move 5 px a frame of 30 fps footage at full size.
fn marks_on_objects(
    frames: &[Shown],
    expected: &[Option<Shows>],
) -> (BTreeMap<String, [Fit; 2]>, Vec<String>) {
    assert_eq!(frames.len(), expected.len(), "frame count");
    let mut fits: BTreeMap<String, [Fit; 2]> = BTreeMap::new();
    let mut failed = Vec::new();
    for (k, (s, shows)) in frames.iter().zip(expected).enumerate() {
        let Some(shows) = shows else {
            if s.a.n + s.b.n + s.mark_a.n + s.mark_b.n >= 10 {
                failed.push(format!("frame {k}: a gap shows {s:?}"));
            }
            continue;
        };
        // Object pixels without the dark middle: 36² - 16².
        let whole = 1040.0 * shows.scale * shows.scale;
        let [rx, ry, rw, rh] = shows.rect;
        let on_picture = |b: &Blob| b.x >= rx && b.x < rx + rw && b.y >= ry && b.y < ry + rh;
        for (i, (obj, mark)) in [(s.a, s.mark_a), (s.b, s.mark_b)].into_iter().enumerate() {
            let clip = &shows.clip;
            // In a picture larger than the frame, what the frame's edge cuts has no middle to measure.
            let half = 18.0 * shows.scale + 1.0;
            let cut = obj.x.min(W as f64 - obj.x) < half || obj.y.min(H as f64 - obj.y) < half;
            if shows.scale > 1.0 && cut {
                continue;
            }
            if (obj.n as f64) >= 0.85 * whole {
                if mark.n < 8 {
                    failed.push(format!(
                        "frame {k} ({clip}): object {i} without its mark: {s:?}"
                    ));
                    continue;
                }
                let d = mark.dist(&obj);
                let most = if shows.scale < 0.75 {
                    3.0
                } else {
                    2.0 * shows.scale.max(1.0)
                };
                if d > most {
                    failed.push(format!(
                        "frame {k} ({clip}): mark {i} {d:.2} px from its object: {s:?}"
                    ));
                }
                let f = &mut fits.entry(clip.clone()).or_default()[i];
                f.frames += 1;
                f.largest = f.largest.max(d);
                f.sum.0 += mark.x - obj.x;
                f.sum.1 += mark.y - obj.y;
            } else if (obj.n as f64) < 0.05 * whole && mark.n >= 8 && on_picture(&mark) {
                failed.push(format!(
                    "frame {k} ({clip}): mark {i} without its object: {s:?}"
                ));
            }
        }
    }
    let scale_of: BTreeMap<&str, f64> = (expected.iter().flatten())
        .map(|s| (s.clip.as_str(), s.scale))
        .collect();
    for (clip, f) in &fits {
        for (i, f) in f.iter().enumerate().filter(|(_, f)| f.frames > 0) {
            let n = f.frames as f64;
            let mean = (f.sum.0 / n).hypot(f.sum.1 / n);
            if mean > 0.4 * 5.0 * scale_of[clip.as_str()] {
                failed.push(format!(
                    "{clip}: mark {i} is off its object by {mean:.2} px on average: {f:?}"
                ));
            }
        }
    }
    (fits, failed)
}

/// The marks of `got` are those of `want`: the same marks, within what encoding moves a mark (a
/// column at its edge more or less); a mark a frame off would be 2.8 px or more away.
fn same_marks(got: &[Shown], want: &[Shown], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: frame count");
    for (k, (g, w)) in got.iter().zip(want).enumerate() {
        for (m, n) in [(g.mark_a, w.mark_a), (g.mark_b, w.mark_b)] {
            let shown = (m.n >= 8, n.n >= 8);
            assert_eq!(shown.0, shown.1, "{what} frame {k}: {g:?} != {w:?}");
            assert!(
                !shown.0 || m.dist(&n) < 1.2,
                "{what} frame {k}: {g:?} != {w:?}"
            );
        }
    }
}

#[test]
fn marks_drawn_at_follows_lie_on_their_objects_in_every_frame() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("film");
    let mut e = engine(&dir);
    let r = eval(&mut e, &film(&dir));
    let text = &r.text;
    assert!(
        text.contains("follow a: walk 0-2.8s, 84 frames at 480 px: followed 0-2.8s.\n"),
        "{text}"
    );
    // Turned footage is followed as it shows: its places are those of the footage before it was
    // turned, turned, to the quantum.
    for (name, turned) in [("a", "ta"), ("b", "tb")] {
        let p = e.project();
        let (d, t) = (
            p.follows[name].places.data(),
            p.follows[turned].places.data(),
        );
        assert_eq!(d.times, t.times, "{turned}");
        for (k, (s, u)) in d.seen.iter().zip(&t.seen).enumerate() {
            let same = match (s.rect(), u.rect()) {
                (Some([x, y, w, h]), Some(got)) => ([y, 1.0 - x, h, w].iter().zip(got))
                    .all(|(want, got)| (want - got).abs() <= 1.0 / QUANTUM),
                _ => s == u,
            };
            assert!(same, "{turned} frame {k}: {u:?}, {name} {s:?}");
        }
    }
    assert!(text.contains("+follow:a"), "{text}");
    // B is hidden from 1.5 s (frame 45) to 1.9 s (frame 57).
    let follows = r.data["follows"].as_array().unwrap();
    let names: Vec<&str> = follows
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a", "b", "ta", "tb", "a25", "b25"]);
    let b = &follows[1];
    assert_eq!(
        (b["asset"].as_str(), b["from"].as_f64(), b["to"].as_f64()),
        (Some("walk"), Some(0.0), Some(2.8))
    );
    let lost = b["lost"].as_array().unwrap();
    assert_eq!(lost.len(), 1, "{b}");
    let (from, to) = (lost[0][0].as_f64().unwrap(), lost[0][1].as_f64().unwrap());
    assert!(
        (from - 1.5).abs() < 0.05 && (to - 29.0 / 15.0).abs() < 0.05,
        "{b}"
    );
    assert_eq!(b["followed"].as_array().unwrap().len(), 2, "{b}");
    assert_eq!(b["outside"], json!([]));

    export(&mut e, "whole.mp4", None);
    let whole = measure(&dir.join("whole.mp4"));
    let (seen, failed) = marks_on_objects(&whole, &expected(&e));
    eprintln!("marks against objects, by clip (A, B): {seen:#?}");
    assert!(
        failed.is_empty(),
        "{} frames failed: {:#?}",
        failed.len(),
        &failed[..failed.len().min(20)]
    );
    let checked = |i: usize| seen.values().map(|v| v[i].frames).sum::<usize>();
    assert!(checked(0) > 250 && checked(1) > 200, "{seen:?}");

    // A range from inside the 25 fps clip to the end, and the film in parts.
    assert_eq!(whole.len(), 291);
    export(&mut e, "range.mp4", Some(("190f", "291f")));
    same_marks(&measure(&dir.join("range.mp4")), &whole[190..291], "range");
    // Split by the number of inputs, not taken from the parts kept of the finals before (D74).
    e.set_final_cache_limit(0);
    e.set_render_input_limit(3);
    let text = export(&mut e, "parts.mp4", None);
    assert!(text.contains(" parts, joined and verified"), "{text}");
    same_marks(&measure(&dir.join("parts.mp4")), &whole, "parts");
    e.set_final_cache_limit(cinecut_engine::FINAL_CACHE_BYTES);

    // inspect q=effects lists the follows with what they are given to.
    let r = e.inspect(
        &InspectReq {
            q: Some("effects".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.contains("\nfollows: 6\nfollow a: walk 0-2.8s, 84 frames at 480 px: followed 0-2.8s.\n  given to "),
        "{}",
        r.text
    );
    assert_eq!(r.data["follows"].as_array().map(Vec::len), Some(6));
    let one = e.inspect(
        &InspectReq {
            q: Some("effects".into()),
            id: Some("b".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    let boxes = one.text.split("\nboxes: ").nth(1).unwrap_or_default();
    assert!(
        one.ok && boxes.starts_with("0.5s (0.") && boxes.contains("; 2.3s (0."),
        "{}",
        one.text
    );
    assert_eq!(one.data, Value::clone(b));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clip's own transform comes after its effects, so what an effect draws at a follow stays on its
/// object when the clip is zoomed, moved, cropped or made to cover the frame, static or with keys.
#[test]
fn marks_stay_on_their_objects_in_zoomed_clips_on_v1() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("zoomed");
    let mut e = engine(&dir);
    let code = film(&dir);
    let defs = &code[..code.find("plain = ").unwrap()];
    eval(
        &mut e,
        &format!(
            r#"{defs}
z1 = walk | trim(0.2s, 1.2s) | marks(a=a, b=b) | transform(scale=1.5, pos=(0.6, 0.45))
z2 = walk | trim(0.2s, 1.2s) | marks(a=a, b=b) | transform(scale=[(0s, 1), (1s, 1.5)], pos=[(0s, (0.5, 0.5)), (1s, (0.6, 0.45))])
z3 = walk | trim(0.2s, 1.2s) | marks(a=a, b=b) | transform(crop=(0.1, 0.05, 0.3, 0.05))
z4 = turned | trim(0.3s, 1.3s) | marks(a=ta, b=tb) | transform(fill=true, pos=(0.5, 0.6))
z5 = walk | trim(0.2s, 1.2s) | marks(a=a, b=b) | transform(crop=(0.1, 0.05, 0.3, 0.05), fill=true, scale=[(0s, 1), (1s, 1.2)])
timeline(z1, z2, z3, z4, z5)
"#
        ),
    );
    export(&mut e, "zoomed.mp4", None);
    let frames = measure(&dir.join("zoomed.mp4"));
    let size = (W as u32, H as u32);
    let p = e.project();
    let mut shows = Vec::new();
    for x in p.layout() {
        let PlacedKind::Clip { clip, .. } = &x.kind else {
            panic!("only clips");
        };
        let c = &p.clips[clip];
        let src = p.source_size(c).unwrap();
        for k in 0..x.frames {
            let t = c.transform_at(p.settings.fps.frames_to_time(k)).unwrap();
            let r = t.rect(src, size).unwrap();
            shows.push(Some(Shows {
                // By half second, as the scale of a clip's mean is one.
                clip: format!("{clip} {}", k / 15),
                rect: [r.x as f64, r.y as f64, f64::from(r.w), f64::from(r.h)],
                scale: f64::from(r.w) / f64::from(r.crop.2),
            }));
        }
    }
    let (seen, failed) = marks_on_objects(&frames, &shows);
    eprintln!("marks against objects in zoomed clips (A, B): {seen:#?}");
    assert!(
        failed.is_empty(),
        "{} frames failed: {:#?}",
        failed.len(),
        &failed[..failed.len().min(20)]
    );
    for clip in ["z1", "z2", "z3", "z4", "z5"] {
        let n: usize = (seen.iter())
            .filter(|(k, _)| k.starts_with(clip))
            .map(|(_, f)| f[0].frames + f[1].frames)
            .sum();
        assert!(n >= 12, "{clip}: {n} frames checked");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn watch(e: &mut Engine, req: Value) -> Reply {
    let req: WatchReq = serde_json::from_value(req).unwrap();
    e.watch(&req, &CancelToken::new())
}

/// The pictures of `r`, decoded.
fn pictures(dir: &Path, r: &Reply) -> Vec<Image> {
    (r.images.iter().enumerate())
        .map(|(k, i)| {
            let png = dir.join(format!("watched{k}.png"));
            std::fs::write(&png, &i.data).unwrap();
            let out = Command::new("ffmpeg")
                .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
                .arg(&png)
                .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
                .output()
                .unwrap();
            Image::from_rgb(i.width, i.height, out.stdout).unwrap()
        })
        .collect()
}

/// How many pixels of `img` have colour `c` (within 8 a channel: a PNG keeps what is drawn).
fn count(img: &Image, c: [u8; 3]) -> usize {
    (img.px.as_chunks::<3>().0.iter())
        .filter(|p| (0..3).all(|i| p[i].abs_diff(c[i]) < 8))
        .count()
}

#[test]
fn watch_shows_a_follow_and_a_definition_reading_one_and_lint_stops_a_changed_file() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("watch");
    let mut e = engine(&dir);
    let walk = dir.join("walk.mp4");
    let (b, b2) = (box_at(&walk, 15, 1), box_at(&walk, 69, 1));
    eval(
        &mut e,
        &format!(
            "project(fps=30, size=(480,270))\nwalk = load(\"walk.mp4\")\nb = follow(walk, {}, at=0.5s, from=0.2s, to=2.8s)\nb = follow(b, {}, at=2.3s)",
            text(b),
            text(b2)
        ),
    );
    // A sheet over the follow's range, captioned in source time with what each frame shows.
    let r = watch(&mut e, json!({"target": "b", "n": 6}));
    assert!(r.ok, "{}", r.text);
    let lines: Vec<&str> = r.text.lines().collect();
    assert!(
        lines[0].starts_with("follow b of walk (walk.mp4) 00:00.200-00:02.800 sheet"),
        "{}",
        r.text
    );
    assert!(
        lines[1].starts_with("follow b: walk 0.2-2.8s, 78 frames at 480 px: followed 0.2-1.5s, 1.933-2.8s; lost 1.5-1.933s."),
        "{}",
        r.text
    );
    // The frames of both boxes take the places of the nearest frames of the spread; labels
    // give the time alone (the follow is named above).
    assert!(
        r.text.contains("\n#1 00:00.500 | followed, box given\n#2 00:00.833 | followed\n#3 00:01.267 | followed\n#4 00:01.700 | LOST\n#5 00:02.300 | followed, box given\n#6 00:02.567 | followed"),
        "{}",
        r.text
    );
    assert_eq!(r.data["follow"]["lost"], json!([[1.5, 29.0 / 15.0]]));
    assert_eq!(r.data["frames"][3]["state"], "lost");
    // Times are source times: the given box is drawn in its own colour beside the place found;
    // a frame without a place says so.
    let r = watch(
        &mut e,
        json!({"target": "b", "mode": "frames", "times": ["0.5s", "1.6s", "1s"], "format": "png", "size": 480}),
    );
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.contains(
            "#1 00:00.500 | followed, box given\n#2 00:01.600 | LOST\n#3 00:01.000 | followed"
        ),
        "{}",
        r.text
    );
    let images = pictures(&dir, &r);
    // On its frame the box given is the place: drawn over it.
    let (given, found) = ([80, 200, 255], [64, 220, 96]);
    assert!(count(&images[0], given) > 100, "the box given");
    assert_eq!(
        count(&images[1], given) + count(&images[1], found),
        0,
        "nothing where lost"
    );
    assert!(
        count(&images[2], found) > 100 && count(&images[2], given) == 0,
        "the place found"
    );
    let r = watch(
        &mut e,
        json!({"target": "b", "from": "1.4s", "to": "2.0s", "n": 3}),
    );
    assert!(
        r.ok && r
            .text
            .starts_with("follow b of walk (walk.mp4) 00:01.400-00:02.000"),
        "{}",
        r.text
    );
    let r = watch(&mut e, json!({"target": "b", "from": "0s", "to": "0.1s"}));
    assert!(
        !r.ok && r.text.contains("follow 'b' runs 0.2-2.8s"),
        "{}",
        r.text
    );
    let r = watch(&mut e, json!({"target": "b", "mode": "audio"}));
    assert!(
        !r.ok && r.text.contains("is a follow and has no sound"),
        "{}",
        r.text
    );

    // A definition reading a follow is shown with a square crossing the middle, lost in the
    // middle for 0.6 s.
    eval(
        &mut e,
        r##"effect spot(obj) {
  picture
  draw("""<svg viewBox="0 0 {w} {h}">{if obj.seen}<rect x="{w * obj.x - 10}" y="{h * obj.y - 10}" width="20" height="20" fill="#00ff00"/>{end}</svg>""")
}"##,
    );
    let r = watch(
        &mut e,
        json!({"target": "effect:spot", "mode": "frames", "times": ["0.5s", "1.5s"], "format": "png"}),
    );
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text
            .contains("spot(obj=a square crossing the middle, lost at 1.2-1.8s)"),
        "{}",
        r.text
    );
    let images = pictures(&dir, &r);
    assert!(count(&images[0], [0, 255, 0]) > 100, "the square is shown");
    assert_eq!(count(&images[1], [0, 255, 0]), 0, "and lost in the middle");

    // Another file at the path: the follow's places belong to the old one, so lint stops the
    // edit and renders until it is followed again.
    eval(
        &mut e,
        "c = walk | trim(0.2s, 1s) | spot(obj=b)\ntimeline(c)",
    );
    export(&mut e, "before.mp4", None);
    std::fs::copy(dir.join("walk25.mp4"), dir.join("walk.mp4")).unwrap();
    let r = e.eval(
        "walk = load(\"walk.mp4\")",
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(
        !r.ok
            && r.text.contains(
                "ERROR BAD_FOLLOW c: spot(obj=b): the file of 'walk' changed since 'b' was followed"
            ),
        "{}",
        r.text
    );
    let loose = EvalOpts {
        strict: false,
        ..EvalOpts::default()
    };
    let r = e.eval("walk = load(\"walk.mp4\")", &loose, &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("after.mp4".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(!r.ok && r.text.contains("BAD_FOLLOW"), "{}", r.text);
    let r = watch(&mut e, json!({"target": "b", "n": 2}));
    assert!(
        r.ok && r
            .text
            .contains("the file of 'walk' changed since it was followed"),
        "{}",
        r.text
    );
    let r = eval(&mut e, "b = follow(b)");
    assert!(
        r.text.contains("follow b: walk 0.2-2.8s, 65 frames"),
        "{}",
        r.text
    );
    export(&mut e, "after.mp4", None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The definition that starts with `head` in docs/EFFECTS.md: the examples are tested as
/// written there. The topic `follow` and SKILL.md give the same.
fn definition(head: &str) -> String {
    let doc = include_str!("../../../docs/EFFECTS.md").replace("\r\n", "\n");
    let start = doc.find(head).unwrap();
    let end = start + doc[start..].find("\n}\n").unwrap() + 2;
    let d = doc[start..end].to_string();
    if head != "effect name_tag(" {
        let topic = cinecut_lang::topic("follow").unwrap();
        let indented: String = d.lines().map(|l| format!("  {l}\n")).collect();
        assert!(topic.contains(&indented), "the topic differs:\n{d}");
    }
    if head == "effect hide(obj" {
        let skill = include_str!("../../../SKILL.md").replace("\r\n", "\n");
        assert!(skill.contains(&d), "SKILL.md differs:\n{d}");
    }
    d
}

/// Deletes the follows kept in the cache under `dir`; returns how many there were.
fn forget_follows(dir: &Path) -> usize {
    let mut n = 0;
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            n += forget_follows(&path);
        } else if (path.file_name().and_then(|f| f.to_str()))
            .is_some_and(|f| f.starts_with("follow-"))
        {
            std::fs::remove_file(path).unwrap();
            n += 1;
        }
    }
    n
}

/// Frames of `file` at `size`, as RGB.
fn frames_of(file: &Path, (w, h): (u32, u32)) -> Vec<Image> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let size = (w * h * 3) as usize;
    (out.stdout.chunks_exact(size))
        .map(|px| Image::from_rgb(w, h, px.to_vec()).unwrap())
        .collect()
}

/// Pixels of `img` where `f(r, g, b)`, and their mean x.
fn where_(img: &Image, f: impl Fn(i32, i32, i32) -> bool) -> (usize, f64) {
    let (mut n, mut sx) = (0usize, 0f64);
    for (i, px) in img.px.as_chunks::<3>().0.iter().enumerate() {
        let [r, g, b] = px.map(i32::from);
        if f(r, g, b) {
            n += 1;
            sx += (i % img.w as usize) as f64 + 0.5;
        }
    }
    (n, if n > 0 { sx / n as f64 } else { 0.0 })
}

#[test]
fn the_examples_hide_label_and_reframe_and_a_follow_is_kept_undone_and_cancelled() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("examples");
    let mut e = engine(&dir);
    let walk = dir.join("walk.mp4");
    let (a, b, b2) = (
        box_at(&walk, 15, 0),
        box_at(&walk, 15, 1),
        box_at(&walk, 69, 1),
    );
    // Progress is named after the follow being made.
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let h = heard.clone();
    let cancel = CancelToken::new().reporting(Progress::new(move |_, s| {
        h.lock().unwrap().push(s.to_string());
    }));
    let (hide, name_tag) = (
        definition("effect hide(obj"),
        definition("effect name_tag("),
    );
    let script = format!(
        "project(fps=30, size=(480,270))\nwalk = load(\"walk.mp4\")\nrunner = follow(walk, {}, at=0.5s, from=0s, to=2.8s)\nface = follow(walk, {}, at=0.5s, from=0s, to=2.8s)\nface = follow(face, {}, at=2.3s)\n{hide}\n{name_tag}\neffect keep(obj) {{\n  picture\n  draw(\"\"\"<svg viewBox=\"0 0 {{w}} {{h}}\">{{if obj.seen}}{{end}}</svg>\"\"\")\n}}\nhidden = walk | trim(1s, 2.5s) | hide(obj=face)\nann = walk | trim(0.4s, 1.4s) | name_tag(obj=runner | smooth(0.3s), name=\"Ann\")\nkept = walk | trim(1s, 2.5s) | keep(obj=face)\ntimeline(hidden, ann, kept)",
        text(a),
        text(b),
        text(b2)
    );
    let r = e.eval(&script, &EvalOpts::default(), &cancel);
    assert!(r.ok, "{}", r.text);
    let heard = heard.lock().unwrap().clone();
    assert!(
        heard.iter().any(|s| s == "following runner")
            && heard.iter().any(|s| s == "following face"),
        "{heard:?}"
    );
    // Lint names the frames of `hidden` where the face is hidden from the follow.
    assert!(
        r.text.contains("WARN FOLLOW_LOST hidden [00:00.500..00:00.933]: hide(obj=face) has no place where it is lost at 00:00.500-00:00.933 (walk 1.5-1.933s)"),
        "{}",
        r.text
    );
    export(&mut e, "examples.mp4", None);
    let frames = frames_of(&dir.join("examples.mp4"), (480, 270));
    assert_eq!(frames.len(), 120);
    // How far `hidden` is from `kept` (the same frames, painted by an effect that keeps the
    // picture) around an object: hidden (pixelated) or not.
    let objects = measure(&walk);
    let off = |a: &Image, b: &Image, o: &Blob| -> f64 {
        let (x0, y0) = ((o.x - 18.0) as usize, (o.y - 18.0) as usize);
        let mut sum = 0u64;
        for y in y0..y0 + 36 {
            for x in x0..x0 + 36 {
                let i = 3 * (y * 480 + x);
                sum += (0..3)
                    .map(|c| u64::from(a.px[i + c].abs_diff(b.px[i + c])))
                    .sum::<u64>();
            }
        }
        sum as f64 / (36.0 * 36.0 * 3.0)
    };
    // The same pictures differ by up to about 10 there (encoding); pixelated ones by 30 or more.
    for k in 0..45 {
        // Both show source frames 30..75; the face is covered (lost) in 45..57.
        let (img, kept) = (&frames[k], &frames[75 + k]);
        let lost = (15..28).contains(&k);
        let o = &objects[30 + k];
        let runner = off(img, kept, &o.a);
        // Where the face is lost the whole picture is hidden; elsewhere the face alone.
        assert_eq!(
            runner > 20.0,
            lost,
            "frame {k}: the runner {runner:.1} off, lost={lost}"
        );
        if !lost {
            let face = off(img, kept, &o.b);
            assert!(face > 20.0, "frame {k}: the face shows ({face:.1} off)");
        }
    }
    // The label stands right of the runner, by about the runner's width.
    for (k, img) in frames[45..75].iter().enumerate() {
        let (_, runner) = where_(img, |r, _, b| r - b > 100);
        let (n, label) = where_(img, |r, g, b| r > 240 && g > 240 && b > 240);
        assert!(
            n > 20 && label > runner + 20.0,
            "frame {k}: label at {label:.1}, runner at {runner:.1}"
        );
    }

    // Kept in the project file (format 5) and read back the same; undone with the edit.
    let file = std::fs::read_to_string(dir.join("follow.cinecut")).unwrap();
    assert!(
        file.contains("\"version\": 5") && file.contains("\"follows\""),
        "{file}"
    );
    let reopened = engine(&dir);
    assert_eq!(reopened.project().follows, e.project().follows);
    assert!(e.tx("undo", None, None).ok);
    assert!(e.project().follows.is_empty());
    assert!(e.tx("redo", None, None).ok);
    assert_eq!(reopened.project().follows, e.project().follows);

    // Run whole again (replace): the places are kept, nothing is followed again; a script
    // without a follow leaves none behind.
    let followed: Arc<Mutex<usize>> = Arc::default();
    let f = followed.clone();
    let listen = CancelToken::new().reporting(Progress::new(move |_, s| {
        if s.starts_with("following") {
            *f.lock().unwrap() += 1;
        }
    }));
    let whole = EvalOpts {
        replace: true,
        ..EvalOpts::default()
    };
    let kept = e.project().follows.clone();
    // From the project, not the cache: as with another tracker version. (The face with one
    // box was never followed: its second box came before anything used it.)
    assert_eq!(forget_follows(&dir.join(".cache")), 2);
    let r = e.eval(&script, &whole, &listen);
    assert!(r.ok, "{}", r.text);
    assert_eq!(*followed.lock().unwrap(), 0);
    assert_eq!(e.project().follows, kept);
    let r = e.eval(
        "walk = load(\"walk.mp4\")\nplain = walk | trim(1s, 2s)\ntimeline(plain)",
        &whole,
        &listen,
    );
    assert!(r.ok && e.project().follows.is_empty(), "{}", r.text);
    assert!(e.tx("undo", None, None).ok);

    // Cancelled while it follows: the edit is rolled back.
    let rev = e.rev();
    let cancel = CancelToken::new();
    let c = cancel.clone();
    let cancel = cancel.reporting(Progress::new(move |_, s| {
        if s.starts_with("following") {
            c.cancel();
        }
    }));
    let r = e.eval(
        &format!("other = follow(walk, {}, at=1s, from=0.5s, to=2s)", text(a)),
        &EvalOpts::default(),
        &cancel,
    );
    assert!(
        !r.ok && r.text.contains("cancel") && e.rev() == rev,
        "{}",
        r.text
    );
    assert!(!e.project().follows.contains_key("other"));
    let _ = std::fs::remove_dir_all(&dir);

    // A vertical film that keeps the runner in the middle.
    let reframe = definition("effect reframe(");
    let dir = workdir("upright");
    let mut e = engine(&dir);
    eval(
        &mut e,
        &format!(
            "project(fps=30, size=(270,480))\nwalk = load(\"walk.mp4\")\nrunner = follow(walk, {}, at=0.5s, from=0s, to=2.8s)\n{reframe}\nupright = walk | trim(0.2s, 2.6s) | reframe(obj=runner | smooth(1s))\ntimeline(upright)",
            text(a)
        ),
    );
    export(&mut e, "upright.mp4", None);
    let frames = frames_of(&dir.join("upright.mp4"), (270, 480));
    for (k, img) in frames.iter().enumerate().skip(24).take(36) {
        let (n, x) = where_(img, |r, _, b| r - b > 100);
        assert!(
            n > 1000 && (x - 135.0).abs() < 8.0,
            "frame {k}: the runner at {x:.1} ({n} px)"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `face.mp4` (30 fps) or `face25.mp4` (25 fps) in `dir`: 3 s at 480x270 of a face (an object
/// like walk's, 36 px) moving right along the top at 100 px/s, 220 px further right in the one
/// frame at 1.4 s, where a follow loses it; below it, a band of stripes 2 px wide.
fn jumping_face(dir: &Path, rate: u32) -> PathBuf {
    let file = dir.join(if rate == 30 { "face.mp4" } else { "face25.mp4" });
    let scene = format!(
        "color=c=gray:s=480x270:r={rate}:d=3,format=yuv444p,geq=lum='if(between(Y,150,219),if(lt(mod(X,4),2),70,170),lum(X,Y))':cb=128:cr=128[bg];color=c=0xd04020:s=36x36:r={rate},drawgrid=w=9:h=9:t=2:c=0xf0e040,drawbox=x=10:y=10:w=16:h=16:c=0x102060:t=fill[f];[bg][f]overlay=x='round(40+100*t)+220*between(t,1.39,1.41)':y='round(40+10*sin(2*t))':shortest=1,format=yuv420p"
    );
    let out = file.to_string_lossy().into_owned();
    ffmpeg(&[
        "-f", "lavfi", "-i", &scene, "-c:v", "libx264", "-preset", "veryfast", "-crf", "14", "-g",
        "30", "-threads", "2", &out,
    ]);
    file
}

/// The luma of rows `rows` of a frame, row after row.
fn luma(img: &Image, rows: std::ops::Range<usize>) -> Vec<i32> {
    let px = &img.px[3 * W * rows.start..3 * W * rows.end];
    (px.as_chunks::<3>().0.iter())
        .map(|p| {
            let [r, g, b] = p.map(i32::from);
            (r * 299 + g * 587 + b * 114) / 1000
        })
        .collect()
}

/// Pixels of the face's lines in the top of a frame, where it moves (the lines are 2 px wide and
/// 36 px long): each brighter by more than 12 than the pixels two away across its line, and so
/// are its neighbours along the line. A picture pixelated in blocks of 8 px has none; a blend
/// keeps them, fainter.
fn face_lines(img: &Image) -> usize {
    let l = luma(img, 0..142);
    // Brighter than both pixels `d` away (1 across a row, W down a column).
    let bump = |i: usize, d: usize| l[i] - l[i - 2 * d] > 12 && l[i] - l[i + 2 * d] > 12;
    let mut n = 0;
    for y in 3..140 {
        for i in y * W + 3..y * W + W - 3 {
            if (bump(i, 1) && bump(i - W, 1) && bump(i + W, 1))
                || (bump(i, W) && bump(i - 1, W) && bump(i + 1, W))
            {
                n += 1;
            }
        }
    }
    n
}

/// The fine detail of the band of stripes: the mean step between neighbouring pixels. Pixelated,
/// it is nearly gone.
fn stripes(img: &Image) -> f64 {
    let l = luma(img, 155..215);
    let sum: i32 = (l.as_chunks::<W>().0.iter())
        .map(|row| row.windows(2).map(|p| (p[1] - p[0]).abs()).sum::<i32>())
        .sum();
    f64::from(sum) / (60 * (W - 1)) as f64
}

/// Example 1 as an agent uses it leaves no face open: in every frame of the film the face is
/// pixelated, or the whole picture is where the follow has no place for the frame shown. The
/// follow loses the face in one frame, where it jumps aside; the clips start before the follow's
/// range and end after it, show the lost frame at 0.5x, at 2x, held by a freeze and from 25 fps
/// footage in a 30 fps film, and have dissolves on both sides. The same film without the effect
/// says which source frame each frame shows (by where the face stands) and that the face's
/// lines are there to be seen.
#[test]
fn the_hide_example_leaves_no_face_open_in_any_frame() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("cinecut-follow-hide-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let (face30, face25) = (jumping_face(&dir, 30), jumping_face(&dir, 25));
    let plain = dir.join("plain.mp4").to_string_lossy().into_owned();
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=0x305070:s=480x270:r=30:d=2,format=yuv420p",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        &plain,
    ]);
    let mut e = engine(&dir);
    // The box read off the frame at 1 s: the face with a margin, as one is drawn round a face.
    let face_box = "box=(0.32917, 0.24815, 0.08333, 0.14815)";
    let hide = definition("effect hide(obj");
    let script = format!(
        "project(fps=30, size=(480,270))\nsrc = load(\"face.mp4\")\nsrc25 = load(\"face25.mp4\")\nplain = load(\"plain.mp4\")\nface = follow(src, {face_box}, at=1s, from=0.5s, to=2.5s)\nface25 = follow(src25, {face_box}, at=1s, from=0.5s, to=2.5s)\n{hide}\np1 = plain | trim(0s, 1s)\na = src | trim(0.1s, 1.1s) | hide(obj=face)\nb = src | trim(1.2s, 1.6s) | speed(0.5) | hide(obj=face)\nc = src | trim(1s, 2s) | speed(2) | hide(obj=face)\nd = src | trim(1.1s, 1.7s) | freeze(at=1.2s, dur=0.4s) | freeze(at=1.4s, dur=0.4s) | hide(obj=face)\ne = src25 | trim(1.2s, 2.9s) | hide(obj=face25)\nf = src | trim(2s, 2.9s) | hide(obj=face)\np2 = plain | trim(1s, 2s)\ntimeline(p1, dissolve(0.2s), a, dissolve(0.2s), b, c, d, e, f, dissolve(0.2s), p2)"
    );
    eval(&mut e, &script);
    // Each follow has the face in every frame of 0.5-2.5 s but the one at 1.4 s.
    let follows = e.project().follows.clone();
    for name in ["face", "face25"] {
        let d = follows[name].places.data();
        let lost: Vec<Time> = (d.times.iter().zip(&d.seen))
            .filter(|(_, s)| !matches!(s, Seen::Place(_)))
            .map(|(t, _)| *t)
            .collect();
        assert_eq!(lost, [Time(FLICKS * 14 / 10)], "{name}");
    }
    export(&mut e, "hidden.mp4", None);
    let layout = e.project().layout();
    let whole = EvalOpts {
        replace: true,
        ..EvalOpts::default()
    };
    let bare = (script.replace(" | hide(obj=face25)", "")).replace(" | hide(obj=face)", "");
    let r = e.eval(&bare, &whole, &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    assert_eq!(e.project().layout(), layout);
    export(&mut e, "bare.mp4", None);

    let hidden = frames_of(&dir.join("hidden.mp4"), (480, 270));
    let bare = frames_of(&dir.join("bare.mp4"), (480, 270));
    assert_eq!((hidden.len(), bare.len()), (231, 231));
    // Where the face stands in each frame of the footage tells which frame a film frame shows.
    let orange = |r: i32, g: i32, b: i32| r - b > 100 && g < 120;
    let stands = |file: &Path| -> Vec<f64> {
        (frames_of(file, (480, 270)).iter())
            .map(|f| where_(f, orange).1)
            .collect()
    };
    let (at30, at25) = (stands(&face30), stands(&face25));
    // What shows each frame: a clip (and its footage) alone, or two in a dissolve.
    let mut owner: Vec<Option<(String, String)>> = vec![None; hidden.len()];
    let mut blend = vec![false; hidden.len()];
    for x in &layout {
        let frames = x.start as usize..(x.start + x.frames) as usize;
        match &x.kind {
            PlacedKind::Clip { clip, asset, .. } => {
                for k in frames {
                    owner[k] = Some((clip.clone(), asset.clone()));
                }
            }
            PlacedKind::Transition { .. } => frames.for_each(|k| blend[k] = true),
            PlacedKind::Gap => {}
        }
    }
    let mut shown: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (k, (hid, bar)) in hidden.iter().zip(&bare).enumerate() {
        // No line of the face shows (a face in view has about 260 px of them, one blended in at
        // a ninth about 20).
        let open = face_lines(hid);
        assert!(open <= 4, "frame {k}: {open} px of the face's lines show");
        let Some((clip, asset)) = &owner[k] else {
            continue;
        };
        if blend[k] || asset == "plain" {
            continue;
        }
        let lines = face_lines(bar);
        assert!(
            lines >= 200,
            "frame {k} ({clip}): {lines} px of lines without the effect"
        );
        let (name, rate, at) = match asset.as_str() {
            "src25" => ("face25", 25, &at25),
            _ => ("face", 30, &at30),
        };
        let x = where_(bar, orange).1;
        let (n, off) = (at.iter().map(|a| (a - x).abs()).enumerate())
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        assert!(
            off < 1.2,
            "frame {k} ({clip}): the face at {x:.1} is in no frame"
        );
        // The whole picture is hidden exactly where the follow has no place for that frame.
        let d = follows[name].places.data();
        let t = n as i64 * FLICKS / rate;
        let followed = (d
            .times
            .iter()
            .position(|s| (s.0 - t).abs() < FLICKS / rate / 2))
        .is_some_and(|j| matches!(d.seen[j], Seen::Place(_)));
        let kept = stripes(hid) / stripes(bar);
        assert!(
            (kept > 0.8) == followed && (kept < 0.2) != followed,
            "frame {k} ({clip}, source frame {n}, followed {followed}): {kept:.2} of the stripes' detail kept"
        );
        shown.entry(clip.clone()).or_default().push(n);
    }
    // Every case was shown outside the dissolves: frames before and after the follow's range,
    // and the lost frame (42 at 30 fps, 35 at 25) at each speed, held, and at 25 fps.
    let count =
        |clip: &str, f: &dyn Fn(usize) -> bool| shown[clip].iter().filter(|&&n| f(n)).count();
    assert_eq!(count("a", &|n| n < 15), 6, "{shown:?}");
    assert_eq!(count("b", &|n| n == 42), 2, "{shown:?}");
    assert_eq!(count("c", &|n| n == 42), 1, "{shown:?}");
    assert_eq!(
        (count("d", &|n| n == 36), count("d", &|n| n == 42)),
        (13, 13),
        "{shown:?}"
    );
    assert!(
        count("e", &|n| n == 35) >= 1 && count("e", &|n| n >= 63) >= 3,
        "{shown:?}"
    );
    assert_eq!(count("f", &|n| n >= 75), 6, "{shown:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A second box on the other object: following on from the first box and back from the second
/// finds different objects between them. The reply, lint and watch say so (the sheet holds the
/// frames of both boxes), and the project file keeps it.
#[test]
fn boxes_that_lead_to_different_places_are_told() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("disagree");
    let mut e = engine(&dir);
    let walk = dir.join("walk.mp4");
    let (a, b) = (box_at(&walk, 15, 0), box_at(&walk, 69, 1));
    let r = eval(
        &mut e,
        &format!(
            "project(fps=30, size=(480,270))\nwalk = load(\"walk.mp4\")\nc = follow(walk, {}, at=0.5s, from=0.2s, to=2.8s)\nc = follow(c, {}, at=2.3s)\neffect keep(obj) {{\n  picture\n  draw(\"\"\"<svg viewBox=\"0 0 {{w}} {{h}}\">{{if obj.seen}}{{end}}</svg>\"\"\")\n}}\nx = walk | trim(0.2s, 2.8s) | keep(obj=c)\ntimeline(x)",
            text(a),
            text(b)
        ),
    );
    // Lost where both directions found their own object; followed where only one found one
    // (B is hidden at 1.5-1.933s).
    let why = "the boxes at 0.5s and 2.3s lead to different places: check both boxes";
    let reply = format!(
        "follow c: walk 0.2-2.8s, 78 frames at 480 px: followed 0.2-0.533s, 1.5-1.933s, 2.3-2.8s; lost 0.533-1.5s ({why}), 1.933-2.3s ({why})."
    );
    let lint = format!(
        "WARN FOLLOW_LOST x [00:00.333..00:01.300]: keep(obj=c) has no place where it is lost at 00:00.333-00:01.300 (walk 0.533-1.5s), where {why}; lost at 00:01.733-00:02.100 (walk 1.933-2.3s), where {why}"
    );
    assert!(
        r.text.contains(&reply) && r.text.contains(&lint),
        "{}",
        r.text
    );
    assert_eq!(
        r.data["follows"][0]["disagree"],
        json!([[1.6 / 3.0, 1.5], [5.8 / 3.0, 2.3]])
    );
    let w = watch(&mut e, json!({"target": "c", "n": 6}));
    assert!(
        w.text.contains("\n#1 00:00.500 | followed, box given\n#2 00:00.833 | LOST, boxes disagree\n#3 00:01.267 | LOST, boxes disagree\n#4 00:01.700 | followed\n#5 00:02.300 | followed, box given\n"),
        "{}",
        w.text
    );
    assert_eq!(w.data["frames"][1]["disagree"], why);
    // Watched from inside the frame of a box (B's frame is 2.3-2.333s), the sheet opens on it.
    let w = watch(&mut e, json!({"target": "c", "n": 3, "from": "2.31s"}));
    assert!(
        w.text.contains("\n#1 00:02.310 | followed, box given\n"),
        "{}",
        w.text
    );
    // Kept in the file: opened again, the follow says the same.
    assert!(e.tx("save", None, Some("disagree.cinecut")).ok);
    let text = std::fs::read_to_string(dir.join("disagree.cinecut")).unwrap();
    assert!(text.contains("\"disagree\": ["), "{text}");
    let mut again = engine(&dir);
    let r = again.tx("open", None, Some("disagree.cinecut"));
    assert!(
        r.ok && r.text.contains("lint: 2 warn, 1 info"),
        "{}",
        r.text
    );
    let one = again.inspect(
        &InspectReq {
            q: Some("effects".into()),
            id: Some("c".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(one.text.contains(&reply), "{}", one.text);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Footage of a variable rate (`walk.mp4` with frames left out unevenly, the rest at their own
/// times: steps of one, two and three frames of 30 fps): every frame read has its own time, and
/// its place lies on the object.
#[test]
fn a_follow_through_footage_of_a_variable_rate_lies_on_its_object() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("vfr");
    let kept: Vec<i64> = (0..84).filter(|n| n % 7 != 3 && n % 11 != 5).collect();
    let vfr = dir.join("vfr.mp4");
    ffmpeg(&[
        "-i",
        &dir.join("walk.mp4").to_string_lossy(),
        "-vf",
        "select='not(eq(mod(n,7),3)+eq(mod(n,11),5))'",
        "-fps_mode",
        "passthrough",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "14",
        "-g",
        "30",
        &vfr.to_string_lossy(),
    ]);
    let objects = measure(&vfr);
    assert_eq!(objects.len(), kept.len());
    let mut e = engine(&dir);
    let at = Time(kept[10] * FLICKS / 30);
    eval(
        &mut e,
        &format!(
            "project(fps=30, size=(480,270))\nv = load(\"vfr.mp4\")\na = follow(v, {}, at={}s, from=0s, to=2.7s)",
            text(box_at(&vfr, 10, 0)),
            at.as_secs_f64()
        ),
    );
    let p = e.project();
    assert!(p.assets["v"].media.video.as_ref().unwrap().vfr);
    let d = p.follows["a"].places.data();
    // The frames shown before 2.7 s (frame 81 of 30 fps).
    let times: Vec<Time> = (kept.iter())
        .filter(|n| **n < 81)
        .map(|n| Time(n * FLICKS / 30))
        .collect();
    assert_eq!(d.times, times);
    for (k, (s, o)) in d.seen.iter().zip(&objects).enumerate() {
        let [x, y, ..] = s.rect().unwrap_or_else(|| panic!("frame {k}: {s:?}"));
        let off = (x * W as f64 - o.a.x).hypot(y * H as f64 - o.a.y);
        assert!(off <= 2.0, "frame {k} at {:?}: {off:.2} px off", times[k]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
