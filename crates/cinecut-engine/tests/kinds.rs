//! Kinds of files accepted since 0.8.0 (D65): DV (`.dv`), QuickTime by its old extension
//! (`.qt`), Core Audio (`.caf`), Ogg with sound only (`.oga`) and Windows Media Audio (`.wma`),
//! as FFmpeg writes them where it has the encoder and the muxer (`common::can_make`). Clips from
//! in points at 0 s and from 0.3 s to 30 s, on frames and 0.3 and 0.7 of a frame after them, show
//! the frames of the source decoded from its beginning, in a whole film, a range and in parts;
//! their sound, on V1 with the picture and on A2 alone, starts at its sample. The frames and
//! samples expected come from decoding the source from its beginning, never from a render.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, Reply};
use cinecut_media::CancelToken;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The film's size, and the size frames are compared at.
const W: usize = 320;
const H: usize = 180;
/// Microseconds of a frame at 25 fps, the footage's rate and the film's.
const FRAME: i64 = 40_000;
/// Seconds of footage.
const LENGTH: u32 = 32;
/// The clips' in points: a frame, and how far after it (microseconds); film frame `k` of a clip
/// shows source frame `n + k`, or `n + 1 + k` from 0.7 of a frame after `n` (D58).
const INS: [(i64, i64); 9] = [
    (0, 0),
    (7, 12_000),
    (20, 28_000),
    (63, 0),
    (175, 12_000),
    (258, 28_000),
    (438, 0),
    (600, 12_000),
    (750, 28_000),
];
/// Frames of each clip.
const CLIP: usize = 25;

/// Grey footage, 25 fps, whose top half shows the frame number in 12 blocks (bit 0 on the left).
fn picture() -> String {
    format!(
        "color=c=gray:s={W}x{H}:r=25:d={LENGTH},format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*12/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))',format=yuv420p"
    )
}

/// (file, options of the output, whether it has a picture).
fn recipes() -> Vec<(&'static str, Vec<&'static str>, bool)> {
    let sound =
        |codec: &'static str, format: &'static str| vec!["-vn", "-c:a", codec, "-f", format];
    vec![
        (
            // PAL DV25: 720x576, 4:2:0, a 16:9 picture, PCM at 48 kHz in stereo.
            "dv.dv",
            vec![
                "-vf",
                "scale=720:576,setsar=64/45",
                "-c:v",
                "dvvideo",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "pcm_s16le",
                "-ac",
                "2",
                "-f",
                "dv",
            ],
            true,
        ),
        (
            "h264.qt",
            vec![
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "16", "-g", "48", "-pix_fmt",
                "yuv420p", "-c:a", "aac", "-f", "mov",
            ],
            true,
        ),
        ("pcm.caf", sound("pcm_s16be", "caf"), false),
        ("alac.caf", sound("alac", "caf"), false),
        ("vorbis.oga", sound("libvorbis", "ogg"), false),
        ("flac.oga", sound("flac", "ogg"), false),
        ("opus.oga", sound("libopus", "ogg"), false),
        ("wmav2.wma", sound("wmav2", "asf"), false),
        ("wmav1.wma", sound("wmav1", "asf"), false),
    ]
}

/// The folder of the footage (pink noise for its sound), made once, three files at a time; what
/// this FFmpeg has no encoder for is left out.
fn footage() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("cinecut-kinds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let picture = picture();
        let noise = format!("anoisesrc=d={LENGTH}:c=pink:r=48000:a=0.25:seed=7");
        let recipes: Vec<_> = (recipes().into_iter())
            .filter(|(file, opts, _)| common::can_make(file, opts))
            .collect();
        for chunk in recipes.chunks(3) {
            std::thread::scope(|s| {
                for (file, opts, _) in chunk {
                    let (dir, picture, noise) = (&dir, &picture, &noise);
                    s.spawn(move || {
                        let r = Command::new("ffmpeg")
                            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
                            .args(["-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", noise])
                            .args(["-map", "1:a"])
                            .args(if opts[0] == "-vn" {
                                &[][..]
                            } else {
                                &["-map", "0:v"]
                            })
                            .args(opts)
                            .args(["-t", &LENGTH.to_string()])
                            .arg(dir.join(file))
                            .output()
                            .unwrap();
                        assert!(
                            r.status.success(),
                            "{file}: {}",
                            String::from_utf8_lossy(&r.stderr)
                        );
                    });
                }
            });
        }
        dir
    })
}

/// The 12-block code in the top half of a grey frame.
fn code(frame: &[u8]) -> u32 {
    let row = H / 4 * W;
    (0..12)
        .filter(|b| frame[row + W * (2 * b + 1) / 24] > 128)
        .map(|b| 1 << b)
        .sum()
}

