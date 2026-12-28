//! Films made of pieces of one, two and three frames, in seeded orders (D66). FFmpeg's `concat`
//! gave a piece of picture of one frame no length, so the next began on its timestamp and the
//! encoder dropped or moved frames. Pieces that are one frame long as clips, as a one-frame
//! freeze or gap, as what a transition leaves of a clip or as a transition drawn by an effect,
//! by where a range starts or ends and by where a render in parts cuts, joined by cuts,
//! dissolves, dips, wipes and drawn transitions, with an overlay over them: every frame of the
//! export is the frame it should be, and the sound of every clip lies at its sample.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, Reply};
use cinecut_media::CancelToken;
use serde_json::json;
use std::path::Path;
use std::process::Command;

const W: usize = 320;
const H: usize = 180;
/// Frames of footage, at 30 fps.
const LENGTH: i64 = 360;
/// Samples of a frame at 30 fps and 48 kHz.
const SPF: i64 = 1_600;

/// Dark footage whose top half shows the frame number in 12 blocks (bit 0 on the left), with
/// pink noise as PCM.
fn footage(dir: &Path) {
    let picture = format!(
        "color=c=0x404040:s={W}x{H}:r=30:d=12,format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*12/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))',format=yuv420p"
    );
    let r = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", &picture])
        .args([
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=d=12:c=pink:r=48000:a=0.25:seed=3",
        ])
        .args([
            "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-crf", "12",
        ])
        .args(["-g", "30", "-c:a", "pcm_s16le", "-t", "12"])
        .arg(dir.join("src.mov"))
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
}

/// The 12-block code whose blocks lie on row `y` from `x` over `w` pixels.
fn code(frame: &[u8], x: usize, w: usize, y: usize) -> i64 {
    (0..12)
        .filter(|b| frame[y * W + x + w * (2 * b + 1) / 24] > 128)
        .map(|b| 1 << b)
        .sum()
}

