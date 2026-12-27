//! Footage in containers FFmpeg does not seek exactly (D57): MPEG-TS with H.264 in short, long and
//! open GOPs and with MPEG-2, M2TS, MPEG-PS and Ogg; and in those it does: AVI, MXF, FLV,
//! Matroska written to a pipe (no cues), fragmented MP4, MP4 with a long and with an open GOP.
//! Every one shows the frames of the source decoded from its beginning: in whole exports of films
//! of short clips from in points on frames and between them all through the footage, in a range
//! and in parts, under an overlay of other such footage, under an effect and shown by one, in
//! previews, in frames watched one by one, in a pass and from a proxy; the sound of its clips
//! starts at its sample. Ogg is read from its start unless its only stream is Opus: Theora with
//! Vorbis whose key frames lie close, sound-only Vorbis and FLAC whose pages begin with the rest
//! of a packet, and Opus, from in points through their first three seconds and later.
//! And 42 s footage read from far before the time asked for (more than 10 s, where FFmpeg takes
//! a first timestamp for a broken clock): MPEG-PS, MPEG-TS with a single key frame, MPEG-TS
//! whose clock jumps or goes back, Ogg whose picture starts late, VP8 in IVF, sound-only MPEG-TS
//! and Wave64, with clips to their end. The frames expected come from decoding the source from
//! its beginning (ffprobe's timestamps, the codes the frames show), never from a render.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_perception::Image;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// The footage's size, and the film's.
const W: usize = 320;
const H: usize = 180;
/// Microseconds of a frame at 25 fps, the footage's rate and the film's.
const FRAME: i64 = 40_000;
/// Where a clip's in point lies after a frame `n`: 0.7 of a frame, so that film frame `k` of
/// the clip shows source frame `n + 1 + k` (the nearest) and never a tie.
const AFTER: i64 = 28_000;
/// Where the in points of the clips of a film of short clips lie after their frames, in turn
/// (microseconds): on the frame, 0.3 and 0.7 of a frame after it; and by how many frames film
/// frame `k` of such a clip shows a later frame than `n + k`. Film frame `k` shows the last source
/// frame whose time from the in point is less than k + 1/2 frames (D58: in footage whose time
/// base is a frame, AVI, MXF and Ogg here, 0.3 after a frame showed the next one before).
const PHASES: [(i64, i64); 3] = [(0, 0), (12_000, 0), (AFTER, 1)];

/// Grey footage, 25 fps, `secs` long, whose top half shows the frame number in 12 blocks (bit 0
/// on the left).
fn picture(secs: u32) -> String {
    format!(
        "color=c=gray:s={W}x{H}:r=25:d={secs},format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*12/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))',format=yuv420p"
    )
}

/// (file, options of the output, format when written to a pipe).
fn recipes() -> Vec<(&'static str, Vec<&'static str>, Option<&'static str>)> {
    let x264 = [
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "16", "-pix_fmt", "yuv420p", "-threads",
        "2",
    ];
    let m2v = [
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
    ];
    let with = |a: &[&'static str], b: &[&'static str]| [a, b].concat();
    let frag = "frag_keyframe+empty_moov+default_base_moof";
    vec![
        ("g48.ts", with(&x264, &["-g", "48", "-c:a", "aac"]), None),
        ("long.ts", with(&x264, &["-g", "250", "-c:a", "aac"]), None),
        (
            "open.ts",
            with(
                &x264,
                &["-x264-params", "open-gop=1:keyint=48", "-c:a", "aac"],
            ),
            None,
        ),
        ("mpeg2.ts", with(&m2v, &["-c:a", "mp2"]), None),
        (
            "g48.m2ts",
            with(
                &x264,
                &[
                    "-g",
                    "48",
                    "-c:a",
                    "ac3",
                    "-f",
                    "mpegts",
                    "-mpegts_m2ts_mode",
                    "1",
                ],
            ),
            None,
        ),
        ("ps.mpg", with(&m2v, &["-c:a", "mp2", "-f", "mpeg"]), None),
        (
            // A key frame every 12 frames: sought a second before in points in its first three
            // seconds, FFmpeg landed before the sound's first page and moved the picture (D57).
            "theora.ogg",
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
            None,
        ),
        (
            "g48.avi",
            with(&x264, &["-g", "48", "-c:a", "pcm_s16le"]),
            None,
        ),
        (
            "long.mxf",
            with(&m2v, &["-g", "60", "-c:a", "pcm_s16le"]),
            None,
        ),
        ("g48.flv", with(&x264, &["-g", "48", "-c:a", "aac"]), None),
        (
            "pipe.mkv",
            // Its sound starts before 0, as in every such file FFmpeg 6 writes, and its picture
            // after.
            with(
                &x264,
                &[
                    "-g",
                    "250",
                    "-c:a",
                    "aac",
                    "-vf",
                    "setpts=PTS+1",
                    "-output_ts_offset",
                    "-0.021",
                    "-avoid_negative_ts",
                    "disabled",
                ],
            ),
            Some("matroska"),
        ),
        (
            "frag.mp4",
            with(&x264, &["-g", "250", "-c:a", "aac", "-movflags", frag]),
            None,
        ),
        ("long.mp4", with(&x264, &["-g", "250", "-c:a", "aac"]), None),
        (
            "open.mp4",
            with(
                &x264,
                &["-x264-params", "open-gop=1:keyint=48", "-c:a", "aac"],
            ),
            None,
        ),
    ]
}

