//! Footage whose time base is coarser than 1/600 s (D58): MP4 and MOV written with the frame rate
//! as their time scale (24, 25, 30 and 50 fps), AVI at 25 and 29.97 fps, MXF at 29.97 fps and Ogg
//! Theora at 25 fps. FFmpeg rounds where a seek puts the timestamps to that time base and `setpts`
//! cut times to it, which moved clips a frame off in up to half of their frames; every film frame
//! now shows the source frame of the rule, computed here from the source's timestamps: the last
//! whose time from the in point, at the clip's speed, is less than k + 1/2 film frames. Clips from
//! in points on frames and between them, under and over half a second, past 10 s and near the end,
//! in films at the footage's rate and at others, whole, in ranges and in parts; at speeds, along
//! speed keys and through freezes; on an overlay with opacity keys and fades, under an effect and
//! shown by one; the timeline watched; the source watched one frame at a time, in a pass and from
//! a proxy, which previews read too. The Ogg has a key frame every 12 frames and clips through its
//! first three seconds, where it was sought a second early and moved (D57, amended).

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::PlacedKind;
use cinecut_model::pace::Pace;
use cinecut_model::time::{FLICKS, Time};
use cinecut_perception::Image;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The footage's size, and the films'.
const W: usize = 320;
const H: usize = 180;

/// Grey footage at `rate`, 13 s long, whose top half shows the frame number in 12 blocks (bit 0
/// on the left).
fn picture(rate: &str) -> String {
    format!(
        "color=c=gray:s={W}x{H}:r={rate}:d=13,format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*12/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))',format=yuv420p"
    )
}

/// (file, frame rate, options of the output).
fn recipes() -> Vec<(&'static str, &'static str, Vec<&'static str>)> {
    let x264 = [
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "16", "-pix_fmt", "yuv420p", "-threads",
        "2",
    ];
    let with = |a: &[&'static str], b: &[&'static str]| [a, b].concat();
    let pcm = ["-c:a", "pcm_s16le"];
    let aac = ["-c:a", "aac"];
    vec![
        (
            "t24.mov",
            "24",
            [
                &x264[..],
                &["-g", "48", "-video_track_timescale", "24"],
                &pcm,
            ]
            .concat(),
        ),
        (
            "t25.avi",
            "25",
            [&x264[..], &["-g", "48", "-bf", "0"], &pcm].concat(),
        ),
        (
            "t25.mp4",
            "25",
            [
                &x264[..],
                &["-g", "48", "-video_track_timescale", "25"],
                &aac,
            ]
            .concat(),
        ),
        (
            "t30.mp4",
            "30",
            [
                &x264[..],
                &["-g", "60", "-video_track_timescale", "30"],
                &aac,
            ]
            .concat(),
        ),
        (
            "t50.mp4",
            "50",
            [
                &x264[..],
                &["-g", "100", "-video_track_timescale", "50"],
                &aac,
            ]
            .concat(),
        ),
        (
            "t2997.avi",
            "30000/1001",
            [&x264[..], &["-g", "48", "-bf", "0"], &pcm].concat(),
        ),
        (
            "t2997.mxf",
            "30000/1001",
            with(
                &[
                    "-c:v",
                    "mpeg2video",
                    "-q:v",
                    "2",
                    "-g",
                    "15",
                    "-bf",
                    "2",
                    "-pix_fmt",
                    "yuv420p",
                ],
                &pcm,
            ),
        ),
        (
            // A key frame every 12 frames: sought a second before in points in its first three
            // seconds, FFmpeg landed before the sound's first page and moved the picture (D57).
            "t25.ogg",
            "25",
            vec![
                "-c:v",
                "libtheora",
                "-q:v",
                "9",
                "-g",
                "12",
                "-c:a",
                "libvorbis",
            ],
        ),
    ]
}