/// For every frame of a file: the code of the picture (top half) and of the overlay (half size,
/// in the middle of the bottom half; 0 where there is none).
fn codes(file: &Path) -> Vec<(i64, i64)> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-map", "0:v:0", "-vf", "format=gray"])
        .args(["-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (out.stdout.chunks(W * H))
        .map(|f| (code(f, 0, W, H / 4), code(f, W / 4, W / 2, H / 2 + H / 8)))
        .collect()
}

/// Mono samples at 48 kHz of a file's sound, from sample `from` for `len`, silence before its
/// first.
fn sound(file: &Path, from: i64, len: i64) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-map", "0:a:0", "-af"])
        .arg(format!(
            "aresample=async=1:first_pts=0,adelay=delays=4800S:all=1,atrim=start_sample={}:end_sample={}",
            from + 4_800,
            from + 4_800 + len
        ))
        .args(["-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (out.stdout.as_chunks::<4>().0.iter())
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

/// The lag (in samples) at which `reference` (which starts `max` samples early) matches `got`
/// best, and how well (normalized correlation).
fn lag(got: &[f32], reference: &[f32], max: usize) -> (i64, f64) {
    let energy = got.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
    let mut sums = vec![0.0f64];
    for v in reference {
        sums.push(sums[sums.len() - 1] + f64::from(*v).powi(2));
    }
    let mut best = (0i64, f64::MIN);
    for l in 0..=2 * max {
        let Some(r) = reference.get(l..l + got.len()) else {
            break;
        };
        let dot: f64 = (got.iter().zip(r))
            .map(|(a, b)| f64::from(*a) * f64::from(*b))
            .sum();
        let c = dot / (energy * (sums[l + got.len()] - sums[l])).sqrt().max(1e-12);
        if c > best.1 {
            best = (l as i64 - max as i64, c);
        }
    }
    best
}

/// A seeded generator (64-bit LCG), so that a failing order can be made again.
struct Seeded(u64);

impl Seeded {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// A V1 clip of the film as it is expected.
struct Clip {
    /// Source frame of its first frame, or `None` for a gap.
    from: Option<i64>,
    /// Source frame of each of its frames.
    shows: Vec<i64>,
    /// Whether its sound follows its frames (not a freeze, not a gap).
    heard: bool,
    /// The transition into it: Cine-Pipe and frames.
    into: Option<(String, i64)>,
}

impl Clip {
    fn plain(from: i64, n: i64) -> Clip {
        Clip {
            from: Some(from),
            shows: (from..from + n).collect(),
            heard: true,
            into: None,
        }
    }
}

/// The overlay: its first timeline frame, its source's first frame, its length.
type Overlay = (i64, i64, i64);

struct Film {
    script: String,
    /// Per timeline frame: the source frame shown (`None` inside a transition), the overlay's
    /// source frame (0 without it).
    frames: Vec<(Option<i64>, i64)>,
    /// Stretches of clips' own sound: timeline frames `[a, b)` and the source frame at `a`.
    heard: Vec<(i64, i64, i64)>,
}

fn film(clips: &[Clip], overlays: &[Overlay]) -> Film {
    let mut script = String::from(
        "project(\"f\", fps=30, size=(320,180))\na = load(\"src.mov\")\neffect drawn() {\n  from\n  to | mask(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><rect width=\"{w * p}\" height=\"{h}\" fill=\"white\"/></svg>\"\"\")\n}\n",
    );
    let mut items = Vec::new();
    let mut frames: Vec<(Option<i64>, i64)> = Vec::new();
    let mut heard = Vec::new();
    let mut start = 0i64;
    for (i, c) in clips.iter().enumerate() {
        let n = c.shows.len() as i64;
        let d = c.into.as_ref().map_or(0, |t| t.1);
        if let Some((t, _)) = &c.into {
            items.push(t.clone());
        }
        match c.from {
            None => items.push(format!("gap({n}f)")),
            Some(f) => {
                let mut clip = format!(
                    "a | trim({f}f, {}f)",
                    f + c.shows.len() as i64 - i64::from(!c.heard)
                );
                if !c.heard {
                    // A freeze of one frame on the second frame of a clip of the shows' length.
                    clip += &format!(" | freeze(at={}f, dur=1f)", f + 1);
                }
                script += &format!("c{i} = {clip}\n");
                items.push(format!("c{i}"));
            }
        }
        start -= d;
        frames.truncate(start as usize);
        for (k, s) in c.shows.iter().enumerate() {
            let shown = if (k as i64) < d { None } else { Some(*s) };
            frames.push((shown, 0));
        }
        let next = clips
            .get(i + 1)
            .and_then(|c| c.into.as_ref())
            .map_or(0, |t| t.1);
        if c.heard && n - d - next > 0 {
            heard.push((start + d, start + n - next, c.shows[d as usize]));
        }
        start += n;
    }
    script += &format!("timeline({})\n", items.join(", "));
    for (j, &(at, from, n)) in overlays.iter().enumerate() {
        script += &format!(
            "o{j} = place(a | trim({from}f, {}f) | mute | transform(scale=0.5, pos=(0.5, 0.75)), at={at}f)\n",
            from + n
        );
        for k in 0..n {
            frames[(at + k) as usize].1 = from + k;
        }
    }
    Film {
        script,
        frames,
        heard,
    }
}

fn engine(dir: &Path, name: &str) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join(format!("{name}.cinecut"))),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn export(e: &mut Engine, out: &str, range: Option<(i64, i64)>) -> Reply {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: range.map(|r| json!(format!("{}f", r.0))),
            to: range.map(|r| json!(format!("{}f", r.1))),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{out}: {}", r.text);
    r
}

/// Exports film `f` whole, from `range` and in parts, and lists every frame and stretch of
/// sound that is not where it should be.
fn check(dir: &Path, name: &str, f: &Film, range: (i64, i64), bad: &mut Vec<String>) {
    let mut e = engine(dir, name);
    let r = e.eval(&f.script, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}\n{}", r.text, f.script);
    let source = sound(&dir.join("src.mov"), 0, LENGTH * SPF);
    let mut look = |what: &str, out: &str, from: i64, to: i64| {
        let file = dir.join(out);
        let got = codes(&file);
        if got.len() as i64 != to - from {
            bad.push(format!(
                "{name} {what}: {} frames, want {}",
                got.len(),
                to - from
            ));
        }
        for (j, &(picture, overlay)) in got.iter().enumerate() {
            let t = from + j as i64;
            let Some(&(want, over)) = f.frames.get(t as usize) else {
                break;
            };
            // Inside a transition without an overlay, the bottom half is the transition's.
            if want.is_some_and(|w| w != picture)
                || (overlay != over && (want.is_some() || over > 0))
            {
                bad.push(format!(
                    "{name} {what}: frame {t} shows {picture} under {overlay}, want {want:?} under {over}"
                ));
            }
        }
        let mix = sound(&file, 0, (to - from) * SPF);
        for &(a, b, src) in &f.heard {
            let (a, src) = if a < from {
                (from, src + from - a)
            } else {
                (a, src)
            };
            let b = b.min(to);
            if b <= a {
                continue;
            }
            // The stretch without 160 samples at either end, where the encoder smears a cut.
            let (lo, hi) = ((a - from) * SPF + 160, (b - from) * SPF - 160);
            let Some(got) = mix.get(lo as usize..hi as usize) else {
                bad.push(format!("{name} {what}: no sound at frames {a}..{b}"));
                continue;
            };
            let at = src * SPF + 160 - 48;
            let reference = &source[at.max(0) as usize..(at + hi - lo + 96) as usize];
            let (l, c) = lag(got, reference, 48);
            if l != 0 || c < 0.9 {
                bad.push(format!(
                    "{name} {what}: sound of frames {a}..{b} lies {l} samples from source frame {src} (correlation {c:.3})"
                ));
            }
        }
    };
    let total = f.frames.len() as i64;
    export(&mut e, &format!("{name}.mp4"), None);
    look("whole", &format!("{name}.mp4"), 0, total);
    export(&mut e, &format!("{name}_range.mp4"), Some(range));
    look("range", &format!("{name}_range.mp4"), range.0, range.1);
    e.set_render_input_limit(5);
    let r = export(&mut e, &format!("{name}_parts.mp4"), None);
    assert!(r.data["parts"].as_u64().unwrap() >= 3, "{}", r.data);
    look("parts", &format!("{name}_parts.mp4"), 0, total);
}

#[test]
fn pieces_of_one_frame_keep_every_frame_in_its_place() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("cinecut-one-frame-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    footage(&dir);
    let mut bad = Vec::new();
    let mut rng = Seeded(0x5eed_0001);
    let mut pick = |n: i64| -> Vec<Clip> {
        (0..n)
            .map(|_| Clip::plain(1 + rng.below(340) as i64, 1 + rng.below(3) as i64))
            .collect()
    };

    // Cuts: four clips of one frame, seeded pieces with a gap and a freeze of one frame among
    // them, three clips of one frame at the end.
    let mut cuts: Vec<Clip> = (0..4).map(|k| Clip::plain(10 + 20 * k, 1)).collect();
    cuts.extend(pick(16));
    cuts.push(Clip {
        from: None,
        shows: vec![0],
        heard: false,
        into: None,
    });
    cuts.extend(pick(8));
    cuts.push(Clip {
        from: Some(300),
        shows: vec![300, 301, 301, 302],
        heard: false,
        into: None,
    });
    cuts.extend(pick(8));
    cuts.extend((0..3).map(|k| Clip::plain(200 + 20 * k, 1)));
    let f = film(&cuts, &[]);
    // A range from the second frame of a clip of two to the first of a clip of three, where
    // there are such clips.
    let starts: Vec<(i64, usize)> = cuts
        .iter()
        .scan(0i64, |t, c| {
            let s = *t;
            *t += c.shows.len() as i64;
            Some((s, c.shows.len()))
        })
        .collect();
    let from = starts
        .iter()
        .find(|s| s.1 == 2 && s.0 > 4)
        .map_or(5, |s| s.0 + 1);
    let to = starts
        .iter()
        .rev()
        .find(|s| s.1 == 3 && s.0 > from + 10)
        .map_or(f.frames.len() as i64 - 2, |s| s.0 + 1);
    check(&dir, "cuts", &f, (from, to), &mut bad);

    // Joins: runs of short clips between dissolves, dips, wipes and drawn transitions, which
    // leave one frame of a clip or last one frame, with overlays over them. A transition at the
    // start leaves one frame of what comes before it.
    let t = |kind: &str, d: i64| Some((kind.to_string(), d));
    let into = |mut c: Clip, kind: Option<(String, i64)>| {
        c.into = kind;
        c
    };
    let one = |from: i64| Clip::plain(from, 1);
    let dips = vec![
        Clip::plain(10, 2),
        into(Clip::plain(30, 3), t("dip(2f)", 2)),
        one(40),
        one(50),
        Clip::plain(60, 2),
        into(Clip::plain(70, 3), t("dissolve(2f)", 2)),
        one(80),
        one(84),
        one(88),
        one(92),
        Clip::plain(96, 2),
        into(Clip::plain(100, 3), t("dip(2f)", 2)),
        into(Clip::plain(120, 3), t("wipe(1f)", 1)),
        into(Clip::plain(130, 2), t("dip(2f, color=\"white\")", 2)),
        one(140),
        one(150),
        one(160),
        Clip::plain(170, 2),
    ];
    let f = film(&dips, &[(1, 280, 6), (14, 320, 4)]);
    check(&dir, "dips", &f, (6, f.frames.len() as i64 - 4), &mut bad);
    let drawn = vec![
        Clip::plain(10, 2),
        into(Clip::plain(30, 2), t("drawn(dur=1f)", 1)),
        one(40),
        one(44),
        one(48),
        one(52),
        into(Clip::plain(60, 3), t("dissolve(1f)", 1)),
        into(Clip::plain(80, 2), t("drawn(dur=2f)", 2)),
        one(90),
        into(one(100), t("drawn(dur=1f)", 1)),
        one(110),
        one(120),
        into(Clip::plain(130, 2), t("dissolve(1f)", 1)),
        one(140),
    ];
    let f = film(&drawn, &[(2, 300, 8)]);
    check(&dir, "drawn", &f, (3, f.frames.len() as i64 - 2), &mut bad);
    // Runs joined only by dissolves and wipes, without an overlay: nothing after them counts
    // the frames again.
    let dissolves = vec![
        Clip::plain(10, 2),
        one(20),
        one(24),
        one(28),
        Clip::plain(32, 2),
        into(Clip::plain(40, 3), t("dissolve(2f)", 2)),
        one(50),
        one(54),
        one(58),
        Clip::plain(62, 2),
        into(Clip::plain(70, 3), t("wipe(1f)", 1)),
        into(Clip::plain(80, 2), t("dissolve(1f)", 1)),
        one(90),
        Clip::plain(94, 3),
        into(Clip::plain(100, 3), t("dissolve(1f)", 1)),
        into(Clip::plain(110, 3), t("dissolve(1f)", 1)),
        into(Clip::plain(120, 3), t("wipe(1f)", 1)),
        into(Clip::plain(130, 3), t("dissolve(1f)", 1)),
        into(Clip::plain(140, 3), t("dissolve(1f)", 1)),
        into(Clip::plain(150, 2), t("dissolve(1f)", 1)),
    ];
    let f = film(&dissolves, &[]);
    check(
        &dir,
        "dissolves",
        &f,
        (1, f.frames.len() as i64 - 3),
        &mut bad,
    );

    assert!(bad.is_empty(), "{}", bad.join("\n"));
    let _ = std::fs::remove_dir_all(&dir);
}