/// The folder of the footage (pink noise for its sound), made once, three files at a time; what
/// this FFmpeg has no encoder for is left out (`common::can_make`).
fn footage() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("cinecut-entries-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let picture = picture(13);
        let noise = "anoisesrc=d=13:c=pink:r=48000:a=0.25:seed=7";
        let recipes: Vec<_> = (recipes().into_iter())
            .filter(|(file, opts, _)| common::can_make(file, opts))
            .collect();
        for chunk in recipes.chunks(3) {
            std::thread::scope(|s| {
                for (file, opts, piped) in chunk {
                    let (dir, picture) = (&dir, &picture);
                    s.spawn(move || {
                        let mut cmd = Command::new("ffmpeg");
                        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
                            .args(["-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", noise])
                            .args(opts)
                            .args(["-t", "13"]);
                        let out = dir.join(file);
                        match piped {
                            Some(format) => {
                                cmd.args(["-f", format, "pipe:1"])
                                    .stdout(Stdio::from(std::fs::File::create(&out).unwrap()));
                            }
                            None => {
                                cmd.arg(&out);
                            }
                        }
                        let r = cmd.output().unwrap();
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

/// A source decoded from its beginning: each frame's time (microseconds of source time, from
/// the container's start), the code it shows and its picture.
struct Decoded {
    times: Vec<i64>,
    codes: Vec<u32>,
    frames: Vec<Vec<u8>>,
}

impl Decoded {
    fn of(file: &Path) -> Decoded {
        Decoded::read(file, false)
    }

    /// A source whose clock jumps or goes back, which FFmpeg makes run on from its first frame
    /// (the codes show its frames follow one another).
    fn run_on(file: &Path) -> Decoded {
        Decoded::read(file, true)
    }

    fn read(file: &Path, run_on: bool) -> Decoded {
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
                // The last frame of MPEG-2 in MPEG-PS comes without one.
                ts.push(field(line, "best_effort_timestamp").parse::<i128>().ok());
            } else if line.starts_with("stream") {
                let v = field(line, "time_base");
                let (n, d) = v.split_once('/').unwrap();
                tb = (n.parse().unwrap(), d.parse().unwrap());
            } else if line.starts_with("format") {
                start = micros(&field(line, "start_time"));
            }
        }
        let frames = grey_frames(file);
        assert_eq!(frames.len(), ts.len(), "{}", file.display());
        let mut times: Vec<i64> = Vec::new();
        for t in ts {
            times.push(match t {
                Some(t) => ((t * tb.0 * 1_000_000 * 2 + tb.1) / (2 * tb.1)) as i64 - start,
                None => times.last().unwrap() + FRAME,
            });
        }
        let codes: Vec<u32> = frames.iter().map(|f| code(f, W, (0, 0, W, H))).collect();
        if run_on {
            let first = times[0];
            times = (0..times.len()).map(|j| first + j as i64 * FRAME).collect();
            for (j, c) in codes.iter().enumerate() {
                assert_eq!(*c, codes[0] + j as u32, "{}: frame {j}", file.display());
            }
        }
        // Constant rate: frame j at the first frame's time plus j frames.
        for (j, t) in times.iter().enumerate() {
            assert_eq!(
                *t,
                times[0] + j as i64 * FRAME,
                "{}: frame {j}",
                file.display()
            );
        }
        Decoded {
            times,
            codes,
            frames,
        }
    }

    /// The in point of a clip whose first frame shows source frame `n + 1`.
    fn in_point(&self, n: i64) -> i64 {
        self.times[0] + n * FRAME + AFTER
    }

    /// The first frame at or after `t` (microseconds of source time).
    fn at_or_after(&self, t: i64) -> usize {
        self.times.iter().position(|&x| x >= t).unwrap()
    }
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

/// The value of `key` in a line of `ffprobe -of compact` (FFmpeg 6 lists a frame's side data
/// after what was asked for).
fn field(line: &str, key: &str) -> String {
    (line.split('|'))
        .find_map(|f| f.strip_prefix(key)?.strip_prefix('='))
        .unwrap()
        .to_string()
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

/// Starting frames of the clips of a film: 12, spread over the footage and the phases of its GOPs;
/// in Ogg, 13 more through its first three seconds.
fn starts(file: &str) -> Vec<i64> {
    let mut s: Vec<i64> = (0..12).map(|i| 20 + 21 * i).collect();
    if file.ends_with(".ogg") {
        s.extend([5, 13, 25, 33, 37, 46, 49, 52, 55, 58, 64, 67, 70]);
    }
    s
}

/// A film of `file`: a clip of 4 frames from each of `starts`, its in point on that frame or
/// after it (`PHASES`, in turn), without sound.
fn film(file: &str, src: &Decoded, starts: &[i64]) -> String {
    let mut s = format!("project(\"e\", fps=25, size=(320,180))\na = load(\"{file}\")\n");
    for (i, n) in starts.iter().enumerate() {
        let at = src.times[0] + n * FRAME + PHASES[i % 3].0;
        s += &format!("c{i} = a | trim({}, dur=4f) | mute\n", secs(at));
    }
    let clips: Vec<String> = (0..starts.len()).map(|i| format!("c{i}")).collect();
    s + &format!("timeline({})\n", clips.join(", "))
}

/// The source frame film frame `k` of a film of `starts` (`film`) shows.
fn shown(starts: &[i64], k: usize) -> usize {
    let (_, later) = PHASES[(k / 4) % 3];
    (starts[k / 4] + later + (k % 4) as i64) as usize
}

/// Mismatches of the frames `got` (from film frame `from` on) against the source frames
/// `want(k)` gives for film frame `k`: the code and the picture.
fn compare(
    what: &str,
    got: &[Vec<u8>],
    from: usize,
    want: impl Fn(usize) -> Option<(u32, Vec<u8>)>,
    bad: &mut Vec<String>,
) {
    for (i, g) in got.iter().enumerate() {
        let k = from + i;
        let Some((code_want, picture)) = want(k) else {
            continue;
        };
        let c = code(g, W, (0, 0, W, H));
        let d = block_diff(g, &picture);
        if c != code_want || d >= 40.0 {
            bad.push(format!(
                "{what}: film frame {k} shows source frame {c}, want {code_want} (block difference {d:.0})"
            ));
        }
    }
}

#[test]
fn footage_in_every_container_shows_its_frames_in_whole_films_ranges_and_parts() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    let mut bad = Vec::new();
    for (file, _, _) in recipes().into_iter().filter(|r| dir.join(r.0).exists()) {
        let src = Decoded::of(&dir.join(file));
        let starts = starts(file);
        let stem = file.replace('.', "_");
        let mut e = engine(dir, &stem);
        eval(&mut e, &film(file, &src, &starts));
        let want = |k: usize| {
            let j = shown(&starts, k);
            Some((src.codes[j], src.frames[j].clone()))
        };
        let out = format!("whole_{stem}.mp4");
        export(&mut e, &out, None);
        let got = grey_frames(&dir.join(&out));
        assert_eq!(got.len(), 4 * starts.len(), "{out}");
        compare(file, &got, 0, want, &mut bad);
        if file == "g48.ts" || file == "ps.mpg" {
            // A range across four clips, and the film in parts.
            let out = format!("range_{stem}.mp4");
            export(&mut e, &out, Some(("10f", "30f")));
            let got = grey_frames(&dir.join(&out));
            assert_eq!(got.len(), 20, "{out}");
            compare(&format!("{file} range"), &got, 10, want, &mut bad);
            e.set_render_input_limit(5);
            let out = format!("parts_{stem}.mp4");
            let r = export(&mut e, &out, None);
            assert!(r.data["parts"].as_u64().unwrap() >= 2, "{}", r.data);
            compare(
                &format!("{file} parts"),
                &grey_frames(&dir.join(&out)),
                0,
                want,
                &mut bad,
            );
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
        cinecut_model::Time::ZERO,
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

/// Frames of `target` watched at film or source frames `ks` (as `"{k * 0.04}s"`): the code each
/// shows in region `r`.
fn watch(
    e: &mut Engine,
    target: &str,
    ks: &[i64],
    dir: &Path,
    r: (usize, usize, usize, usize),
) -> Vec<u32> {
    let reply = e.watch(
        &WatchReq {
            target: target.into(),
            mode: Some("frames".into()),
            times: Some(ks.iter().map(|k| json!(secs(k * FRAME))).collect()),
            size: Some(W as u32),
            format: Some("png".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(reply.ok, "{}", reply.text);
    assert_eq!(reply.images.len(), ks.len(), "{}", reply.text);
    (reply.images.iter())
        .map(|img| watched_code(e, &img.data, dir, r))
        .collect()
}

#[test]
fn transport_streams_under_an_overlay_in_effects_previews_and_watched_frames() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    let a = Decoded::of(&dir.join("g48.ts"));
    let b = Decoded::of(&dir.join("long.ts"));
    let d = Decoded::of(&dir.join("ps.mpg"));
    // V1: x, y under an effect, z under an effect that shows `take` (MPEG-PS) in its top half;
    // over them from frame 6 to 66, a half-size overlay of the long-GOP stream, lower right.
    let (nx, ny, nz, nt, np) = (37, 112, 190, 140, 160);
    let film = format!(
        r#"project("o", fps=25, size=(320,180))
a = load("g48.ts")
b = load("long.ts")
d = load("ps.mpg")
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
timeline(x, y, z)
pip = place(b | trim({}, dur=2.4s) | mute | transform(scale=0.5, pos=(0.75, 0.75)), at=0.24s)
"#,
        secs(d.in_point(nt)),
        secs(a.in_point(nx)),
        secs(a.in_point(ny)),
        secs(a.in_point(nz)),
        secs(b.in_point(np)),
    );
    let mut e = engine(dir, "overlay");
    eval(&mut e, &film);
    let v1 = |k: usize| -> u32 {
        let k = k as i64;
        match k {
            0..25 => a.codes[(nx + 1 + k) as usize],
            25..50 => a.codes[(ny + 1 + k - 25) as usize],
            _ => d.codes[(nt + 1 + k - 50) as usize],
        }
    };
    let pip = |k: usize| -> Option<u32> {
        (6..66)
            .contains(&k)
            .then(|| b.codes[(np + 1 + k as i64 - 6) as usize])
    };
    let lower_right = (W / 2, H / 2, W / 2, H / 2);
    let mut bad = Vec::new();
    let mut check = |what: &str, frames: &[Vec<u8>], from: usize| {
        for (i, f) in frames.iter().enumerate() {
            let k = from + i;
            let got = (code(f, W, (0, 0, W, H)), code(f, W, lower_right));
            if got.0 != v1(k) || pip(k).is_some_and(|p| p != got.1) {
                bad.push(format!(
                    "{what}: film frame {k} shows {got:?}, want ({}, {:?})",
                    v1(k),
                    pip(k)
                ));
            }
        }
    };
    export(&mut e, "overlay_whole.mp4", None);
    let whole = grey_frames(&dir.join("overlay_whole.mp4"));
    assert_eq!(whole.len(), 75);
    check("whole", &whole, 0);
    export(&mut e, "overlay_range.mp4", Some(("20f", "56f")));
    check("range", &grey_frames(&dir.join("overlay_range.mp4")), 20);
    e.set_render_input_limit(2);
    let r = export(&mut e, "overlay_parts.mp4", None);
    assert!(r.data["parts"].as_u64().unwrap() >= 2, "{}", r.data);
    check("parts", &grey_frames(&dir.join("overlay_parts.mp4")), 0);
    e.set_render_input_limit(64);
    // Previews: frames of the timeline watched one by one.
    let picks = [10, 40, 60];
    let got = watch(&mut e, "timeline", &picks, dir, (0, 0, W, H));
    for (k, c) in picks.iter().zip(got) {
        if c != v1(*k as usize) {
            bad.push(format!(
                "preview: film frame {k} shows {c}, want {}",
                v1(*k as usize)
            ));
        }
    }
    // Source frames: the first frame at or after each time. One by one (at most 8 at a time)
    // late in GOPs, and in one pass.
    let one = [40, 88, 133, 180, 230, 275, 41, 89];
    sources(&mut e, "a", (&a, dir), &one, "g48.ts one by one", &mut bad);
    sources(
        &mut e,
        "d",
        (&d, dir),
        &[13, 44, 101, 209],
        "ps.mpg one by one",
        &mut bad,
    );
    let pass: Vec<i64> = (0..12).map(|i| 70 + 5 * i).collect();
    sources(
        &mut e,
        "a",
        (&a, dir),
        &pass,
        "g48.ts in one pass",
        &mut bad,
    );
    // And from its proxy, whose timestamps are its source times.
    let r = e.inspect(
        &InspectReq {
            q: Some("proxy".into()),
            id: Some("a".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let proxied = [43, 135, 236, 270];
    sources(
        &mut e,
        "a",
        (&a, dir),
        &proxied,
        "g48.ts from its proxy",
        &mut bad,
    );
    assert!(
        bad.is_empty(),
        "{} frames wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// Frames of source `target` watched at source frame times `ks`: each must be the first frame
/// at or after its time.
fn sources(
    e: &mut Engine,
    target: &str,
    (src, dir): (&Decoded, &Path),
    ks: &[i64],
    what: &str,
    bad: &mut Vec<String>,
) {
    for group in ks.chunks(8) {
        let got = watch(e, target, group, dir, (0, 0, W, H));
        for (k, c) in group.iter().zip(got) {
            let want = src.codes[src.at_or_after(k * FRAME)];
            if c != want {
                bad.push(format!("{what} at frame time {k}: shows {c}, want {want}"));
            }
        }
    }
}

#[test]
fn watched_frames_of_fragmented_mp4_are_never_late() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    let src = Decoded::of(&dir.join("frag.mp4"));
    let mut e = engine(dir, "frag");
    eval(
        &mut e,
        "project(\"f\", fps=25, size=(320,180))\nf = load(\"frag.mp4\")\n",
    );
    // Sought at these times without a lead, FFmpeg lands on a key frame shown after the frame
    // (measured with FFmpeg 9.1 on this footage: 64, 65, 128, 129).
    let ks = [64, 65, 128, 129, 63, 66, 127, 200];
    let got = watch(&mut e, "f", &ks, dir, (0, 0, W, H));
    let bad: Vec<String> = (ks.iter().zip(got))
        .filter_map(|(k, c)| {
            let want = src.codes[src.at_or_after(k * FRAME)];
            (c != want).then(|| format!("frame time {k}: shows {c}, want {want}"))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Mono samples at 48 kHz of a file's first sound stream, from container time `from` (seconds,
/// by timestamps, the file decoded from its beginning) for `len` samples.
fn sound(file: &Path, from: Option<f64>, len: usize) -> Vec<f32> {
    sound_of(file, from, false, len)
}

/// `sound`, or with `run_on` from time `from` of the clock FFmpeg makes run on over the jumps
/// of a file it corrects, counted from where its sound starts (decoded alone, as every reader
/// of Cinecut decodes it).
fn sound_of(file: &Path, from: Option<f64>, run_on: bool, len: usize) -> Vec<f32> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    if !run_on {
        cmd.arg("-copyts");
    }
    cmd.arg("-i").arg(file).args(["-map", "0:a:0"]);
    if let Some(t) = from {
        cmd.args(["-af", &format!("atrim=start={t:.6}")]);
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
    // Running sums of the reference's energy.
    let mut sums = vec![0.0f64];
    for v in reference {
        sums.push(sums[sums.len() - 1] + f64::from(*v).powi(2));
    }
    let mut best = (0i64, f64::MIN);
    for l in 0..=2 * max {
        let r = &reference[l..l + got.len()];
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

#[test]
fn sound_of_clips_from_transport_and_program_streams_starts_at_its_sample() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    let mut bad = Vec::new();
    let mut worst: f64 = 1.0;
    for file in ["g48.ts", "g48.m2ts", "ps.mpg"] {
        let src = Decoded::of(&dir.join(file));
        let start = {
            let out = Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "format=start_time",
                    "-of",
                    "csv=p=0",
                ])
                .arg(dir.join(file))
                .output()
                .unwrap();
            micros(String::from_utf8(out.stdout).unwrap().trim())
        };
        // Clips of a second from late in GOPs: their sound on V1, and on A2 (read without the
        // half second V1 reads before its in point) under the same clips muted.
        let starts = [40, 133, 230];
        let stem = file.replace('.', "_");
        let mut clips = format!("project(\"s\", fps=25, size=(320,180))\na = load(\"{file}\")\n");
        for (i, n) in starts.iter().enumerate() {
            clips += &format!("c{i} = a | trim({}, dur=1s)\n", secs(src.in_point(*n)));
        }
        let beds = "timeline(c0 | mute, c1 | mute, c2 | mute)\nmusic(c0, at=0s, volume=0db)\nmusic(c1, at=1s, volume=0db)\nmusic(c2, at=2s, volume=0db)\n";
        for (track, tail) in [("V1", "timeline(c0, c1, c2)\n"), ("A2", beds)] {
            let mut e = engine(dir, &format!("sound_{stem}_{track}"));
            eval(&mut e, &format!("{clips}{tail}"));
            let out = format!("sound_{stem}_{track}.mp4");
            export(&mut e, &out, None);
            let mix = sound(&dir.join(&out), None, 3 * 48_000);
            for (i, n) in starts.iter().enumerate() {
                // 0.2 s from 20 ms into the clip, against the source from 50 ms earlier.
                let got = &mix[i * 48_000 + 960..i * 48_000 + 10_560];
                let at = (start + src.in_point(*n) + 20_000 - 50_000) as f64 / 1e6;
                let reference = sound(&dir.join(file), Some(at), 9_600 + 4_800);
                let (l, c) = lag(got, &reference, 2_400);
                worst = worst.min(c);
                if l.abs() > 1 || c < 0.9 {
                    bad.push(format!(
                        "{file} on {track}, clip {i}: sound {l} samples from where it belongs (correlation {c:.3})"
                    ));
                }
            }
        }
    }
    eprintln!("lowest correlation: {worst:.3}");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Sound-only Ogg beside the footage, 13 s: Vorbis (two noises at its best quality, pages of up
/// to 10 s), FLAC and Opus (two noises at 256 kb/s, pages of up to 20 s), most of whose
/// pages begin with the rest of a packet, and Opus as FFmpeg writes it by default.
fn ogg_sound(dir: &Path) {
    let two = "anoisesrc=d=13:c=pink:r=48000:a=0.25:seed=7[l];anoisesrc=d=13:c=pink:r=48000:a=0.25:seed=8[r];[l][r]amerge=inputs=2";
    let pink = "anoisesrc=d=13:c=pink:r=48000:a=0.25:seed=7";
    let files: [(&str, &str, &[&str]); 4] = [
        (
            "vorbis.ogg",
            two,
            &[
                "-c:a",
                "libvorbis",
                "-q:a",
                "10",
                "-page_duration",
                "10000000",
            ],
        ),
        ("flac.ogg", pink, &["-c:a", "flac", "-sample_fmt", "s32"]),
        ("opus.ogg", pink, &["-c:a", "libopus"]),
        (
            "opus_c.ogg",
            two,
            &[
                "-c:a",
                "libopus",
                "-b:a",
                "256k",
                "-page_duration",
                "20000000",
            ],
        ),
    ];
    std::thread::scope(|s| {
        for (file, sound, opts) in files {
            if !common::can_make(file, opts) {
                continue;
            }
            s.spawn(move || {
                let make = |more: &[&str]| {
                    let r = Command::new("ffmpeg")
                        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
                        .args(["-filter_complex", sound])
                        .args(opts)
                        .args(more)
                        .arg(dir.join(file))
                        .output()
                        .unwrap();
                    assert!(
                        r.status.success(),
                        "{file}: {}",
                        String::from_utf8_lossy(&r.stderr)
                    );
                };
                make(&[]);
                // Which FLAC gets such pages depends on how FFmpeg fills them: with 24 bits a
                // sample 9.1 makes them, with 32 bits (experimental) 8.0 does.
                if file == "flac.ogg" {
                    let (continued, pages) = continued_pages(&dir.join(file));
                    if 2 * continued <= pages {
                        make(&["-strict", "-2"]);
                    }
                }
            });
        }
    });
}

/// How many pages of an Ogg file begin with the rest of a packet, and how many it has.
fn continued_pages(file: &Path) -> (usize, usize) {
    let b = std::fs::read(file).unwrap();
    let (mut continued, mut pages, mut i) = (0, 0, 0);
    while i + 27 <= b.len() && &b[i..i + 4] == b"OggS" {
        pages += 1;
        continued += usize::from(b[i + 5] & 1);
        let n = usize::from(b[i + 26]);
        let body: usize = b[i + 27..i + 27 + n].iter().map(|&x| usize::from(x)).sum();
        i += 27 + n + body;
    }
    assert_eq!(i, b.len(), "{}", file.display());
    (continued, pages)
}

/// Ogg is read from its start unless its only stream is Opus (D57). Sought a second before the
/// time asked for, FFmpeg 9.1 moved the picture of Theora with Vorbis whose key frames are close
/// (by up to 22 frames) and the sound of Theora with Vorbis, of Vorbis and of FLAC whose pages
/// begin with the rest of a packet (by up to 941 ms): the packets read first after the seek have
/// no timestamps of their own. Opus works them out, also where its pages begin with the rest of a
/// packet, and is still sought. Clips from in points through the first three seconds and later,
/// with their sound on V1 (picture and sound read together) and on A2; their frames and samples
/// those of the source decoded from its start.
#[test]
fn ogg_is_read_from_its_start_unless_its_only_stream_is_opus() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    ogg_sound(dir);
    let files = [
        "theora.ogg",
        "vorbis.ogg",
        "flac.ogg",
        "opus.ogg",
        "opus_c.ogg",
    ];
    let files: Vec<&str> = files.into_iter().filter(|f| dir.join(f).exists()).collect();
    for file in ["vorbis.ogg", "flac.ogg", "opus_c.ogg"] {
        if files.contains(&file) {
            let (continued, pages) = continued_pages(&dir.join(file));
            assert!(
                2 * continued > pages,
                "{file}: {continued} of {pages} pages begin with the rest of a packet"
            );
        }
    }
    // 0.7 of a frame after these frames of the picture, which starts with the file: 0.31 to
    // 2.87 s, and later.
    let ns = [7, 29, 36, 41, 49, 55, 64, 71, 132, 227, 290];
    let ins: Vec<i64> = ns.iter().map(|n| n * FRAME + AFTER).collect();
    let theora = files.contains(&"theora.ogg").then(|| {
        let src = Decoded::of(&dir.join("theora.ogg"));
        assert_eq!(src.times[0], 0);
        src
    });
    let n = ins.len();
    let mut bad = Vec::new();
    let mut worst: f64 = 1.0;
    for file in files {
        let path = dir.join(file);
        let stem = format!("ogg_{}", file.replace('.', "_"));
        // Only Opus is sought, a second before the time asked for.
        let backend = engine(dir, &stem).backend().unwrap().clone();
        let size = std::fs::metadata(&path).unwrap().len();
        let cancel = CancelToken::new();
        let entries = cinecut_media::entry::scan(&backend, &path, "ogg", size, &cancel).unwrap();
        let at = cinecut_model::Time::from_millis(2_500);
        let read = cinecut_media::entry::seek(
            Some(&entries),
            &[cinecut_media::entry::Stream::Audio],
            at,
            at,
        );
        let args: Vec<String> = (read.args.iter())
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let want = match file {
            "opus.ogg" | "opus_c.ogg" => ["-ss", "1.500000"],
            _ => ["-ss", "0"],
        };
        assert_eq!(args, want, "{file}");
        let picture = file == "theora.ogg";
        let (start, _, _) = stream_starts(&path);
        let mut clips = format!("project(\"o\", fps=25, size=(320,180))\na = load(\"{file}\")\n");
        for (i, t) in ins.iter().enumerate() {
            clips += &format!("c{i} = a | trim({}, dur=1s)\n", secs(*t));
        }
        let v1 = |mute: &str| {
            let clips: Vec<String> = (0..n).map(|i| format!("c{i}{mute}")).collect();
            format!("timeline({})\n", clips.join(", "))
        };
        let mut a2 = match picture {
            true => v1(" | mute"),
            false => format!("timeline(gap({n}s))\n"),
        };
        for i in 0..n {
            a2 += &format!("music(c{i}, at={i}s, volume=0db)\n");
        }
        let mut films = vec![("A2", a2)];
        if picture {
            films.push(("V1", v1("")));
        }
        for (what, film) in films {
            let mut e = engine(dir, &format!("{stem}_{what}"));
            eval(&mut e, &format!("{clips}{film}"));
            let out = format!("{stem}_{what}.mp4");
            export(&mut e, &out, None);
            let mix = sound(&dir.join(&out), None, n * 48_000);
            for (i, t) in ins.iter().enumerate() {
                // 0.2 s from 20 ms into the clip, against the source from 50 ms earlier.
                let got = &mix[i * 48_000 + 960..i * 48_000 + 10_560];
                let at = (start + t + 20_000 - 50_000) as f64 / 1e6;
                let reference = sound(&path, Some(at), 9_600 + 4_800);
                let (l, c) = lag(got, &reference, 2_400);
                worst = worst.min(c);
                if l.abs() > 1 || c < 0.9 {
                    bad.push(format!(
                        "{file} on {what}, clip {i} from {}: sound {l} samples from where it belongs (correlation {c:.3})",
                        secs(*t)
                    ));
                }
            }
            if let Some(src) = theora.as_ref().filter(|_| what == "V1") {
                // Its picture, read with its sound: film frame k of clip i shows frame n + 1 + k.
                let got = grey_frames(&dir.join(&out));
                assert_eq!(got.len(), 25 * n, "{out}");
                compare(
                    &format!("{file} on V1"),
                    &got,
                    0,
                    |k| {
                        let j = (ns[k / 25] + 1) as usize + k % 25;
                        Some((src.codes[j], src.frames[j].clone()))
                    },
                    &mut bad,
                );
            }
        }
    }
    eprintln!("lowest correlation: {worst:.3}");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A copy of MPEG-TS `src` whose PES of PID `pid` have a time of their own only every `keep`-th
/// (FFmpeg's muxer gives each one; a PES needs one only every 0.7 s): the number of PES, and of
/// those cleared. The five bytes of a time cleared stay, read as stuffing of the PES header.
fn with_few_times(src: &Path, dst: &Path, pid: u16, keep: usize) -> (usize, usize) {
    let mut d = std::fs::read(src).unwrap();
    let (mut pes, mut cleared) = (0, 0);
    for i in (0..d.len() / 188).map(|k| k * 188) {
        assert_eq!(d[i], 0x47, "{}: sync at {i}", src.display());
        let (b1, b3) = (d[i + 1], d[i + 3]);
        if (u16::from(b1 & 0x1f) << 8 | u16::from(d[i + 2])) != pid || b1 & 0x40 == 0 {
            continue;
        }
        // After the adaptation field, a payload that begins a PES.
        let j = i
            + 4
            + if b3 & 0x20 != 0 {
                1 + usize::from(d[i + 4])
            } else {
                0
            };
        if b3 & 0x10 == 0 || d[j..j + 3] != [0, 0, 1] || d[j + 7] & 0x80 == 0 {
            continue;
        }
        if pes % keep != 0 {
            d[j + 7] &= 0x3f;
            cleared += 1;
        }
        pes += 1;
    }
    std::fs::write(dst, d).unwrap();
    (pes, cleared)
}

/// MPEG-TS whose sound PES have a time of their own only every fourth (D57, amended). Read from a
/// row whose first sound PES had none, FFmpeg gave its packets the time the seek found and moved
/// the sound where the next time came: up to 171 ms late. Rows whose sound begins without a time
/// serve the picture alone. Clips of a second from in points through the file: their sound on A2,
/// held (stretched, read by another reader) and on V1 with their picture (read together), at its
/// sample; their frames those of the source.
#[test]
fn sound_of_transport_streams_with_few_times_starts_at_its_sample() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    // A key frame every second, no B-frames: a row every second.
    let plain = dir.join("times.ts");
    let r = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", &picture(13)])
        .args([
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=d=13:c=pink:r=48000:a=0.25:seed=7",
        ])
        .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "16"])
        .args([
            "-pix_fmt", "yuv420p", "-g", "25", "-bf", "0", "-threads", "2",
        ])
        .args(["-c:a", "aac", "-t", "13"])
        .arg(&plain)
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let file = "few.ts";
    let path = dir.join(file);
    let (pes, cleared) = with_few_times(&plain, &path, 0x101, 4);
    assert!(4 * cleared >= 2 * pes && pes > 40, "{cleared} of {pes} PES");
    let backend = engine(dir, "few").backend().unwrap().clone();
    let size = std::fs::metadata(&path).unwrap().len();
    let entries =
        cinecut_media::entry::scan(&backend, &path, "mpegts", size, &CancelToken::new()).unwrap();
    let kept = entries.rows.iter().filter(|r| r.audio.is_some()).count();
    assert!(
        kept > 0 && kept + 4 <= entries.rows.len(),
        "{kept} of {} rows read sound",
        entries.rows.len()
    );
    let src = Decoded::of(&path);
    let (start, _, _) = stream_starts(&path);
    let ns = [14, 40, 66, 90, 115, 141, 167, 190, 216, 241, 266, 290];
    let n = ns.len();
    let ins: Vec<i64> = ns.iter().map(|k| src.in_point(*k)).collect();
    let mut clips = format!("project(\"t\", fps=25, size=(320,180))\na = load(\"{file}\")\n");
    for (i, t) in ins.iter().enumerate() {
        clips += &format!("c{i} = a | trim({}, dur=1s)\n", secs(*t));
    }
    let v1 = |hold: &str| {
        let clips: Vec<String> = (0..n).map(|i| format!("c{i}{hold}")).collect();
        format!("timeline({})\n", clips.join(", "))
    };
    let a2 = |hold: &str, step: usize| {
        let mut s = v1(&format!(" | mute{hold}"));
        for i in 0..n {
            s += &format!("music(c{i}{hold}, at={}ms, volume=0db)\n", i * step / 48);
        }
        s
    };
    let held = " | freeze(dur=0.4s)";
    let films = [
        ("A2", a2("", 48_000), 48_000),
        ("A2 held", a2(held, 67_200), 67_200),
        ("V1", v1(""), 48_000),
    ];
    let mut bad = Vec::new();
    let mut worst: f64 = 1.0;
    for (what, film, step) in films {
        let name = format!("few_ts_{}", what.replace(' ', "_"));
        let mut e = engine(dir, &name);
        eval(&mut e, &format!("{clips}{film}"));
        let out = format!("{name}.mp4");
        export(&mut e, &out, None);
        let mix = sound(&dir.join(&out), None, n * step);
        for (i, t) in ins.iter().enumerate() {
            // 50 ms from 20 ms into the clip, against the source from 50 ms earlier.
            let got = &mix[i * step + 960..i * step + 3_360];
            let at = (start + t + 20_000 - 50_000) as f64 / 1e6;
            let (l, c) = lag(got, &sound(&path, Some(at), 7_200), 2_400);
            worst = worst.min(c);
            if l.abs() > 1 || c < 0.9 {
                bad.push(format!(
                    "{file} {what}, clip {i} from {}: sound {l} samples from where it belongs (correlation {c:.3})",
                    secs(*t)
                ));
            }
        }
        if what == "V1" {
            // Read with its sound: film frame k of clip i shows frame n + 1 + k.
            let got = grey_frames(&dir.join(&out));
            assert_eq!(got.len(), 25 * n, "{out}");
            let want = |k: usize| {
                let j = (ns[k / 25] + 1) as usize + k % 25;
                Some((src.codes[j], src.frames[j].clone()))
            };
            compare(&format!("{file} on V1"), &got, 0, want, &mut bad);
        }
    }
    eprintln!("lowest correlation: {worst:.3}");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Mono samples at 48 kHz of a whole file's first sound stream, decoded from its beginning.
fn all_sound(file: &Path) -> Vec<f32> {
    sound(file, None, usize::MAX)
}

/// Two Ogg files joined (a chained Ogg, as `cat` and recordings of internet radio make them) are
/// refused when loaded, with what to do: FFmpeg reports part of the length or none and stops
/// reading at the join when told where to start. Made whole as the refusal says, the sound of
/// both is there, one after the other. Opus and FLAC, which every FFmpeg can write; and picture
/// with sound, which FFmpeg does not read past the join, where this FFmpeg has Theora.
#[test]
fn chained_ogg_is_refused_with_what_to_do() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = footage();
    let ffmpeg = |args: &[&str], out: &Path| {
        let r = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .arg(out)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    };
    // A film that loads `file`, by an engine of its own.
    let load = |file: &str| {
        let film = format!("project(\"c\", fps=25, size=(320,180))\na = load(\"{file}\")\n");
        let mut e = engine(dir, &file.replace('.', "_"));
        e.eval(&film, &EvalOpts::default(), &CancelToken::new())
    };
    let theora = ["-c:v", "libtheora", "-c:a", "libvorbis"];
    let kinds: [(&str, &[&str], bool); 3] = [
        ("opus", &["-c:a", "libopus"], false),
        ("flac", &["-c:a", "flac"], false),
        ("theora", &theora, true),
    ];
    for (kind, opts, picture) in kinds {
        let chain = format!("chain_{kind}.ogg");
        if !common::can_make(&chain, opts) {
            continue;
        }
        // Two parts of 4 s, the second of another noise, each with its own serial numbers.
        let mut parts = Vec::new();
        for (k, serial) in [(7, "11"), (8, "22")] {
            let part = dir.join(format!("chain_{kind}_{k}.ogg"));
            let mut args: Vec<String> = Vec::new();
            if picture {
                args.extend(["-f", "lavfi", "-i", "testsrc=s=320x180:r=25:d=4"].map(String::from));
            }
            args.extend(["-f".into(), "lavfi".into(), "-i".into()]);
            args.push(format!("anoisesrc=d=4:c=pink:r=48000:a=0.25:seed={k}"));
            args.extend(opts.iter().map(|o| o.to_string()));
            args.extend(["-fflags", "+bitexact", "-serial_offset", serial].map(String::from));
            ffmpeg(&args.iter().map(String::as_str).collect::<Vec<_>>(), &part);
            parts.push(part);
        }
        let bytes: Vec<u8> = parts
            .iter()
            .flat_map(|p| std::fs::read(p).unwrap())
            .collect();
        std::fs::write(dir.join(&chain), bytes).unwrap();
        let r = load(&chain);
        let what = match picture {
            false => "ffmpeg -i chained.ogg -vn -c:a flac whole.flac",
            true => "Split it into its parts",
        };
        assert!(
            !r.ok && r.text.contains("(a chained Ogg)") && r.text.contains(what),
            "{chain}: {}",
            r.text
        );
        // Its parts alone are not refused.
        let first = format!("chain_{kind}_7.ogg");
        let r = load(&first);
        assert!(r.ok, "{first}: {}", r.text);
        if picture {
            continue;
        }
        // Made whole as the refusal says: both parts, one after the other.
        let whole = dir.join(format!("whole_{kind}.flac"));
        let chained = dir.join(&chain).to_string_lossy().into_owned();
        ffmpeg(&["-i", &chained, "-vn", "-c:a", "flac"], &whole);
        let r = load(&format!("whole_{kind}.flac"));
        assert!(r.ok, "{}", r.text);
        let (got, a, b) = (
            all_sound(&whole),
            all_sound(&parts[0]),
            all_sound(&parts[1]),
        );
        assert_eq!(got.len(), a.len() + b.len(), "{kind}");
        for (at, part, from) in [(48_000, &a, 48_000), (a.len() + 48_000, &b, 48_000)] {
            let (l, c) = lag(
                &got[at..at + 9_600],
                &part[from - 2_400..from + 12_000],
                2_400,
            );
            assert!(
                l == 0 && c > 0.999,
                "{kind} at {at}: lag {l}, correlation {c:.4}"
            );
        }
    }
}

/// Footage of 42 s that FFmpeg reads from far before the time asked for: MPEG-PS with B-frames
/// and MPEG-TS with a single key frame (read from their start, or from that key frame); two
/// MPEG-TS joined whose clock jumps 100 s forward or goes 6 s back where they meet (read from
/// their start); Ogg whose picture starts after its sound (its picture read from its start); VP8
/// in IVF (a container never measured, read from its start); sound-only MPEG-TS and Wave64.
fn long_footage() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("cinecut-entries-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let picture = picture(42);
        let noise = "anoisesrc=d=42:c=pink:r=48000:a=0.25:seed=7";
        let x264 = [
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "16", "-pix_fmt", "yuv420p",
            "-threads", "2",
        ];
        let with = |a: &[&'static str], b: &[&'static str]| [a, b].concat();
        // The second half of a joined file: from 21 s on, its clock moved to `at`.
        let half = |at: &'static str| {
            let opts = ["-g", "50", "-c:a", "aac", "-output_ts_offset", at];
            with(&["-ss", "21", "-t", "21"], &with(&x264, &opts))
        };
        let m2v = [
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
        ];
        let theora = [
            "-c:v",
            "libtheora",
            "-q:v",
            "9",
            "-g",
            "48",
            "-c:a",
            "libvorbis",
        ];
        let vp8 = [
            "-map", "0:v", "-c:v", "libvpx", "-b:v", "1M", "-g", "50", "-threads", "2",
        ];
        let recipes: Vec<(&str, Vec<&str>)> = vec![
            (
                "ps.mpg",
                with(&m2v, &["-c:a", "mp2", "-t", "42", "-f", "mpeg"]),
            ),
            (
                "gop.ts",
                with(
                    &x264,
                    &[
                        "-g",
                        "2000",
                        "-keyint_min",
                        "2000",
                        "-sc_threshold",
                        "0",
                        "-c:a",
                        "aac",
                        "-t",
                        "42",
                    ],
                ),
            ),
            (
                "first.ts",
                with(&x264, &["-g", "50", "-c:a", "aac", "-t", "21"]),
            ),
            ("later.ts", half("120")),
            ("earlier.ts", half("15")),
            ("both.ogg", with(&theora, &["-t", "42"])),
            ("ivf.webm", with(&vp8, &["-t", "42", "-f", "ivf"])),
            (
                "sound.ts",
                vec!["-map", "1:a", "-c:a", "aac", "-t", "42", "-f", "mpegts"],
            ),
            (
                "w64.wav",
                vec!["-map", "1:a", "-c:a", "pcm_s16le", "-t", "42", "-f", "w64"],
            ),
        ];
        let recipes: Vec<_> = (recipes.into_iter())
            .filter(|(file, opts)| common::can_make(file, opts))
            .collect();
        for chunk in recipes.chunks(3) {
            std::thread::scope(|s| {
                for (file, opts) in chunk {
                    let (dir, picture) = (&dir, &picture);
                    s.spawn(move || {
                        let r = Command::new("ffmpeg")
                            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
                            .args(["-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", noise])
                            .args(opts)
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
        // The Ogg with its picture from 0.52 s on.
        if dir.join("both.ogg").exists() {
            let r = Command::new("ffmpeg")
                .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
                .args(["-itsoffset", "0.52", "-i"])
                .arg(dir.join("both.ogg"))
                .arg("-i")
                .arg(dir.join("both.ogg"))
                .args(["-map", "0:v", "-map", "1:a", "-c", "copy", "-copyts"])
                .arg(dir.join("late.ogg"))
                .output()
                .unwrap();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        }
        for (joined, second) in [("jump.ts", "later.ts"), ("back.ts", "earlier.ts")] {
            let bytes = [dir.join("first.ts"), dir.join(second)]
                .iter()
                .flat_map(|f| std::fs::read(f).unwrap())
                .collect::<Vec<u8>>();
            std::fs::write(dir.join(joined), bytes).unwrap();
        }
        dir
    })
}

/// A file of the long footage decoded from its beginning.
fn long_decoded(file: &str) -> Decoded {
    let path = long_footage().join(file);
    match file {
        "jump.ts" | "back.ts" => Decoded::run_on(&path),
        _ => Decoded::of(&path),
    }
}

/// Starting frames of the clips of a film of the long footage: from the start, past 10 s (the
/// first at 10.2 s), where the joined files meet (frame 525) and to the end (to 35 s in the one
/// whose clock goes back: what lies after is beyond the length its clock gives); in Ogg, 6 more
/// through its first three seconds.
fn long_starts(file: &str) -> Vec<i64> {
    let mut s = vec![0, 100, 255, 262, 270, 375, 518, 524, 530, 625];
    s.extend(if file == "back.ts" {
        [800, 860]
    } else {
        [925, 1040]
    });
    if file.ends_with(".ogg") {
        s.extend([13, 30, 41, 49, 55, 62]);
    }
    s
}

#[test]
fn long_footage_shows_its_frames_however_far_before_them_reading_starts() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = long_footage();
    let mut bad = Vec::new();
    let files = [
        "ps.mpg", "gop.ts", "jump.ts", "back.ts", "late.ogg", "ivf.webm",
    ];
    for file in files.into_iter().filter(|f| dir.join(f).exists()) {
        let src = long_decoded(file);
        let starts = long_starts(file);
        let stem = format!("long_{}", file.replace('.', "_"));
        let mut e = engine(dir, &stem);
        eval(&mut e, &film(file, &src, &starts));
        let want = |k: usize| {
            let j = shown(&starts, k);
            Some((src.codes[j], src.frames[j].clone()))
        };
        let out = format!("{stem}.mp4");
        export(&mut e, &out, None);
        let got = grey_frames(&dir.join(&out));
        assert_eq!(got.len(), 4 * starts.len(), "{out}");
        compare(file, &got, 0, want, &mut bad);
        if file == "ps.mpg" || file == "jump.ts" {
            // A range from within a clip, and the film in parts.
            let out = format!("{stem}_range.mp4");
            export(&mut e, &out, Some(("26f", "46f")));
            let got = grey_frames(&dir.join(&out));
            assert_eq!(got.len(), 20, "{out}");
            compare(&format!("{file} range"), &got, 26, want, &mut bad);
            e.set_render_input_limit(5);
            let out = format!("{stem}_parts.mp4");
            let r = export(&mut e, &out, None);
            assert!(r.data["parts"].as_u64().unwrap() >= 2, "{}", r.data);
            let got = grey_frames(&dir.join(&out));
            compare(&format!("{file} parts"), &got, 0, want, &mut bad);
        }
        // Frames watched one by one, and where the joined files meet in one pass.
        let late = match file {
            "back.ts" => [262, 530, 800, 890],
            _ => [262, 530, 925, 1045],
        };
        let what = format!("{file} one by one");
        sources(&mut e, "a", (&src, dir), &late, &what, &mut bad);
        if file == "jump.ts" || file == "back.ts" {
            let pass: Vec<i64> = (518..530).collect();
            let what = format!("{file} in one pass");
            sources(&mut e, "a", (&src, dir), &pass, &what, &mut bad);
        }
    }
    assert!(
        bad.is_empty(),
        "{} frames wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// Where a file's container, its first video and its first sound stream start (microseconds of
/// its clock).
fn stream_starts(file: &Path) -> (i64, Option<i64>, Option<i64>) {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries"])
        .args([
            "format=start_time:stream=codec_type,start_time",
            "-of",
            "compact",
        ])
        .arg(file)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let of = |prefix: &str| {
        (text.lines())
            .find(|l| l.starts_with(prefix))
            .and_then(|l| l.rsplit('=').next())
            .filter(|v| *v != "N/A")
            .map(micros)
    };
    (
        of("format").unwrap_or(0),
        of("stream|codec_type=video"),
        of("stream|codec_type=audio"),
    )
}

#[test]
fn sound_of_long_footage_starts_at_its_sample_however_far_before_it_reading_starts() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = long_footage();
    let mut bad = Vec::new();
    let mut worst: f64 = 1.0;
    let files = [
        "ps.mpg", "gop.ts", "jump.ts", "back.ts", "late.ogg", "sound.ts", "w64.wav",
    ];
    for file in files.into_iter().filter(|f| dir.join(f).exists()) {
        let run_on = file == "jump.ts" || file == "back.ts";
        let (start, video, audio) = stream_starts(&dir.join(file));
        if run_on {
            // FFmpeg counts the clock it makes run on from where the sound starts.
            assert_eq!(audio, Some(start), "{file}");
        }
        let picture = video.is_some();
        // In points 0.7 of a frame after frames, as in the films of pictures.
        let first = video.map_or(0, |v| v - start);
        let mut ns = match file {
            "back.ts" => vec![262, 625, 800],
            _ => vec![262, 625, 925],
        };
        if file.ends_with(".ogg") {
            // And through its first three seconds.
            ns.extend([13, 30, 41, 49, 55, 62]);
        }
        let n = ns.len();
        let ins: Vec<i64> = ns.iter().map(|n| first + n * FRAME + AFTER).collect();
        let mut clips = format!("project(\"s\", fps=25, size=(320,180))\na = load(\"{file}\")\n");
        for (i, t) in ins.iter().enumerate() {
            clips += &format!("c{i} = a | trim({}, dur=1s)\n", secs(*t));
        }
        // Clips of a second on V1 and on A2; and holding their last frame 0.4 s more, which
        // makes their sound stretched, read by another reader.
        let v1 = |hold: &str| {
            let clips: Vec<String> = (0..n).map(|i| format!("c{i}{hold}")).collect();
            format!("timeline({})\n", clips.join(", "))
        };
        let a2 = |hold: &str, step: usize| {
            let mut s = match picture {
                true => v1(&format!(" | mute{hold}")),
                false => format!("timeline(gap({}ms))\n", n * step / 48),
            };
            for i in 0..n {
                s += &format!("music(c{i}{hold}, at={}ms, volume=0db)\n", i * step / 48);
            }
            s
        };
        let held = " | freeze(dur=0.4s)";
        let mut films = vec![
            ("A2", a2("", 48_000), 48_000),
            ("A2 held", a2(held, 67_200), 67_200),
        ];
        if picture {
            films.push(("V1", v1(""), 48_000));
            films.push(("V1 held", v1(held), 67_200));
        }
        let stem = format!("long_sound_{}", file.replace('.', "_"));
        let mut check = |what: &str, out: &Path, step: usize| {
            let mix = sound(out, None, n * step);
            for (i, t) in ins.iter().enumerate() {
                // 50 ms from 20 ms into the clip, against the source from 50 ms earlier.
                let got = &mix[i * step + 960..i * step + 3_360];
                let at = t + 20_000 - 50_000;
                let reference = match run_on {
                    true => sound_of(&dir.join(file), Some(at as f64 / 1e6), true, 7_200),
                    false => sound(&dir.join(file), Some((start + at) as f64 / 1e6), 7_200),
                };
                let (l, c) = lag(got, &reference, 2_400);
                worst = worst.min(c);
                if l.abs() > 1 || c < 0.9 {
                    bad.push(format!(
                        "{file} {what}, clip {i}: sound {l} samples from where it belongs (correlation {c:.3})"
                    ));
                }
            }
        };
        for (what, film, step) in films {
            let name = format!("{stem}_{}", what.replace(' ', "_"));
            let mut e = engine(dir, &name);
            eval(&mut e, &format!("{clips}{film}"));
            let out = format!("{name}.mp4");
            export(&mut e, &out, None);
            check(what, &dir.join(&out), step);
            if file == "jump.ts" && what == "V1" {
                // A preview hears the clips from the source's proxy.
                let r = e.inspect(
                    &InspectReq {
                        q: Some("proxy".into()),
                        id: Some("a".into()),
                        ..Default::default()
                    },
                    &CancelToken::new(),
                );
                assert!(r.ok, "{}", r.text);
                let out = format!("{name}_preview.mp4");
                let r = e.export(
                    &ExportReq {
                        kind: Some("preview".into()),
                        out: Some(out.clone()),
                        ..Default::default()
                    },
                    &CancelToken::new(),
                );
                assert!(r.ok && r.text.contains("proxies"), "{}", r.text);
                check("V1 preview", &dir.join(&out), step);
            }
        }
    }
    eprintln!("lowest correlation: {worst:.3}");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Shots found by analysis lie where their frames are in source time, in containers that do
/// not start at 0: an MPEG-TS whose picture starts after its sound, an MPEG-PS and an MP4 that
/// starts at 2.5 s (all were analysed as if they started twice as late).
#[test]
fn shots_of_footage_that_starts_late_are_where_their_frames_are() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("cinecut-entries-shots-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    // Red 3 s, blue 2 s, green 3 s: cuts at frames 75 and 125.
    let shots = "color=red:s=320x180:r=25:d=3[a];color=blue:s=320x180:r=25:d=2[b];color=green:s=320x180:r=25:d=3[c];[a][b][c]concat=n=3:v=1:a=0";
    let x264 = [
        "-c:v", "libx264", "-g", "25", "-threads", "2", "-c:a", "aac",
    ];
    let m2v = ["-c:v", "mpeg2video", "-q:v", "2", "-g", "15", "-c:a", "mp2"];
    let files: [(&str, &[&str]); 3] = [
        ("cuts.ts", &x264),
        ("cuts.mpg", &m2v),
        (
            "late.mp4",
            &[&x264[..], &["-output_ts_offset", "2.5"]].concat(),
        ),
    ];
    let mut bad = Vec::new();
    for (file, opts) in files {
        let r = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
            .args([
                "-f",
                "lavfi",
                "-i",
                shots,
                "-f",
                "lavfi",
                "-i",
                "sine=d=8:r=48000",
            ])
            .args(opts)
            .arg("-shortest")
            .arg(dir.join(file))
            .output()
            .unwrap();
        assert!(
            r.status.success(),
            "{file}: {}",
            String::from_utf8_lossy(&r.stderr)
        );
        // Where frames 75 and 125 are, from the file decoded from its beginning.
        let out = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .args([
                "format=start_time:frame=best_effort_timestamp_time",
                "-of",
                "compact",
            ])
            .arg(dir.join(file))
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        // (The last frame of MPEG-2 in MPEG-PS comes without a time.)
        let value = |line: &str, key: &str| {
            Some(field(line, key))
                .filter(|v| v != "N/A")
                .map(|v| micros(&v))
        };
        let times: Vec<Option<i64>> = (text.lines().filter(|l| l.starts_with("frame")))
            .map(|l| value(l, "best_effort_timestamp_time"))
            .collect();
        let format = text.lines().find(|l| l.starts_with("format")).unwrap();
        let start = value(format, "start_time").unwrap();
        let want: Vec<i64> = [75, 125]
            .iter()
            .map(|&j| times[j].unwrap() - start)
            .collect();

        let mut e = engine(&dir, &file.replace('.', "_"));
        eval(
            &mut e,
            &format!("project(\"s\", fps=25, size=(320,180))\ncuts = load(\"{file}\")"),
        );
        let r = e.inspect(
            &InspectReq {
                q: Some("asset".into()),
                id: Some("cuts".into()),
                analyze: true,
                ..Default::default()
            },
            &CancelToken::new(),
        );
        assert!(r.ok, "{file}: {}", r.text);
        // "  #2 00:03.021-00:05.021 rep ...": the starts of the second and third shots.
        let got: Vec<i64> = (r.text.lines())
            .filter_map(|l| l.trim().strip_prefix('#'))
            .filter_map(|l| l.split_whitespace().nth(1)?.split_once('-'))
            .map(|(s, _)| {
                let (m, s) = s.split_once(':').unwrap();
                m.parse::<i64>().unwrap() * 60_000_000 + micros(s)
            })
            .skip(1)
            .collect();
        // To the millisecond the listing shows.
        let shown: Vec<i64> = want.iter().map(|t| (t + 500) / 1000 * 1000).collect();
        if got != shown {
            bad.push(format!(
                "{file}: shots start at {got:?} µs, frames 75 and 125 are at {want:?}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