/// The folder of the footage (pink noise for its sound), made once, three files at a time; what
/// this FFmpeg has no encoder for is left out (`common::can_make`).
fn footage() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("cinecut-tb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let noise = "anoisesrc=d=13:c=pink:r=48000:a=0.25:seed=7";
        let recipes: Vec<_> = (recipes().into_iter())
            .filter(|(file, _, opts)| common::can_make(file, opts))
            .collect();
        for chunk in recipes.chunks(3) {
            std::thread::scope(|s| {
                for (file, rate, opts) in chunk {
                    let dir = &dir;
                    s.spawn(move || {
                        let r = Command::new("ffmpeg")
                            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
                            .args(["-f", "lavfi", "-i", &picture(rate)])
                            .args(["-f", "lavfi", "-i", noise])
                            .args(opts)
                            .args(["-t", "13"])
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

/// The 12-block code in the top half of the region `(x, y, w, h)` of a grey frame `width` wide.
fn code(frame: &[u8], width: usize, (x, y, w, h): (usize, usize, usize, usize)) -> u32 {
    let row = (y + h / 4) * width;
    (0..12)
        .filter(|b| frame[row + x + w * (2 * b + 1) / 24] > 128)
        .map(|b| 1 << b)
        .sum()
}

/// Every frame of a file decoded from its beginning, grey, at the film's size.
fn grey_frames(file: &Path) -> Vec<Vec<u8>> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-map", "0:v:0", "-vf", "scale=320:180,format=gray"])
        .args(["-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout.chunks(W * H).map(<[u8]>::to_vec).collect()
}

/// The value of `key` in a line of `ffprobe -of compact` (FFmpeg 6 lists a frame's side data
/// after what was asked for).
fn field(line: &str, key: &str) -> String {
    (line.split('|'))
        .find_map(|f| f.strip_prefix(key)?.strip_prefix('='))
        .unwrap()
        .to_string()
}

/// `1.458667` or `-0.021` as microseconds.
fn micros(s: &str) -> i64 {
    let (sign, s) = match s.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, s),
    };
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let us = format!("{frac:0<6}")[..6].parse::<i64>().unwrap();
    sign * (int.parse::<i64>().unwrap() * 1_000_000 + us)
}

/// A source decoded from its beginning: each frame's source time in flicks (exact: from its
/// timestamp and time base, less the container's start), the code it shows and its picture.
struct Decoded {
    times: Vec<i64>,
    codes: Vec<u32>,
    frames: Vec<Vec<u8>>,
    /// Flicks from one frame to the next.
    step: i64,
}

impl Decoded {
    fn of(file: &Path) -> Decoded {
        let out = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .arg("format=start_time:stream=time_base:frame=best_effort_timestamp")
            .args(["-of", "compact"])
            .arg(file)
            .output()
            .unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        let (mut start, mut tb, mut ts) = (0i64, (1i128, 1i128), Vec::new());
        for line in text.lines() {
            if line.starts_with("frame") {
                ts.push(field(line, "best_effort_timestamp").parse::<i128>().ok());
            } else if line.starts_with("stream") {
                let v = field(line, "time_base");
                let (n, d) = v.split_once('/').unwrap();
                tb = (n.parse().unwrap(), d.parse().unwrap());
            } else if line.starts_with("format") {
                start = micros(&field(line, "start_time"));
            }
        }
        // The container's start in flicks, to the nearest (as a probe reads it).
        let start = (start as i128 * 7056 * 2 + 10).div_euclid(20);
        let frames = grey_frames(file);
        assert_eq!(frames.len(), ts.len(), "{}", file.display());
        let unit = |t: i128| {
            let fl = t * tb.0 * FLICKS as i128;
            assert_eq!(fl % tb.1, 0, "{}: not a whole flick", file.display());
            (fl / tb.1 - start) as i64
        };
        let mut times: Vec<i64> = Vec::new();
        for t in &ts {
            times.push(match t {
                Some(t) => unit(*t),
                None => times[times.len() - 1] + (times[1] - times[0]),
            });
        }
        let step = times[1] - times[0];
        for (j, t) in times.iter().enumerate() {
            assert_eq!(
                *t,
                times[0] + j as i64 * step,
                "{}: frame {j}",
                file.display()
            );
        }
        let codes: Vec<u32> = frames.iter().map(|f| code(f, W, (0, 0, W, H))).collect();
        for (j, c) in codes.iter().enumerate() {
            assert_eq!(*c, j as u32, "{}: frame {j} shows {c}", file.display());
        }
        Decoded {
            times,
            codes,
            frames,
            step,
        }
    }

    /// The source time `num/den` of a frame after frame `n` (flicks, exact).
    fn at(&self, n: usize, (num, den): (i64, i64)) -> i64 {
        assert_eq!(self.step * num % den, 0);
        self.times[n] + self.step * num / den
    }

    /// The source frame that film frame `k` of a clip from `in_point` at `speed` shows in a film
    /// at `fps`: the last whose time from the in point, at the speed, is less than k + 1/2 film
    /// frames (exactly k + 1/2 belongs to frame k + 1); the first when none is.
    fn shown(
        &self,
        in_point: i64,
        (sn, sd): (i64, i64),
        (fnum, fden): (i64, i64),
        k: i64,
    ) -> usize {
        let at = (2 * k + 1) as i128 * sn as i128 * fden as i128 * FLICKS as i128;
        (self.times.iter())
            .rposition(|&t| 2 * (t - in_point) as i128 * sd as i128 * (fnum as i128) < at)
            .unwrap_or(0)
    }

    /// The first frame at or after source time `t`.
    fn at_or_after(&self, t: i64) -> usize {
        self.times.iter().position(|&x| x >= t).unwrap()
    }

    /// The frame a time given by hand names: the one it lies in, or the next when it lies
    /// within half a millisecond before it.
    fn named(&self, t: i64) -> usize {
        (self.times.iter())
            .rposition(|&x| x <= t + FLICKS / 2000)
            .unwrap()
    }
}

/// Flicks as Cine-Pipe seconds (nine digits name a flick exactly).
fn secs(fl: i64) -> String {
    format!("{}s", Time(fl).decimal_secs())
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

fn export(e: &mut Engine, kind: &str, out: &str, range: Option<(&str, &str)>) -> Reply {
    let r = e.export(
        &ExportReq {
            kind: Some(kind.into()),
            out: Some(out.into()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{out}: {}", r.text);
    r
}

/// The largest mean difference of a 20x20 block of two grey frames: encoding leaves a few
/// levels, another frame changes a block of the code entirely.
fn block_diff(a: &[u8], b: &[u8]) -> f64 {
    let mut worst: f64 = 0.0;
    for by in (0..H).step_by(20) {
        for bx in (0..W).step_by(20) {
            let mut sum = 0u64;
            for y in by..(by + 20).min(H) {
                for x in bx..bx + 20 {
                    sum += u64::from(a[y * W + x].abs_diff(b[y * W + x]));
                }
            }
            worst = worst.max(sum as f64 / (20 * (by + 20).min(H) - 20 * by) as f64);
        }
    }
    worst
}

/// Mismatches of the frames `got` (from film frame `from` on) against the source frame `want(k)`
/// gives for film frame `k` (none: not judged): the code and the picture.
fn compare(
    what: &str,
    got: &[Vec<u8>],
    from: usize,
    src: &Decoded,
    want: impl Fn(usize) -> Option<usize>,
    bad: &mut Vec<String>,
) {
    for (i, g) in got.iter().enumerate() {
        let k = from + i;
        let Some(j) = want(k) else {
            continue;
        };
        let c = code(g, W, (0, 0, W, H));
        let d = block_diff(g, &src.frames[j]);
        if c != src.codes[j] || d >= 40.0 {
            bad.push(format!(
                "{what}: film frame {k} shows source frame {c}, want {j} (block difference {d:.0})"
            ));
        }
    }
}

/// Film rates as Cine-Pipe writes them, and as fractions.
fn rate(fps: &str) -> (i64, i64) {
    match fps {
        "23.976" => (24000, 1001),
        "29.97" => (30000, 1001),
        "59.94" => (60000, 1001),
        n => (n.parse().unwrap(), 1),
    }
}

/// In points of the clips of a film (source frame, and how far after it, of a frame): on frames
/// and between them, under half a second (where reading starts at 0), past 10 s and near the end.
fn in_points(src: &Decoded) -> Vec<(usize, (i64, i64))> {
    let n = src.times.len();
    let past = src.at_or_after(10 * FLICKS + FLICKS / 5);
    vec![
        (0, (0, 1)),
        (3, (3, 10)),
        (5, (0, 1)),
        (11, (7, 10)),
        (40, (0, 1)),
        (61, (7, 10)),
        (137, (0, 1)),
        (199, (3, 10)),
        (past, (0, 1)),
        (past + 7, (1, 2)),
        (n - 14, (0, 1)),
        (n - 10, (7, 10)),
    ]
}

/// A film at `fps` of `file`: a clip of 4 frames from each in point, without sound.
fn film(file: &str, fps: &str, ins: &[i64]) -> String {
    let mut s = format!("project(\"t\", fps={fps}, size=(320,180))\na = load(\"{file}\")\n");
    for (i, at) in ins.iter().enumerate() {
        s += &format!("c{i} = a | trim({}, dur=4f) | mute\n", secs(*at));
    }
    let clips: Vec<String> = (0..ins.len()).map(|i| format!("c{i}")).collect();
    s + &format!("timeline({})\n", clips.join(", "))
}

#[test]
fn clips_of_coarse_time_bases_show_the_frames_of_the_rule_whole_in_ranges_and_in_parts() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    // Each footage in a film at its rate and at two others, among them rates where source
    // frames fall exactly halfway between film frames (24 fps in 30 and 25, 50 in 25).
    let films: [(&str, [&str; 3]); 8] = [
        ("t24.mov", ["24", "30", "25"]),
        ("t25.avi", ["25", "30", "50"]),
        ("t25.mp4", ["25", "24", "29.97"]),
        ("t30.mp4", ["30", "25", "24"]),
        ("t50.mp4", ["50", "25", "30"]),
        ("t2997.avi", ["29.97", "30", "25"]),
        ("t2997.mxf", ["29.97", "24", "59.94"]),
        ("t25.ogg", ["25", "30", "24"]),
    ];
    let mut bad = Vec::new();
    for (file, fpss) in films.into_iter().filter(|f| dir.join(f.0).exists()) {
        let src = Decoded::of(&dir.join(file));
        let mut points = in_points(&src);
        if file.ends_with(".ogg") {
            // And through its first three seconds.
            points.extend([
                (46, (3, 10)),
                (49, (0, 1)),
                (52, (1, 2)),
                (55, (7, 10)),
                (58, (0, 1)),
                (66, (3, 10)),
                (70, (0, 1)),
            ]);
        }
        let ins: Vec<i64> = (points.into_iter())
            .map(|(n, phase)| src.at(n, phase))
            .collect();
        for fps in fpss {
            let f = rate(fps);
            let stem = format!("{}_{}", file.replace('.', "_"), fps.replace('.', "_"));
            let mut e = engine(dir, &stem);
            eval(&mut e, &film(file, fps, &ins));
            let want = |k: usize| Some(src.shown(ins[k / 4], (1, 1), f, (k % 4) as i64));
            let out = format!("whole_{stem}.mp4");
            export(&mut e, "final", &out, None);
            let got = grey_frames(&dir.join(&out));
            assert_eq!(got.len(), 4 * ins.len(), "{out}");
            compare(&format!("{file} in {fps}"), &got, 0, &src, want, &mut bad);
            // At another rate (decoded from the in point, or from near the range in MP4/MOV) and
            // at the footage's (sought to the frame).
            let other = fps == fpss[1] && matches!(file, "t25.mp4" | "t25.avi" | "t25.ogg");
            if other || (fps == fpss[0] && matches!(file, "t24.mov" | "t2997.mxf")) {
                // A range across five clips, and the film in parts.
                let out = format!("range_{stem}.mp4");
                export(&mut e, "final", &out, Some(("10f", "30f")));
                let got = grey_frames(&dir.join(&out));
                assert_eq!(got.len(), 20, "{out}");
                let what = format!("{file} in {fps}, range");
                compare(&what, &got, 10, &src, want, &mut bad);
                e.set_render_input_limit(5);
                let out = format!("parts_{stem}.mp4");
                let r = export(&mut e, "final", &out, None);
                assert!(r.data["parts"].as_u64().unwrap() >= 2, "{}", r.data);
                let got = grey_frames(&dir.join(&out));
                let what = format!("{file} in {fps}, parts");
                compare(&what, &got, 0, &src, want, &mut bad);
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} frames wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// The source frame clip frame `k` of a clip along `pace` shows in a film at `fps`, by the rule:
/// the last whose time from the in point, along the clip's motion, is less than m + 1/2 frames, m
/// being the motion frame `k` shows (a held frame repeats). At a constant speed exactly; along
/// keys from the model's map, and `None` (not judged) within 10 µs of that point, where the map's
/// rounding and FFmpeg's doubles may differ.
fn along(src: &Decoded, pace: &Pace, (fnum, fden): (i64, i64), k: i64) -> Option<usize> {
    let m = pace.motion_frame(k);
    if let Some(s) = pace.speed() {
        let speed = (i64::from(s.num), i64::from(s.den));
        return Some(src.shown(pace.src_in.0, speed, (fnum, fden), m));
    }
    let point = (2 * m + 1) as i128 * fden as i128 * FLICKS as i128;
    let margin = 2 * fnum as i128 * 7056;
    let mut best = 0;
    for (j, &t) in src.times.iter().enumerate() {
        let x = 2 * pace.motion_timeline(Time(t)).0 as i128 * fnum as i128;
        if (x - point).abs() < margin {
            return None;
        }
        if x >= point {
            break;
        }
        best = j;
    }
    Some(best)
}

/// The source frame (of `src`) each film frame of V1 shows, by the rule, from the project.
fn v1_frames(e: &Engine, src: &Decoded, fps: (i64, i64)) -> Vec<Option<usize>> {
    let mut out = Vec::new();
    for x in e.project().layout() {
        let PlacedKind::Clip { pace, .. } = &x.kind else {
            panic!("only clips here");
        };
        out.extend((0..x.frames).map(|k| along(src, pace, fps, k)));
    }
    out
}

/// A film at `fps` of `file` along speeds, speed keys and freezes, from in points on frames and
/// between them, under half a second, past 10 s and near the end.
fn paced_film(file: &str, fps: &str, src: &Decoded) -> String {
    let n = src.times.len();
    let past = src.at_or_after(10 * FLICKS + FLICKS / 5);
    let ms = |m: i64| m * FLICKS / 1000;
    let at = |f: usize, phase: (i64, i64)| src.at(f, phase);
    let (i3, i4, i5) = (at(137, (3, 10)), at(199, (0, 1)), at(n - 24, (7, 10)));
    let clips = [
        format!("trim({}, dur=0.4s) | speed(0.5)", secs(at(3, (3, 10)))),
        format!("trim({}, dur=0.8s) | speed(2)", secs(at(61, (0, 1)))),
        format!("trim({}, dur=0.5s) | speed(1.25)", secs(at(past, (7, 10)))),
        format!("trim({}, dur=1s) | speed(0.8)", secs(at(40, (0, 1)))),
        format!(
            "trim({}, dur=1s) | speed(keys=[({}, 1), ({}, 0.5), ({}, 2)])",
            secs(i3),
            secs(i3 + ms(200)),
            secs(i3 + ms(500)),
            secs(i3 + ms(800)),
        ),
        format!(
            "trim({}, dur=0.6s) | freeze(at={}, dur=0.3s)",
            secs(i4),
            secs(i4 + ms(200))
        ),
        format!(
            "trim({}, dur=0.4s) | speed(0.5) | freeze(at={}, dur=0.2s)",
            secs(i5),
            secs(i5 + ms(100))
        ),
    ];
    let mut s = format!("project(\"s\", fps={fps}, size=(320,180))\na = load(\"{file}\")\n");
    for (i, c) in clips.iter().enumerate() {
        s += &format!("s{i} = a | {c} | mute\n");
    }
    let names: Vec<String> = (0..clips.len()).map(|i| format!("s{i}")).collect();
    s + &format!("timeline({})\n", names.join(", "))
}

#[test]
fn speeds_speed_keys_and_freezes_of_coarse_time_bases_show_the_frames_of_the_rule() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    let films = [
        ("t25.avi", "30"),
        ("t25.ogg", "30"),
        ("t2997.mxf", "25"),
        ("t24.mov", "30"),
        ("t50.mp4", "24"),
    ];
    let mut bad = Vec::new();
    for (file, fps) in films.into_iter().filter(|f| dir.join(f.0).exists()) {
        let src = Decoded::of(&dir.join(file));
        let f = rate(fps);
        let stem = format!("paced_{}_{}", file.replace('.', "_"), fps);
        let mut e = engine(dir, &stem);
        eval(&mut e, &paced_film(file, fps, &src));
        let want = v1_frames(&e, &src, f);
        let unjudged = want.iter().filter(|w| w.is_none()).count();
        assert!(
            unjudged <= 2,
            "{file} in {fps}: {unjudged} frames near a point"
        );
        let at = |k: usize| want[k];
        let out = format!("{stem}.mp4");
        export(&mut e, "final", &out, None);
        let got = grey_frames(&dir.join(&out));
        assert_eq!(got.len(), want.len(), "{out}");
        compare(&format!("{file} in {fps}"), &got, 0, &src, at, &mut bad);
        if file == "t25.ogg" || file == "t2997.mxf" {
            let out = format!("{stem}_range.mp4");
            export(&mut e, "final", &out, Some(("20f", "80f")));
            let got = grey_frames(&dir.join(&out));
            let what = format!("{file} in {fps}, range");
            compare(&what, &got, 20, &src, at, &mut bad);
            e.set_render_input_limit(3);
            let out = format!("{stem}_parts.mp4");
            let r = export(&mut e, "final", &out, None);
            assert!(r.data["parts"].as_u64().unwrap() >= 2, "{}", r.data);
            let got = grey_frames(&dir.join(&out));
            let what = format!("{file} in {fps}, parts");
            compare(&what, &got, 0, &src, at, &mut bad);
        }
    }
    assert!(
        bad.is_empty(),
        "{} frames wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// The code of a frame `watch` returned (PNG) in region `r`, below its label.
fn watched_code(e: &Engine, png: &[u8], dir: &Path, r: (usize, usize, usize, usize)) -> u32 {
    // A file of its own: tests that watch run side by side.
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file = dir.join(format!("watched-{}-{n}.png", std::process::id()));
    std::fs::write(&file, png).unwrap();
    let img: Image = extract_frame(
        e.backend().unwrap(),
        &file,
        Time::ZERO,
        W as u32,
        H as u32,
        &CancelToken::new(),
    )
    .unwrap();
    let grey: Vec<u8> = (0..H)
        .flat_map(|y| (0..W).map(move |x| (y, x)))
        .map(|(y, x)| {
            let [r, g, b] = img.get(x as u32, y as u32);
            ((u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000) as u8
        })
        .collect();
    // The label `watch` draws covers the top 40 rows; the code is read lower in its half.
    let (x, y, w, h) = r;
    code(&grey, W, (x, y + h / 6, w, h))
}

/// Frames of `target` watched at `times` (flicks of the film or the source): the code each shows
/// in region `r`.
fn watch(
    e: &mut Engine,
    target: &str,
    times: &[i64],
    dir: &Path,
    r: (usize, usize, usize, usize),
) -> Vec<u32> {
    let reply = e.watch(
        &WatchReq {
            target: target.into(),
            mode: Some("frames".into()),
            times: Some(times.iter().map(|t| json!(secs(*t))).collect()),
            size: Some(W as u32),
            format: Some("png".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(reply.ok, "{}", reply.text);
    assert_eq!(reply.images.len(), times.len(), "{}", reply.text);
    (reply.images.iter())
        .map(|img| watched_code(e, &img.data, dir, r))
        .collect()
}

#[test]
fn coarse_time_bases_under_an_overlay_in_effects_ranges_parts_and_previews() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    let a = Decoded::of(&dir.join("t25.avi"));
    let b = Decoded::of(&dir.join("t24.mov"));
    let d = Decoded::of(&dir.join("t2997.mxf"));
    // V1 at 30 fps: x, y under an effect, z under an effect that shows `take` (MXF) in its top
    // half, w (MOV at 24 fps, decoded near the frames a range needs, with its timestamps put back
    // when that is more than a second into it); over them from frame 6 to 126, a half-size overlay
    // of the MOV, lower right, with opacity keys and fades.
    let (ix, iy, iz) = (a.at(37, (3, 10)), a.at(112, (0, 1)), a.at(262, (7, 10)));
    let (iw, it, ip) = (b.at(250, (3, 10)), d.at(140, (3, 10)), b.at(20, (7, 10)));
    let film = format!(
        r#"project("o", fps=30, size=(320,180))
a = load("t25.avi")
b = load("t24.mov")
d = load("t2997.mxf")
effect keep() {{
  picture
}}
effect over(other) {{
  picture
  other | mask("""<svg viewBox="0 0 {{w}} {{h}}"><rect width="{{w}}" height="{{h / 2}}" fill="white"/></svg>""")
}}
take = d | trim({}, dur=2s) | mute
x = a | trim({}, dur=1s) | mute
y = a | trim({}, dur=1s) | mute | keep()
z = a | trim({}, dur=1s) | mute | over(other=take)
w = b | trim({}, dur=2s) | mute
timeline(x, y, z, w)
pip = place(b | trim({}, dur=4s) | mute | transform(scale=0.5, pos=(0.75, 0.75), opacity=[(0s, 0.7), (1s, 1)]) | fade_in(0.2s) | fade_out(0.2s), at=0.2s)
"#,
        secs(it),
        secs(ix),
        secs(iy),
        secs(iz),
        secs(iw),
        secs(ip),
    );
    let mut e = engine(dir, "overlay");
    eval(&mut e, &film);
    let f = (30, 1);
    // What V1 shows (z's top half: `take`'s frame for z's), and the overlay outside its fades.
    let mut v1: Vec<u32> = Vec::new();
    for (i, x) in e.project().layout().iter().enumerate() {
        let PlacedKind::Clip { pace, .. } = &x.kind else {
            panic!("only clips here");
        };
        for k in 0..x.frames {
            let code = match i {
                0 | 1 => a.codes[along(&a, pace, f, k).unwrap()],
                2 => d.codes[d.shown(it, (1, 1), f, k)],
                _ => b.codes[along(&b, pace, f, k).unwrap()],
            };
            v1.push(code);
        }
    }
    assert_eq!(v1.len(), 150);
    let mut pip: Vec<Option<u32>> = vec![None; 150];
    for o in e.project().overlay_layout() {
        for k in 6..o.frames - 6 {
            pip[(o.start + k) as usize] = Some(b.codes[along(&b, &o.pace, f, k).unwrap()]);
        }
    }
    assert_eq!(pip.iter().flatten().count(), 108);
    let lower_right = (W / 2, H / 2, W / 2, H / 2);
    let mut bad = Vec::new();
    let mut check = |what: &str, frames: &[Vec<u8>], from: usize| {
        for (i, g) in frames.iter().enumerate() {
            let k = from + i;
            let got = (code(g, W, (0, 0, W, H)), code(g, W, lower_right));
            if got.0 != v1[k] || pip[k].is_some_and(|p| p != got.1) {
                bad.push(format!(
                    "{what}: film frame {k} shows {got:?}, want ({}, {:?})",
                    v1[k], pip[k]
                ));
            }
        }
    };
    export(&mut e, "final", "overlay_whole.mp4", None);
    let whole = grey_frames(&dir.join("overlay_whole.mp4"));
    assert_eq!(whole.len(), 150);
    check("whole", &whole, 0);
    // Ranges: one across y and z, one that starts 1.2 s into w and 3.9 s into the overlay.
    export(&mut e, "final", "overlay_range.mp4", Some(("40f", "100f")));
    check("range", &grey_frames(&dir.join("overlay_range.mp4")), 40);
    export(&mut e, "final", "overlay_late.mp4", Some(("126f", "150f")));
    check(
        "late range",
        &grey_frames(&dir.join("overlay_late.mp4")),
        126,
    );
    e.set_render_input_limit(2);
    let r = export(&mut e, "final", "overlay_parts.mp4", None);
    assert!(r.data["parts"].as_u64().unwrap() >= 2, "{}", r.data);
    check("parts", &grey_frames(&dir.join("overlay_parts.mp4")), 0);
    e.set_render_input_limit(64);
    // Previews: frames of the timeline watched one by one.
    let picks = [10, 40, 70, 100, 131];
    let times: Vec<i64> = picks.iter().map(|k| k * FLICKS / 30).collect();
    let got = watch(&mut e, "timeline", &times, dir, (0, 0, W, H));
    let under = watch(&mut e, "timeline", &times, dir, lower_right);
    for ((k, c), p) in picks.iter().zip(got).zip(under) {
        let k = *k as usize;
        if c != v1[k] || pip[k].is_some_and(|w| w != p) {
            bad.push(format!(
                "preview: film frame {k} shows ({c}, {p}), want ({}, {:?})",
                v1[k], pip[k]
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{} frames wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// The code of a decoded RGB frame at the film's size.
fn image_code(img: &Image) -> u32 {
    let grey: Vec<u8> = (0..H)
        .flat_map(|y| (0..W).map(move |x| (y, x)))
        .map(|(y, x)| {
            let [r, g, b] = img.get(x as u32, y as u32);
            ((u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000) as u8
        })
        .collect();
    code(&grey, W, (0, 0, W, H))
}

/// Source frames watched at `times` (flicks from where the target starts, at most 8 a call):
/// each must be source frame `want(time)`.
fn watched(
    e: &mut Engine,
    target: &str,
    (src, dir): (&Decoded, &Path),
    times: &[i64],
    want: impl Fn(i64) -> usize,
    bad: &mut Vec<String>,
) {
    for group in times.chunks(8) {
        let got = watch(e, target, group, dir, (0, 0, W, H));
        for (t, c) in group.iter().zip(got) {
            let j = want(*t);
            if c != src.codes[j] {
                bad.push(format!(
                    "{target} at {}: shows source frame {c}, want {j}",
                    secs(*t)
                ));
            }
        }
    }
}

#[test]
fn watched_frames_of_coarse_time_bases_and_of_their_proxies_are_those_renders_show() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    let files = [
        ("a", "t25.avi"),
        ("d", "t2997.mxf"),
        ("o", "t25.ogg"),
        ("m", "t24.mov"),
    ];
    let files: Vec<(&str, &str)> = files
        .into_iter()
        .filter(|f| dir.join(f.1).exists())
        .collect();
    let src: Vec<Decoded> = files
        .iter()
        .map(|(_, f)| Decoded::of(&dir.join(f)))
        .collect();
    let of = |id: &str| &src[files.iter().position(|f| f.0 == id).unwrap()];
    let (a, m) = (of("a"), of("m"));
    let mut film = String::from("project(\"w\", fps=30, size=(320,180))\n");
    for (id, f) in &files {
        film += &format!("{id} = load(\"{f}\")\n");
    }
    // A clip of `a` alone, one under an effect, and clips of `m` (24 fps in 30: every fourth
    // source frame lies exactly halfway between two film frames when the in point is on a frame).
    let (ia, iy) = (a.at(52, (3, 10)), a.at(280, (7, 10)));
    let im: Vec<i64> = [(0, (0, 1)), (13, (3, 10)), (100, (0, 1)), (251, (7, 10))]
        .iter()
        .map(|(n, p)| m.at(*n, *p))
        .collect();
    film += &format!(
        "effect keep() {{\n  picture\n}}\nca = a | trim({}, dur=1s) | mute\ncy = a | trim({}, dur=1s) | mute | keep()\n",
        secs(ia),
        secs(iy)
    );
    for (i, t) in im.iter().enumerate() {
        film += &format!("m{i} = m | trim({}, dur=12f) | mute\n", secs(*t));
    }
    film += "timeline(ca, cy, m0, m1, m2, m3)\n";
    let mut e = engine(dir, "watched");
    eval(&mut e, &film);
    let mut bad = Vec::new();
    // Sources, at times on frames and within them (a time names the frame it lies in), early,
    // past 10 s and near the end: one seek each.
    for ((id, _), s) in files.iter().zip(&src) {
        let n = s.times.len();
        let times: Vec<i64> = [
            (0, (0, 1)),
            (7, (3, 10)),
            (12, (7, 10)),
            (100, (0, 1)),
            (101, (3, 10)),
            (230, (1, 2)),
            (n - 30, (7, 10)),
            (n - 9, (0, 1)),
            (n - 3, (3, 10)),
        ]
        .iter()
        .map(|(f, p)| s.at(*f, *p))
        .collect();
        watched(&mut e, id, (s, dir), &times, |t| s.named(t), &mut bad);
    }
    // A clip: times from its in point, which lies within a frame.
    let ca: Vec<i64> = (0..8).map(|j| j * 3 * (a.step) + a.step / 10).collect();
    let want = |t| a.at_or_after(ia + a.times[a.named(t)]);
    watched(&mut e, "ca", (a, dir), &ca, want, &mut bad);
    // A clip under an effect: its frames as renders show them.
    let fps = (30, 1);
    let pace = |clip: &str| {
        (e.project().layout().into_iter())
            .find_map(|x| match x.kind {
                PlacedKind::Clip { clip: c, pace, .. } if c == clip => Some(pace),
                _ => None,
            })
            .unwrap()
    };
    let py = pace("cy");
    let ks = [0i64, 1, 2, 7, 13, 22, 29];
    let got = watch(
        &mut e,
        "cy",
        &ks.map(|k| k * FLICKS / 30),
        dir,
        (0, 0, W, H),
    );
    for (k, c) in ks.iter().zip(got) {
        let j = along(a, &py, fps, *k).unwrap();
        if c != a.codes[j] {
            bad.push(format!("cy frame {k}: shows source frame {c}, want {j}"));
        }
    }
    // Many frames close together are decoded in one pass, as each would be alone.
    let backend = e.backend().unwrap().clone();
    let cancel = CancelToken::new();
    for ((_, f), s) in files.iter().zip(&src) {
        let path = dir.join(f);
        let clock = cinecut_media::entry::clock(&backend, &path, &cancel)
            .unwrap()
            .unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        let entries = (*f == "t25.ogg")
            .then(|| cinecut_media::entry::scan(&backend, &path, "ogg", size, &cancel).unwrap());
        for (start, phase) in [(40, (0, 1)), (150, (3, 10)), (260, (7, 10))] {
            let times: Vec<Time> = (0..12).map(|i| Time(s.at(start + 4 * i, phase))).collect();
            let look = cinecut_media::decode::Look::default();
            let read = (entries.as_ref(), Some(&clock));
            let got = cinecut_media::decode::extract_source_frames(
                &backend, &path, read, &times, W as u32, H as u32, &look, &cancel,
            );
            for (t, img) in times.iter().zip(got) {
                let (c, j) = (image_code(&img.unwrap()), s.at_or_after(t.0));
                if c != s.codes[j] {
                    bad.push(format!(
                        "{f} in a pass at {}: shows source frame {c}, want {j}",
                        secs(t.0)
                    ));
                }
            }
        }
    }
    // Their proxies, whose time bases are finer (1/12800, 1/30000, 1/12288): the same frames
    // watched, and a preview reads them.
    for (id, _) in &files {
        let r = e.inspect(
            &InspectReq {
                q: Some("proxy".into()),
                id: Some(id.to_string()),
                ..Default::default()
            },
            &CancelToken::new(),
        );
        assert!(r.ok, "{}", r.text);
    }
    for ((id, _), s) in files.iter().zip(&src) {
        let times: Vec<i64> = [(5, (3, 10)), (61, (0, 1)), (190, (7, 10)), (290, (1, 2))]
            .iter()
            .map(|(f, p)| s.at(*f, *p))
            .collect();
        watched(&mut e, id, (s, dir), &times, |t| s.named(t), &mut bad);
    }
    let r = export(&mut e, "preview", "watched_preview.mp4", None);
    assert!(r.text.contains("from proxies"), "{}", r.text);
    let got = grey_frames(&dir.join("watched_preview.mp4"));
    let mut want: Vec<(usize, usize)> = Vec::new();
    for x in e.project().layout() {
        let PlacedKind::Clip { asset, pace, .. } = &x.kind else {
            panic!("only clips here");
        };
        let i = files.iter().position(|(id, _)| *id == asset).unwrap();
        want.extend((0..x.frames).map(|k| (i, along(&src[i], pace, fps, k).unwrap())));
    }
    assert_eq!(got.len(), want.len());
    for (k, (g, (i, j))) in got.iter().zip(want).enumerate() {
        let c = code(g, W, (0, 0, W, H));
        if c != src[i].codes[j] {
            bad.push(format!(
                "preview from proxies: film frame {k} shows {c}, want {j} of {}",
                files[i].1
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{} frames wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
}
