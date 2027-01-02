//! A transform on V1 (a zoom, a push, a reframe) against real FFmpeg: marks of the footage land
//! where the transform puts them, static (FFmpeg, on even pixels) and keyed (the painter, not
//! rounded), from footage, a picture file, 10-bit and turned footage, with `fill`; the same
//! picture as on V2; a static zoom and the same zoom written as constant keys within a pixel;
//! a dissolve between zoomed clips; a range, a split part and a film in parts that start inside
//! a push give the whole's frames; previews from proxies, a reopened project, undo and cancel;
//! hostile values; `UPSCALED` and `OFF_FRAME`.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply};
use cinecut_media::CancelToken;
use cinecut_media::process::Progress;
use cinecut_model::PlacedKind;
use cinecut_model::project::Transform;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The film's size.
const W: usize = 320;
const H: usize = 180;

/// The marks of `marks.mp4` (640x360): centres of white 8x8 squares on grey.
const MARKS: [(f64, f64); 4] = [(160.0, 90.0), (320.0, 180.0), (480.0, 270.0), (560.0, 60.0)];

fn marks_graph(w: u32, h: u32, d: u32) -> String {
    let k = w / 640;
    let boxes: Vec<String> = (MARKS.iter())
        .map(|(x, y)| {
            format!(
                "drawbox=x={}:y={}:w={}:h={}:c=white:t=fill",
                (*x as u32 - 4) * k,
                (*y as u32 - 4) * k,
                8 * k,
                8 * k
            )
        })
        .collect();
    format!("color=c=0x808080:s={w}x{h}:r=30:d={d},{}", boxes.join(","))
}

/// marks.mp4 (2 s, lossless), its 10-bit and turned (shown turned by 90°, as a phone films
/// upright) copies, a picture file of it, `long.mp4` (6 s, for cancelling) and `big.mp4` (the
/// marks at 1280x720, for a proxy).
fn footage() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let x264 = |fmt: &'static str, name: &str, graph: String| {
            common::job(&[
                "-f", "lavfi", "-i", &graph, "-c:v", "libx264", "-qp", "0", "-preset", "veryfast",
                "-pix_fmt", fmt, name,
            ])
        };
        let jobs = vec![
            x264("yuv420p", "marks.mp4", marks_graph(640, 360, 2)),
            x264("yuv420p10le", "marks10.mp4", marks_graph(640, 360, 2)),
            common::job(&[
                "-display_rotation",
                "90",
                "-i",
                "marks.mp4",
                "-c",
                "copy",
                "turned.mp4",
            ]),
            common::job(&[
                "-f",
                "lavfi",
                "-i",
                &marks_graph(640, 360, 1),
                "-frames:v",
                "1",
                "marks.png",
            ]),
            x264("yuv420p", "long.mp4", marks_graph(640, 360, 6)),
            x264("yuv420p", "big.mp4", marks_graph(1280, 720, 2)),
        ];
        common::kept("zoom", &jobs)
    })
}