/// The codes of every frame of a file decoded from its beginning, at the film's size.
fn codes(file: &Path) -> Vec<u32> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args([
            "-map",
            "0:v:0",
            "-vf",
            &format!("scale={W}:{H},format=gray"),
        ])
        .args(["-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout.chunks(W * H).map(code).collect()
}

/// Microseconds from the container's start to its first frame (`0` without a picture), and to
/// the container's start from FFmpeg's time 0.
fn starts(file: &Path) -> (i64, i64) {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-of", "csv=p=0", "-show_entries"])
        .args(["format=start_time:stream=codec_type,start_time"])
        .arg(file)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let us = |t: &str| (t.parse::<f64>().unwrap() * 1e6).round() as i64;
    let (mut video, mut start) = (None, 0);
    for line in text.lines() {
        match line.trim_end_matches(',').split(',').collect::<Vec<_>>()[..] {
            ["video", t] => video = Some(us(t)),
            [t] => start = us(t),
            _ => {}
        }
    }
    (video.map_or(0, |v| v - start), start)
}

/// Mono samples at 48 kHz of a file's first sound stream, from container time `from` (seconds,
/// by timestamps, the file decoded from its beginning, silence before its first sample) for `len`
/// samples. FFmpeg's WMA decoders time their first sample a frame late, 86 ms for 43 ms.
fn sound(file: &Path, from: Option<f64>, len: usize) -> Vec<f32> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-copyts"])
        .arg("-i")
        .arg(file)
        .args(["-map", "0:a:0"]);
    if let Some(t) = from {
        cmd.args([
            "-af",
            &format!("aresample=async=1:first_pts=0,atrim=start={t:.6}"),
        ]);
    }
    let out = cmd
        .args(["-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s: Vec<f32> = (out.stdout.as_chunks::<4>().0.iter())
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    s[..len.min(s.len())].to_vec()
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
        let dot: f64 = got
            .iter()
            .zip(r)
            .map(|(a, b)| f64::from(*a) * f64::from(*b))
            .sum();
        let c = dot / (energy * (sums[l + got.len()] - sums[l])).sqrt().max(1e-12);
        if c > best.1 {
            best = (l as i64 - max as i64, c);
        }
    }
    best
}

/// Microseconds as Cine-Pipe seconds.
fn secs(us: i64) -> String {
    format!("{}.{:06}s", us / 1_000_000, us % 1_000_000)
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

fn eval(e: &mut Engine, film: &str) {
    let r = e.eval(film, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}\n{film}", r.text);
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) -> Reply {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{out}: {}", r.text);
    r
}

/// Where the sound of clip `i` of a film lies against the source: the lag in samples of 0.2 s
/// from 60 ms into the clip, and how well it matches.
fn heard(mix: &[f32], i: usize, file: &Path, at: i64) -> (i64, f64) {
    let from = i * CLIP * 1920 + 2_880;
    let got = &mix[from..from + 9_600];
    let reference = sound(file, Some((at + 10_000) as f64 / 1e6), 9_600 + 4_800);
    lag(got, &reference, 2_400)
}

#[test]
fn new_kinds_of_files_show_their_frames_and_sound_from_every_in_point() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    let mut bad = Vec::new();
    let mut worst: f64 = 1.0;
    let n = INS.len();
    for (file, _, has_picture) in recipes().into_iter().filter(|r| dir.join(r.0).exists()) {
        let t0 = std::time::Instant::now();
        let path = dir.join(file);
        let stem = file.replace('.', "_");
        let (first, start) = starts(&path);
        let ins: Vec<i64> = INS.iter().map(|(f, p)| first + f * FRAME + p).collect();
        let mut clips = format!("project(\"k\", fps=25, size=({W},{H}))\na = load(\"{file}\")\n");
        for (i, t) in ins.iter().enumerate() {
            clips += &format!("c{i} = a | trim({}, dur={CLIP}f)\n", secs(*t));
        }
        let mut a2 = format!("timeline(gap({}f))\n", n * CLIP);
        for i in 0..n {
            a2 += &format!("music(c{i}, at={}f, volume=0db)\n", i * CLIP);
        }
        let mut films = vec![("A2", a2)];
        if has_picture {
            let all: Vec<String> = (0..n).map(|i| format!("c{i}")).collect();
            films.push(("V1", format!("timeline({})\n", all.join(", "))));
        }
        for (track, film) in films {
            let mut e = engine(dir, &format!("{stem}_{track}"));
            eval(&mut e, &format!("{clips}{film}"));
            let out = format!("{stem}_{track}.mp4");
            export(&mut e, &out, None);
            let mix = sound(&dir.join(&out), None, n * CLIP * 1920);
            // ASF keeps times in whole milliseconds, rounded up: a read lands within one.
            let tolerance = if file.ends_with(".wma") { 48 } else { 1 };
            for (i, t) in ins.iter().enumerate() {
                let (l, c) = heard(&mix, i, &path, start + t);
                worst = worst.min(c);
                if l.abs() > tolerance || c < 0.9 {
                    bad.push(format!(
                        "{file} on {track}, clip {i} from {}: sound {l} samples from where it belongs (correlation {c:.3})",
                        secs(*t)
                    ));
                }
            }
            if track != "V1" {
                continue;
            }
            let src = codes(&path);
            let want = |k: usize| {
                let (f, p) = INS[k / CLIP];
                src[(f + i64::from(p > 20_000)) as usize + k % CLIP]
            };
            let mut check = |what: &str, got: Vec<u32>, from: usize| {
                for (j, c) in got.iter().enumerate() {
                    if *c != want(from + j) {
                        bad.push(format!(
                            "{file} {what}: film frame {} shows source frame {c}, want {}",
                            from + j,
                            want(from + j)
                        ));
                    }
                }
            };
            let got = codes(&dir.join(&out));
            assert_eq!(got.len(), n * CLIP, "{out}");
            check("whole", got, 0);
            let out = format!("{stem}_range.mp4");
            export(&mut e, &out, Some(("40f", "130f")));
            check("range", codes(&dir.join(&out)), 40);
            e.set_render_input_limit(3);
            let out = format!("{stem}_parts.mp4");
            let r = export(&mut e, &out, None);
            assert!(r.data["parts"].as_u64().unwrap() >= 2, "{}", r.data);
            check("parts", codes(&dir.join(&out)), 0);
        }
        eprintln!("{file}: {:.1} s", t0.elapsed().as_secs_f64());
    }
    eprintln!("lowest correlation: {worst:.3}");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    let _ = std::fs::remove_dir_all(dir);
}