fn workdir(tag: &str) -> PathBuf {
    let src = footage();
    let dir = std::env::temp_dir().join(format!("cinecut-zoom-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for f in [
        "marks.mp4",
        "marks10.mp4",
        "turned.mp4",
        "marks.png",
        "long.mp4",
        "big.mp4",
    ] {
        std::fs::copy(src.join(f), dir.join(f)).unwrap();
    }
    dir.canonicalize().unwrap()
}

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("zoom.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> Reply {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r
}

fn export(e: &mut Engine, kind: &str, out: &str, range: Option<(&str, &str)>) -> String {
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
    r.text
}

/// What lint says of the project.
fn lint(e: &mut Engine) -> String {
    let r = e.inspect(
        &InspectReq {
            q: Some("lint".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

/// The frames of `file` as full-range grey.
fn frames(file: &Path) -> Vec<Vec<u8>> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"])
        .output()
        .unwrap();
    assert!(out.status.success());
    out.stdout
        .as_chunks::<{ W * H }>()
        .0
        .iter()
        .map(|f| f.to_vec())
        .collect()
}

/// The middles of the bright spots of a frame (brighter than `level`), weighed by how much
/// brighter than the grey they are.
fn spots(f: &[u8], level: u8) -> Vec<(f64, f64)> {
    let mut seen = vec![false; W * H];
    let mut out = Vec::new();
    for start in 0..W * H {
        if seen[start] || f[start] <= level {
            continue;
        }
        seen[start] = true;
        let mut todo = vec![start];
        let (mut sx, mut sy, mut s) = (0.0, 0.0, 0.0);
        while let Some(i) = todo.pop() {
            let v = f64::from(f[i]) - 128.0;
            let (x, y) = (i % W, i / W);
            sx += v * (x as f64 + 0.5);
            sy += v * (y as f64 + 0.5);
            s += v;
            for (dx, dy) in [
                (-1, 0),
                (1, 0),
                (0, -1),
                (0, 1),
                (-1, -1),
                (1, 1),
                (-1, 1),
                (1, -1),
            ] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || ny < 0 || nx >= W as i64 || ny >= H as i64 {
                    continue;
                }
                let j = ny as usize * W + nx as usize;
                if !seen[j] && f[j] > 136 {
                    seen[j] = true;
                    todo.push(j);
                }
            }
        }
        out.push((sx / s, sy / s));
    }
    out
}

/// Where a transform puts a point of the source, as the painter places it (not rounded).
#[derive(Debug, Clone, Copy)]
struct Place {
    x0: f64,
    y0: f64,
    k: f64,
}

impl Place {
    /// A source of `src` (display size) placed by `t` in the film's frame.
    fn of(t: &Transform, src: (f64, f64)) -> Place {
        let k = t.base(src, (W as u32, H as u32)) * t.scale;
        Place {
            x0: t.x * W as f64 - src.0 * k / 2.0,
            y0: t.y * H as f64 - src.1 * k / 2.0,
            k,
        }
    }

    /// The same on even pixels, as FFmpeg places a static one (`Transform::rect`).
    fn even(t: &Transform, src: (u32, u32)) -> Place {
        let r = t.rect(src, (W as u32, H as u32)).unwrap();
        Place {
            x0: r.x as f64,
            y0: r.y as f64,
            k: f64::from(r.w) / f64::from(r.crop.2),
        }
    }

    fn at(&self, (u, v): (f64, f64)) -> (f64, f64) {
        (self.x0 + u * self.k, self.y0 + v * self.k)
    }
}

/// The marks of a source of `src` as it shows them: `turned` footage shows a point (x, y) of its
/// picture at (y, 1 - x).
fn marks_of(src: (f64, f64), turned: bool) -> Vec<(f64, f64)> {
    (MARKS.iter())
        .map(|&(x, y)| match turned {
            false => (x * src.0 / 640.0, y * src.1 / 360.0),
            true => (y / 360.0 * src.0, (1.0 - x / 640.0) * src.1),
        })
        .collect()
}

/// Every mark wholly in the frame is found within `tol` px of where `place` puts it, and every
/// spot away from the frame's edges is such a mark.
fn check(f: &[u8], place: Place, marks: &[(f64, f64)], tol: f64, level: u8, what: &str) {
    let found = spots(f, level);
    let near = |p: (f64, f64)| {
        (found.iter())
            .map(|q| (q.0 - p.0).hypot(q.1 - p.1))
            .fold(f64::INFINITY, f64::min)
    };
    let half = 4.0 * place.k + 2.0;
    let mut wanted = 0;
    for &m in marks {
        let p = place.at(m);
        if p.0 < half || p.1 < half || p.0 > W as f64 - half || p.1 > H as f64 - half {
            continue;
        }
        wanted += 1;
        let d = near(p);
        assert!(
            d <= tol,
            "{what}: the mark at {p:?} is {d:.3} px from a spot of {found:?}"
        );
    }
    for q in &found {
        if q.0 < 3.0 || q.1 < 3.0 || q.0 > W as f64 - 3.0 || q.1 > H as f64 - 3.0 {
            continue;
        }
        let d = (marks.iter())
            .map(|&m| {
                let p = place.at(m);
                (q.0 - p.0).hypot(q.1 - p.1)
            })
            .fold(f64::INFINITY, f64::min);
        assert!(d <= tol.max(1.0), "{what}: a spot at {q:?} is no mark");
    }
    assert!(wanted > 0, "{what}: no mark in the frame");
}

/// The largest difference of two frames, and the mean one.
fn diff(a: &[u8], b: &[u8]) -> (u8, f64) {
    let big = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    (big, sum as f64 / a.len() as f64)
}

/// A keyed transform at clip frame `n` (of 30 a second): scale and pos go from `from` to `to`
/// over its first second, linearly.
fn between(from: Transform, to: Transform, n: usize) -> Transform {
    let a = (n as f64 / 30.0).min(1.0);
    let mix = |p: f64, q: f64| p + (q - p) * a;
    Transform {
        scale: mix(from.scale, to.scale),
        x: mix(from.x, to.x),
        y: mix(from.y, to.y),
        ..from
    }
}

fn t(scale: f64, x: f64, y: f64, fill: bool) -> Transform {
    Transform {
        scale,
        x,
        y,
        fill,
        ..Transform::default()
    }
}

#[test]
fn marks_land_where_a_transform_on_v1_puts_them() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("marks");
    let mut e = engine(&dir);
    let r = eval(
        &mut e,
        r#"project(fps=30, size=(320,180))
m = load("marks.mp4")
m10 = load("marks10.mp4")
up = load("turned.mp4")
pic = load("marks.png")
still = m | trim(0, 1s) | transform(scale=2, pos=(0.6, 0.4))
keyed = m | trim(0, 1s) | transform(scale=[(0s, 1), (1s, 2)], pos=[(0s, (0.5, 0.5)), (1s, (0.6, 0.4))])
same = m | trim(0, 1s) | transform(scale=[(0s, 2), (1s, 2)], pos=(0.6, 0.4))
deep = m10 | trim(0, 1s) | transform(scale=1.5, pos=(0.4, 0.55))
deepk = m10 | trim(0, 1s) | transform(scale=[(0s, 1), (1s, 1.5)], pos=[(0s, (0.5, 0.5)), (1s, (0.4, 0.55))])
turned = up | trim(0, 1s) | transform(fill=true, scale=1.2, pos=(0.5, 0.3))
turnedk = up | trim(0, 1s) | transform(fill=true, scale=[(0s, 1), (1s, 1.2)], pos=[(0s, (0.5, 0.5)), (1s, (0.5, 0.3))])
photo = pic | trim(0, 1s) | transform(scale=1.5, pos=(0.4, 0.6))
photok = pic | trim(0, 1s) | transform(scale=[(0s, 1), (1s, 1.5)], pos=[(0s, (0.5, 0.5)), (1s, (0.4, 0.6))])
small = m | trim(0, 1s) | transform(scale=0.6, pos=(0.3, 0.6))
timeline(still, keyed, same, deep, deepk, turned, turnedk, photo, photok, small, gap(1s), gap(1s))
over = place(m | trim(0, 1s) | transform(scale=0.6, pos=(0.3, 0.6)), at=10s)
over2 = place(m | trim(0, 1s) | transform(scale=2, pos=(0.6, 0.4)), at=11s)
"#,
    );
    // The timeline says where each picture lies.
    assert!(
        r.text.contains("still[00:00.000+30f 200%, (0.6, 0.4)]")
            && r.text
                .contains("turnedk[00:06.000+30f 100%, (0.5, 0.5), fill, keys: scale, pos]"),
        "{}",
        r.text
    );
    assert_eq!(e.project().format_version(), 6);
    export(&mut e, "final", "film.mp4", None);
    let all = frames(&dir.join("film.mp4"));
    assert_eq!(all.len(), 360);
    let wide = (640.0, 360.0);
    let tall = (360.0, 640.0);
    let marks = marks_of(wide, false);
    let upright = marks_of(tall, true);
    for n in [0, 7, 15, 22, 29] {
        let at = |clip: usize| &all[clip * 30 + n];
        let what = |name: &str| format!("{name} frame {n}");
        // Static: on even pixels, as an overlay is, also cut out of a picture larger than the frame.
        let even = Place::even(&t(2.0, 0.6, 0.4, false), (640, 360));
        check(at(0), even, &marks, 0.3, 192, &what("still"));
        let key = between(t(1.0, 0.5, 0.5, false), t(2.0, 0.6, 0.4, false), n);
        check(
            at(1),
            Place::of(&key, wide),
            &marks,
            0.25,
            192,
            &what("keyed"),
        );
        check(
            at(2),
            Place::of(&t(2.0, 0.6, 0.4, false), wide),
            &marks,
            0.25,
            192,
            &what("same"),
        );
        // A static zoom and the same zoom as constant keys: within a pixel.
        let (big, mean) = diff(at(0), at(2));
        assert!(
            mean < 1.0 && big < 120,
            "still against same: {big} {mean:.3}"
        );
        let even = Place::even(&t(1.5, 0.4, 0.55, false), (640, 360));
        check(at(3), even, &marks, 0.3, 192, &what("10-bit"));
        let key = between(t(1.0, 0.5, 0.5, false), t(1.5, 0.4, 0.55, false), n);
        check(
            at(4),
            Place::of(&key, wide),
            &marks,
            0.25,
            192,
            &what("10-bit keyed"),
        );
        let even = Place::even(&t(1.2, 0.5, 0.3, true), (360, 640));
        check(at(5), even, &upright, 0.45, 192, &what("turned"));
        let key = between(t(1.0, 0.5, 0.5, true), t(1.2, 0.5, 0.3, true), n);
        check(
            at(6),
            Place::of(&key, tall),
            &upright,
            0.25,
            192,
            &what("turned keyed"),
        );
        let even = Place::even(&t(1.5, 0.4, 0.6, false), (640, 360));
        check(at(7), even, &marks, 0.3, 192, &what("picture"));
        let key = between(t(1.0, 0.5, 0.5, false), t(1.5, 0.4, 0.6, false), n);
        check(
            at(8),
            Place::of(&key, wide),
            &marks,
            0.3,
            192,
            &what("picture keyed"),
        );
        let even = Place::even(&t(0.6, 0.3, 0.6, false), (640, 360));
        check(at(9), even, &marks, 0.35, 170, &what("small"));
        // The same picture on V1 and on V2 over black: wholly in the frame the same; larger
        // than the frame within the rounding of the part cut out.
        let (big, mean) = diff(at(9), at(10));
        assert!(
            big <= 3 && mean < 0.1,
            "small on V1 and V2: {big} {mean:.3}"
        );
        let (big, mean) = diff(at(0), at(11));
        assert!(
            mean < 1.0 && big < 120,
            "still on V1 and V2: {big} {mean:.3}"
        );
    }
    // Outside the picture is black (the small one leaves the frame's edges).
    assert!(all[9 * 30][0] < 20 && all[9 * 30][W * H - 1] < 20);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Clip frames of `clip` in `film`'s frames: (frame of the film, frame of the clip).
fn frames_of_clip(e: &Engine, clip: &str) -> Vec<(usize, usize)> {
    let x = (e.project().layout().into_iter())
        .find(|x| matches!(&x.kind, PlacedKind::Clip { clip: c, .. } if c == clip))
        .unwrap();
    (0..x.frames as usize)
        .map(|n| (x.start as usize + n, n))
        .collect()
}

#[test]
fn dissolves_ranges_parts_proxies_and_history_of_zoomed_clips() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("joins");
    let mut e = engine(&dir);
    eval(
        &mut e,
        r#"project(fps=30, size=(320,180))
m = load("marks.mp4")
big = load("big.mp4")
a = m | trim(0, 1s) | transform(scale=2, pos=(0.6, 0.4))
b = m | trim(0, 1.5s) | transform(fill=true, scale=[(0s, 1), (1s, 2)], pos=[(0s, (0.5, 0.5)), (1s, (0.4, 0.5))])
c = big | trim(0, 1s) | transform(scale=[(0s, 1.2), (1s, 1.6)], pos=(0.45, 0.55))
timeline(a, dissolve(10f), b, c)
"#,
    );
    export(&mut e, "final", "whole.mp4", None);
    let whole = frames(&dir.join("whole.mp4"));
    let wide = (640.0, 360.0);
    let marks = marks_of(wide, false);
    let a_at = Place::even(&t(2.0, 0.6, 0.4, false), (640, 360));
    let b_at = |n: usize| between(t(1.0, 0.5, 0.5, true), t(2.0, 0.4, 0.5, true), n);
    // In the dissolve both show, each where it is at its own frame.
    let (a_frames, b_frames) = (frames_of_clip(&e, "a"), frames_of_clip(&e, "b"));
    let blend: Vec<usize> = (b_frames.iter())
        .map(|f| f.0)
        .filter(|k| a_frames.iter().any(|f| f.0 == *k))
        .collect();
    assert_eq!(blend.len(), 10, "{blend:?}");
    let mid = blend[5];
    let both: Vec<(f64, f64)> = marks.iter().map(|&m| a_at.at(m)).collect();
    let bn = b_frames.iter().find(|f| f.0 == mid).unwrap().1;
    let b_place = Place::of(&b_at(bn), wide);
    let found = spots(&whole[mid], 155);
    for p in both
        .iter()
        .copied()
        .chain(marks.iter().map(|&m| b_place.at(m)))
    {
        if p.0 < 8.0 || p.1 < 8.0 || p.0 > W as f64 - 8.0 || p.1 > H as f64 - 8.0 {
            continue;
        }
        let d = (found.iter())
            .map(|q| (q.0 - p.0).hypot(q.1 - p.1))
            .fold(f64::INFINITY, f64::min);
        assert!(d < 1.0, "dissolve frame {mid}: {p:?} {d:.2} from {found:?}");
    }
    for (k, n) in b_frames.iter().filter(|f| !blend.contains(&f.0)) {
        let what = format!("b frame {n}");
        check(
            &whole[*k],
            Place::of(&b_at(*n), wide),
            &marks,
            0.25,
            192,
            &what,
        );
    }
    for (k, n) in frames_of_clip(&e, "c") {
        let key = between(t(1.2, 0.45, 0.55, false), t(1.6, 0.45, 0.55, false), n);
        let place = Place::of(&key, (1280.0, 720.0));
        check(
            &whole[k],
            place,
            &marks_of((1280.0, 720.0), false),
            0.25,
            192,
            &format!("c frame {n}"),
        );
    }

    // A range from inside the push, the push split in its middle and the film in parts: the
    // whole's frames.
    let same = |got: &[Vec<u8>], want: &[Vec<u8>], what: &str| {
        assert_eq!(got.len(), want.len(), "{what}");
        for (k, (g, w)) in got.iter().zip(want).enumerate() {
            let (big, mean) = diff(g, w);
            // Coded apart, single pixels at the edges of a moving mark differ by up to 27 levels;
            // the mean tells: a push 0.15 px off would be about 0.05.
            assert!(
                big <= 40 && mean < 0.05,
                "{what} frame {k}: {big} {mean:.3}"
            );
        }
    };
    let first = b_frames[15].0;
    export(
        &mut e,
        "final",
        "range.mp4",
        Some((&format!("{first}f"), "70f")),
    );
    same(&frames(&dir.join("range.mp4")), &whole[first..70], "range");
    let before = e.project().clone();
    eval(&mut e, "split(b, at=0.5s)");
    export(&mut e, "final", "split.mp4", None);
    same(&frames(&dir.join("split.mp4")), &whole, "split");
    assert!(e.tx("undo", None, None).ok);
    assert_eq!(e.project().clips, before.clips);
    // Split by the number of inputs, not taken from the parts kept of the finals before (D74).
    e.set_final_cache_limit(0);
    e.set_render_input_limit(2);
    let text = export(&mut e, "final", "parts.mp4", None);
    assert!(text.contains(" parts, joined and verified"), "{text}");
    same(&frames(&dir.join("parts.mp4")), &whole, "parts");
    e.set_render_input_limit(64);
    e.set_final_cache_limit(cinecut_engine::FINAL_CACHE_BYTES);

    // A preview from proxies (big.mp4 has one of 960x540): the marks where the original's are.
    let r = e.inspect(
        &InspectReq {
            q: Some("proxy".into()),
            id: Some("big".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let text = export(&mut e, "preview", "preview.mp4", None);
    assert!(text.contains("prox"), "{text}");
    let preview = frames(&dir.join("preview.mp4"));
    for (k, n) in frames_of_clip(&e, "c") {
        let key = between(t(1.2, 0.45, 0.55, false), t(1.6, 0.45, 0.55, false), n);
        let place = Place::of(&key, (1280.0, 720.0));
        let marks = marks_of((1280.0, 720.0), false);
        check(
            &preview[k],
            place,
            &marks,
            0.5,
            192,
            &format!("preview c frame {n}"),
        );
    }

    // Opened again, the project is the same and renders the same.
    assert!(e.tx("save", None, None).ok);
    let again = engine(&dir);
    assert_eq!(again.project().clips, e.project().clips);
    let mut again = again;
    export(&mut again, "final", "again.mp4", None);
    same(&frames(&dir.join("again.mp4")), &whole, "reopened");

    // Undone, the transform is gone and the clip fills the frame as before.
    eval(&mut e, "a = a | transform()");
    assert_eq!(e.project().clips["a"].transform, None);
    assert!(e.tx("undo", None, None).ok);
    assert!(e.project().clips["a"].transform.is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cancelled_push_leaves_no_file_and_hostile_values_are_refused() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("hostile");
    let mut e = engine(&dir);
    eval(
        &mut e,
        r#"project(fps=30, size=(320,180))
l = load("long.mp4")
push = l | trim(0, 6s) | transform(fill=true, scale=[(0s, 1), (6s, 1.5)], pos=[(0s, (0.5, 0.5)), (6s, (-1, 2))])
timeline(push)
"#,
    );
    // Cancelled while it paints.
    let cancel = CancelToken::new();
    let c = cancel.clone();
    let cancel = cancel.reporting(Progress::new(move |done, _| {
        if done > 0.05 {
            c.cancel();
        }
    }));
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("cancelled.mp4".into()),
            from: None,
            to: None,
        },
        &cancel,
    );
    assert!(!r.ok && r.text.contains("cancel"), "{}", r.text);
    assert!(!dir.join("cancelled.mp4").exists());
    // Pushed out of the frame: a warning, and the frames are black there.
    let said = lint(&mut e);
    assert!(said.contains("WARN OFF_FRAME push"), "{said}");
    export(&mut e, "final", "off.mp4", Some(("5.9s", "6s")));
    let last = frames(&dir.join("off.mp4"));
    assert!(
        last.iter().all(|f| f.iter().all(|v| *v < 24)),
        "off the frame"
    );

    // Values out of range, and the wrong kinds.
    for (code, want) in [
        (
            "x = l | trim(0, 1s) | transform(scale=0)\ntimeline(x)",
            "BAD_TRANSFORM",
        ),
        (
            "x = l | trim(0, 1s) | transform(scale=9)\ntimeline(x)",
            "BAD_TRANSFORM",
        ),
        (
            "x = l | trim(0, 1s) | transform(pos=(5, 0.5))\ntimeline(x)",
            "BAD_TRANSFORM",
        ),
        (
            "x = l | trim(0, 1s) | transform(scale=[(0s, 1), (1s, 50)])\ntimeline(x)",
            "BAD_KEYS",
        ),
        (
            "x = l | trim(0, 1s) | transform(crop=(0.6, 0, 0.6, 0))\ntimeline(x)",
            "BAD_TRANSFORM",
        ),
        (
            "x = l | trim(0, 1s) | transform(fill=2)\ntimeline(x)",
            "fill",
        ),
        (
            "x = l | trim(0, 1s) | transform(fill=\"yes\")\ntimeline(x)",
            "fill",
        ),
    ] {
        let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
        assert!(!r.ok && r.text.contains(want), "{code}: {}", r.text);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_zoom_that_shows_pixels_larger_says_so_once() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("upscaled");
    let mut e = engine(&dir);
    // 640x360 in 320x180: a pixel is half a pixel of the frame; at scale 4 it is two.
    let r = eval(
        &mut e,
        r#"project(fps=30, size=(320,180))
m = load("marks.mp4")
near = m | trim(0, 1s) | transform(scale=2.5)
far = m | trim(0, 1s) | transform(scale=[(0s, 1), (1s, 4)])
over = m | trim(0, 1s) | transform(scale=3.5, pos=(0.5, 0.5))
timeline(near, far)
pip = place(over, at=0s)
"#,
    );
    let said = lint(&mut e);
    assert!(!said.contains("UPSCALED near"), "{said}");
    assert!(
        said.contains("INFO UPSCALED far [00:01.000..00:02.000]: at scale 4 a pixel of 'm' covers 2.0 pixels of the frame; it stays sharp up to scale 3"),
        "{said}"
    );
    assert_eq!(said.matches("UPSCALED far").count(), 1, "{said}");
    assert_eq!(said.matches("INFO UPSCALED").count(), 2, "{said}");
    // A source smaller than the frame is not the zoom's doing.
    assert!(r.ok);
    eval(&mut e, "project(fps=30, size=(1280,720))");
    let said = lint(&mut e);
    assert!(!said.contains("UPSCALED"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pixel (Y, U, V) at (x, y) of a yuv420p frame of the film, 0..255.
fn colours(file: &Path, n: usize, at: &[(usize, usize)]) -> Vec<[i32; 3]> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-vf", &format!("select='eq(n,{n})'"), "-frames:v", "1"])
        .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1"])
        .output()
        .unwrap();
    let b = out.stdout;
    assert_eq!(b.len(), W * H * 3 / 2, "frame {n}");
    (at.iter())
        .map(|&(x, y)| {
            let c = W * H + (y / 2) * (W / 2) + x / 2;
            [b[y * W + x], b[c], b[c + W * H / 4]].map(i32::from)
        })
        .collect()
}

/// What comes before the transform (the look, the effects, a drawing's own look) moves with the
/// picture, static and with keys alike; the black beside it stays black; and a clip shows with its
/// transform in a transition an effect draws, as in a dissolve.
#[test]
fn looks_effects_drawings_and_drawn_transitions_of_zoomed_clips() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("looks");
    let mut e = engine(&dir);
    eval(
        &mut e,
        r##"project(fps=30, size=(320,180))
m = load("marks.mp4")
pic = load("marks.png")
card = draw("""<svg viewBox="0 0 {w} {h}"><rect x="{w * 0.25}" width="{w * 0.5}" height="{h}" fill="#808080"/></svg>""", dur=1s)
effect left() {
  picture
  draw("""<svg viewBox="0 0 {w} {h}"><rect width="{w / 2}" height="{h}" fill="#ffffff"/></svg>""")
}
effect half() {
  from
  to | mask("""<svg viewBox="0 0 {w} {h}"><rect width="{w / 2}" height="{h}" fill="white"/></svg>""")
}
g1 = m | trim(0, 1s) | grade(lift=0.2) | transform(scale=0.5, pos=(0.5, 0.5))
g2 = m | trim(0, 1s) | grade(lift=0.2) | transform(scale=[(0s, 0.5), (1s, 0.5)])
p1 = pic | trim(0s, 1s) | grade(lift=0.2) | transform(scale=0.5)
p2 = pic | trim(0s, 1s) | grade(lift=0.2) | transform(scale=[(0s, 0.5), (1s, 0.5)])
c1 = card | grade(lift=0.2) | transform(scale=0.5)
c2 = card | grade(lift=0.2) | transform(scale=[(0s, 0.5), (1s, 0.5)])
f1 = m | trim(0, 1s) | left() | transform(scale=0.5, pos=(0.5, 0.5))
f2 = m | trim(0, 1s) | left() | transform(scale=[(0s, 0.5), (1s, 0.5)])
t1 = m | trim(0, 1s) | transform(scale=0.5, pos=(0.25, 0.5))
t2 = m | trim(0, 1s) | transform(scale=[(0s, 0.5), (1s, 0.5)], pos=(0.25, 0.5))
timeline(g1, g2, p1, p2, c1, c2, f1, f2, t1, half(dur=1s), t2)
"##,
    );
    export(&mut e, "final", "looks.mp4", None);
    let film = dir.join("looks.mp4");
    // At scale 0.5 the picture covers x 80..240, y 45..135; grey 126 lifted by 0.2 is 145 in
    // limited range (0.2 + 0.8 * 110 / 219).
    let black = |p: [i32; 3]| p[0] <= 18 && (p[1] - 128).abs() <= 2 && (p[2] - 128).abs() <= 2;
    let near = |p: [i32; 3], y: i32| (p[0] - y).abs() <= 3 && (p[1] - 128).abs() <= 2;
    let lifted = 148;
    for (k, clip) in ["g1", "g2", "p1", "p2", "c1", "c2"].iter().enumerate() {
        let c = colours(
            &film,
            k * 30 + 12,
            &[(20, 90), (160, 20), (300, 170), (150, 70)],
        );
        assert!(c[..3].iter().all(|p| black(*p)), "{clip}: {c:?}");
        assert!(near(c[3], lifted), "{clip}: {c:?}, wanted {lifted}");
    }
    // What a drawing leaves empty inside its own frame is black too, not lifted.
    for k in [4, 5] {
        let c = colours(&film, k * 30 + 12, &[(100, 90), (220, 90)]);
        assert!(c.iter().all(|p| black(*p)), "drawing {k}: {c:?}");
    }
    // The effect's white half lies in the left half of the smaller picture.
    for (k, clip) in [(6, "f1"), (7, "f2")] {
        let c = colours(
            &film,
            k * 30 + 12,
            &[(40, 90), (100, 70), (200, 70), (280, 90)],
        );
        assert!(
            black(c[0]) && near(c[1], 235) && near(c[2], 126) && black(c[3]),
            "{clip}: {c:?}"
        );
    }
    // In the transition both clips show where their transforms put them (x 0..160): beside them
    // black, inside them grey, from either side.
    let c = colours(
        &film,
        8 * 30 + 15,
        &[(60, 70), (140, 70), (200, 90), (300, 90), (60, 20)],
    );
    assert!(
        near(c[0], 126) && near(c[1], 126) && black(c[2]) && black(c[3]) && black(c[4]),
        "transition: {c:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `fill=true` covers the frame however the clip is drawn: footage, a photo and a drawing, with and
/// without effects, static and with keys. Each way shows the same part of the picture.
#[test]
fn every_kind_of_clip_covers_the_frame() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("covers");
    let mut e = engine(&dir);
    let mut code = String::from(
        r##"project(fps=30, size=(320,180))
m = load("marks.mp4")
pic = load("marks.png")
card = draw("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h}" fill="#808080"/><rect x="{w * 0.5}" width="{w * 0.5}" height="{h}" fill="#e0e0e0"/></svg>""", dur=1s)
effect same() { picture | transform(scale=1) }
"##,
    );
    let mut names = Vec::new();
    for (k, src) in ["m", "pic", "card"].into_iter().enumerate() {
        for (j, (fx, keys)) in [
            ("", ""),
            (" | same()", ""),
            ("", ", scale=[(0s, 1), (0.2s, 1)]"),
            (" | same()", ", scale=[(0s, 1), (0.2s, 1)]"),
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("x{k}{j}");
            code.push_str(&format!(
                "{name} = {src} | trim(0s, 0.2s){fx} | transform(crop=(0.3, 0, 0.3, 0), fill=true{keys})\n"
            ));
            names.push(name);
        }
    }
    code.push_str(&format!("timeline({})", names.join(", ")));
    eval(&mut e, &code);
    export(&mut e, "final", "covers.mp4", None);
    let film = dir.join("covers.mp4");
    let at: Vec<(usize, usize)> = [0, 1, 40, 110, 210, 280, 318, 319]
        .into_iter()
        .flat_map(|x| [0, 30, 90, 150, 179].map(|y| (x, y)))
        .collect();
    for (k, group) in names.chunks(4).enumerate() {
        let frames: Vec<_> = (0..4)
            .map(|j| colours(&film, (k * 4 + j) * 6 + 3, &at))
            .collect();
        for (name, f) in group.iter().zip(&frames) {
            for ((p, want), xy) in f.iter().zip(&frames[0]).zip(&at) {
                assert!(p[0] > 40, "{name} leaves black at {xy:?}: {p:?}");
                assert!(
                    (0..3).all(|c| (p[c] - want[c]).abs() <= 6),
                    "{name} at {xy:?}: {p:?}, {} {want:?}",
                    group[0]
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Keys on scale and position of a clip on V2 place it as on V1 (D76): every kind of clip, over
/// black, gives the same frames; its marks lie where the formula says; and a drawing moves on every
/// frame and keeps its crop.
#[test]
fn keys_place_a_clip_on_v2_as_on_v1() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = workdir("v2");
    let mut e = engine(&dir);
    let kinds = [
        (
            "m",
            "",
            "scale=[(0s, 0.3), (1s, 0.7)], pos=[(0s, (0.3, 0.4)), (1s, (0.6, 0.55))]",
        ),
        (
            "m10",
            "",
            "scale=[(0s, 1), (1s, 1.5)], pos=[(0s, (0.5, 0.5)), (1s, (0.4, 0.55))]",
        ),
        ("up", "", "fill=true, scale=[(0s, 1), (1s, 1.2)]"),
        (
            "m",
            " | grade(lift=0.1)",
            "crop=(0.25, 0, 0, 0.25), scale=[(0s, 0.5), (1s, 0.9)]",
        ),
        ("m", " | soft()", "scale=[(0s, 0.5), (1s, 0.9)]"),
        (
            "card",
            " | grade(gain=0.8)",
            "crop=(0.5, 0, 0, 0), scale=[(0s, 0.2), (1s, 1)]",
        ),
        (
            "card",
            " | soft()",
            "crop=(0.5, 0, 0, 0), pos=[(0s, (0.3, 0.5)), (1s, (0.7, 0.5))]",
        ),
    ];
    let mut code = String::from(
        r##"project(fps=30, size=(320,180))
m = load("marks.mp4")
m10 = load("marks10.mp4")
up = load("turned.mp4")
card = draw("""<svg viewBox="0 0 {w} {h}"><rect width="{w * 0.5}" height="{h}" fill="#c02020"/><rect x="{w * 0.5}" width="{w * 0.5}" height="{h}" fill="#20c020"/></svg>""", dur=1s)
effect soft() { picture | blur(1) }
"##,
    );
    let (mut v1, mut v2) = (Vec::new(), String::new());
    for (k, (src, before, keys)) in kinds.iter().enumerate() {
        code.push_str(&format!(
            "a{k}x = {src} | trim(0, 1s){before} | transform({keys})\n"
        ));
        v2.push_str(&format!(
            "b{k}x = place({src} | trim(0, 1s){before} | transform({keys}), at={}s)\n",
            kinds.len() + k
        ));
        v1.push(format!("a{k}x"));
    }
    let gaps = vec!["gap(1s)"; kinds.len()].join(", ");
    eval(
        &mut e,
        &format!("{code}timeline({}, {gaps})\n{v2}", v1.join(", ")),
    );
    export(&mut e, "final", "v2.mp4", None);
    let all = frames(&dir.join("v2.mp4"));
    assert_eq!(all.len(), 2 * kinds.len() * 30);
    let marks = marks_of((640.0, 360.0), false);
    for (k, (src, before, _)) in kinds.iter().enumerate() {
        for n in [0, 1, 7, 15, 22, 29] {
            let (a, b) = (&all[k * 30 + n], &all[(kinds.len() + k) * 30 + n]);
            let (big, mean) = diff(a, b);
            // The mean is the noise of two encodes (FFmpeg 6.1: 0.37 at a cut to a small picture,
            // in the black around it).
            assert!(
                big <= 40 && mean < 0.5,
                "{src}{before} frame {n}: V1 and V2 differ by {big}, {mean:.3} on average"
            );
        }
        // The flat colour in the middle of the graded drawing, at its smallest and later: what
        // differs above is at edges and around it, not its colour.
        if before.contains("gain") {
            let film = dir.join("v2.mp4");
            for n in [0, 1, 15, 29] {
                let at = [(160, 90), (158, 92), (162, 88)];
                let (a, b) = (
                    colours(&film, k * 30 + n, &at),
                    colours(&film, (kinds.len() + k) * 30 + n, &at),
                );
                let far = (a.iter().flatten().zip(b.iter().flatten()))
                    .map(|(x, y)| (x - y).abs())
                    .max();
                assert!(far <= Some(4), "frame {n}: {a:?} on V1, {b:?} on V2");
            }
        }
        // A slow move goes on: no three frames show the same (the turned one shows grey and a
        // mark in the middle, where a zoom moves nothing).
        for n in (3..30).filter(|_| *src != "up") {
            for i in [k * 30 + n, (kinds.len() + k) * 30 + n] {
                let (big, _) = diff(&all[i - 3], &all[i]);
                assert!(big > 20, "{src}{before}: frame {i} stands still ({big})");
            }
        }
    }
    // Every frame of the first: where the formula puts it, not a pixel beside it.
    for n in 0..30 {
        let key = between(t(0.3, 0.3, 0.4, false), t(0.7, 0.6, 0.55, false), n);
        let at = Place::of(&key, (640.0, 360.0));
        check(
            &all[kinds.len() * 30 + n],
            at,
            &marks,
            0.3,
            160,
            &format!("V2 frame {n}"),
        );
    }
    // The drawing's red half is cut off; what is left is fitted into the frame, then scaled.
    let film = dir.join("v2.mp4");
    for first in [5, kinds.len() + 5] {
        let c = colours(
            &film,
            first * 30 + 15,
            &[(160, 90), (130, 90), (190, 90), (100, 90)],
        );
        let green = |p: [i32; 3]| p[0] > 60 && p[2] < 110;
        assert!(green(c[0]) && green(c[1]) && green(c[2]), "{c:?}");
        assert!(c[3][0] <= 18, "{c:?}");
    }
    // A range from inside a move, and the film in parts, hold the whole's frames.
    export(&mut e, "final", "v2range.mp4", Some(("220f", "260f")));
    let part = frames(&dir.join("v2range.mp4"));
    for (n, f) in part.iter().enumerate() {
        let (big, mean) = diff(f, &all[220 + n]);
        assert!(
            big <= 40 && mean < 0.25,
            "range frame {n}: {big}, {mean:.3}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
