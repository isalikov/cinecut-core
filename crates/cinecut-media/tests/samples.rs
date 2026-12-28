//! The sound of a render in parts is the sound of the render in one piece, sample for sample
//! (P13.2, D60), through real FFmpeg: random films and random cuts with a fixed seed, at 29.97,
//! 59.94 and 30 fps at 48 kHz and at 24 and 23.976 fps at 44.1 kHz. Their clips are footage at
//! the film's rate (each part seeks to its first frame), at another rate and at a variable one,
//! sped up, with fades, dissolves and gaps; beds on A2 and A3 with fades and keys; an overlay
//! heard with its footage. Sources whose sound is PCM or FLAC at the film's sample rate give the
//! same samples; AAC and sound at another rate are compared by the level of the difference.
//! Stretched sound (held frames) is compared in real renders, joined and encoded once.
//!
//! Before the change, a part counted its samples from its own start: the joined sound had a
//! sample more or less per seam, and a part starting inside a clip sought to its first frame
//! read the sound up to a sample off.

use cinecut_media::render::{self, Profile};
use cinecut_media::{Backend, CancelToken};
use cinecut_model::pace::Freeze;
use cinecut_model::plan::{RenderPlan, Seek, plan};
use cinecut_model::project::{Key, Track, TrackKind, TransitionKind};
use cinecut_model::time::Speed;
use cinecut_model::{Asset, Clip, Item, Project, Rate, Time};
use std::path::{Path, PathBuf};
use std::process::Command;

fn backend() -> Option<Backend> {
    match Backend::detect() {
        Ok(b) => Some(b),
        Err(e) if std::env::var_os("CINECUT_REQUIRE_FFMPEG").is_some() => {
            panic!("CINECUT_REQUIRE_FFMPEG is set but FFmpeg is not usable: {e}")
        }
        Err(e) => {
            eprintln!("SKIPPED: {e} (set CINECUT_REQUIRE_FFMPEG=1 to fail instead)");
            None
        }
    }
}

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .expect("ffmpeg runs");
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// splitmix64: random numbers that are the same on every machine.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `lo..hi`.
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo) as u64) as i64
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// A fresh, empty work folder.
fn fresh(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cinecut-samples-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a work folder");
    dir.canonicalize().expect("canonical")
}

/// Footage of 14 s in `dir` for films at `fps` (`num/den`) and `sr`: white noise in every sound,
/// so that a sample off shows (below 1 kHz at another sample rate). `pcm.mov` and `flac.mp4` at
/// the film's rate and sample rate, `aac.mp4` at its rate with AAC, `pcm44.mov` at its rate with
/// sound at 44.1 kHz, `other.mov` at 25 fps (30 for a film at 25), `vfr.mov` at a variable rate;
/// beds `bed.wav` and `bed.flac` at `sr`, `bed44.wav` at 44.1 kHz.
fn footage(dir: &Path, fps: &str, sr: u32) {
    // Sound at another sample rate than the film's is resampled from where a part's seek lands
    // in it, a fraction of a sample from where the whole's does: noise below 1 kHz, which that
    // fraction changes little (white noise it would change by -10 dB).
    let noise = |seed: u32, rate: u32| {
        let low = if rate == sr {
            ""
        } else {
            ",lowpass=f=1000:p=2"
        };
        format!("anoisesrc=r={rate}:a=0.5:c=white:seed={seed}:d=14{low}")
    };
    let picture = |rate: &str| format!("testsrc=s=64x36:r={rate}:d=14");
    let file = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let x264 = ["-c:v", "libx264", "-preset", "ultrafast", "-g", "15"];
    let other = if fps == "25" { "30" } else { "25" };
    for (name, rate, seed, codec, sr) in [
        ("pcm.mov", fps, 1, "pcm_s16le", sr),
        ("flac.mp4", fps, 2, "flac", sr),
        ("aac.mp4", fps, 3, "aac", sr),
        ("pcm44.mov", fps, 9, "pcm_s16le", 44_100),
        ("other.mov", other, 4, "pcm_s16le", sr),
    ] {
        let (v, a, out) = (picture(rate), noise(seed, sr), file(name));
        let mut args = vec!["-f", "lavfi", "-i", &v, "-f", "lavfi", "-i", &a];
        args.extend(["-map", "0:v", "-map", "1:a", "-ac", "2"]);
        args.extend(x264);
        args.extend(["-c:a", codec, "-strict", "experimental"]);
        if codec == "aac" {
            // Or the encoder of FFmpeg 6 to 8 leaves noise to the decoder (PNS), which makes
            // other noise of the same level after every seek (-13 dB of difference).
            args.extend(["-aac_pns", "0"]);
        }
        args.push(&out);
        ffmpeg(&args);
    }
    let (v, a, out) = (
        format!("{},select='not(between(n,40,70))'", picture(fps)),
        noise(5, sr),
        file("vfr.mov"),
    );
    let mut args = vec!["-f", "lavfi", "-i", &v, "-f", "lavfi", "-i", &a];
    args.extend(["-map", "0:v", "-map", "1:a", "-ac", "2", "-fps_mode", "vfr"]);
    args.extend(x264);
    args.extend(["-c:a", "pcm_s16le", &out]);
    ffmpeg(&args);
    for (name, seed, rate, codec) in [
        ("bed.wav", 6, sr, "pcm_s16le"),
        ("bed.flac", 7, sr, "flac"),
        ("bed44.wav", 8, 44_100, "pcm_s16le"),
    ] {
        let (a, out) = (noise(seed, rate), file(name));
        ffmpeg(&["-f", "lavfi", "-i", &a, "-ac", "2", "-c:a", codec, &out]);
    }
}

fn asset(b: &Backend, dir: &Path, name: &str) -> Asset {
    let path = dir.join(name);
    Asset {
        id: name.into(),
        path: path.to_string_lossy().into_owned(),
        fingerprint: cinecut_media::probe::fingerprint(&path).expect("fingerprint"),
        media: cinecut_media::probe::probe(b, &path, &CancelToken::new()).expect("probe"),
        drawing: None,
        picture: None,
    }
}

/// Which sources a film's clips use: `exact` ones only (PCM and FLAC at the film's sample
/// rate), or AAC and sound at another sample rate too.
#[derive(Clone, Copy, PartialEq)]
enum Sources {
    Exact,
    Others,
}

/// An in point: on a frame of the film or anywhere (whole milliseconds or not), from under half
/// a second (read from the file's start) to later.
fn in_point(r: &mut Rng, fps: Rate) -> Time {
    match r.range(0, 4) {
        0 => fps.frames_to_time(r.range(0, 15)),
        1 => fps.frames_to_time(r.range(15, 200)),
        2 => Time::from_millis(r.range(0, 7000)),
        _ => Time(r.range(0, 7 * 705_600_000)),
    }
}

/// A random film of about 3 to 6 s at `fps` and `sr` from the footage in `dir`; with `held`,
/// some clips hold a frame (stretched sound, which only a real render makes).
fn film(
    r: &mut Rng,
    b: &Backend,
    dir: &Path,
    fps: Rate,
    sr: u32,
    s: Sources,
    held: bool,
) -> Project {
    let mut p = Project::new("samples");
    p.settings.fps = fps;
    p.settings.sample_rate = sr;
    p.settings.width = 64;
    p.settings.height = 36;
    let names: &[&str] = match s {
        Sources::Exact => &[
            "pcm.mov",
            "flac.mp4",
            "other.mov",
            "vfr.mov",
            "bed.wav",
            "bed.flac",
        ],
        Sources::Others => &["aac.mp4", "pcm44.mov", "pcm.mov", "bed44.wav", "bed.flac"],
    };
    for name in names {
        p.assets.insert(name.to_string(), asset(b, dir, name));
    }
    let v1: Vec<&str> = match s {
        Sources::Exact => vec![
            "pcm.mov",
            "flac.mp4",
            "pcm.mov",
            "flac.mp4",
            "other.mov",
            "vfr.mov",
        ],
        Sources::Others => vec!["aac.mp4", "pcm44.mov", "pcm44.mov", "pcm.mov"],
    };
    let (a2, a3) = match s {
        Sources::Exact => ("bed.wav", "bed.flac"),
        Sources::Others => ("bed44.wav", "bed.flac"),
    };
    let frame = |n: i64| fps.frames_to_time(n);
    let mut items = Vec::new();
    let mut last = 0;
    for i in 0..r.range(4, 8) {
        let id = format!("c{i}");
        let source = v1[r.range(0, v1.len() as i64) as usize];
        let src_in = in_point(r, fps);
        let len = r.range(3, 40);
        let mut c = Clip::new(&id, source, src_in, src_in.saturating_add(frame(len)));
        if r.chance(12) {
            c.speed = Speed::new(3, 2).expect("a speed");
        } else if held && r.chance(30) {
            c.freezes = vec![Freeze {
                at: Some(src_in.saturating_add(frame(r.range(0, len)))),
                dur: frame(r.range(1, 12)),
            }];
        }
        let shown = c.frames(fps);
        if r.chance(40) {
            c.fade_in = frame(r.range(1, shown / 2 + 1));
        }
        if r.chance(40) {
            c.fade_out = frame(r.range(1, shown / 2 + 1));
        }
        if r.chance(30) {
            c.gain_db = -4.5;
        }
        p.clips.insert(id.clone(), c);
        let d = last.min(shown) / 3;
        if i > 0 && d >= 1 && r.chance(40) {
            items.push(Item::Transition {
                kind: TransitionKind::Dissolve,
                duration: frame(r.range(1, d + 1)),
                effect: None,
            });
        } else if i > 0 && r.chance(15) {
            items.push(Item::Gap {
                duration: frame(r.range(1, 10)),
            });
        }
        items.push(Item::Clip { clip: id });
        last = shown;
    }
    p.main_track_mut().items = items;
    let ms = Time::from_millis;
    for (track, source) in [("A2", a2), ("A3", a3)] {
        let mut at = ms(r.range(0, 900));
        let mut placed = Vec::new();
        for j in 0..r.range(1, 3) {
            let id = format!("{track}-{j}");
            let src_in = in_point(r, fps);
            let len = ms(r.range(300, 2500));
            let mut c = Clip::new(&id, source, src_in, src_in.saturating_add(len));
            if r.chance(60) {
                c.fade_in = ms(r.range(1, 150));
                c.fade_out = ms(r.range(1, 150));
            }
            if r.chance(40) {
                // As ducking makes them: keys at times of the item.
                c.keys.volume = vec![Key::new(ms(80), -1.0), Key::new(ms(280), -12.0)];
            }
            let mut extra = Time::ZERO;
            if held && r.chance(30) {
                extra = frame(r.range(1, 8));
                c.freezes = vec![Freeze {
                    at: Some(src_in.saturating_add(ms(120))),
                    dur: extra,
                }];
            }
            p.clips.insert(id.clone(), c);
            placed.push(Item::Placed { clip: id, at });
            let next = len.saturating_add(extra).saturating_add(frame(1));
            at = at.saturating_add(next).saturating_add(ms(r.range(0, 500)));
        }
        p.timeline.tracks.push(Track {
            id: track.into(),
            kind: TrackKind::Audio,
            items: placed,
        });
    }
    let src_in = in_point(r, fps);
    let mut o = Clip::new(
        "o",
        v1[0],
        src_in,
        src_in.saturating_add(frame(r.range(5, 40))),
    );
    o.fade_in = frame(3);
    p.clips.insert("o".into(), o);
    p.overlay_track_mut("V2").items.push(Item::Placed {
        clip: "o".into(),
        at: frame(r.range(0, 30)),
    });
    p
}

/// Random cuts of `frames`: parts of a frame or two to most of the film.
fn cuts(r: &mut Rng, frames: i64) -> Vec<(i64, i64)> {
    let mut at: Vec<i64> = (0..r.range(2, 6)).map(|_| r.range(1, frames)).collect();
    if r.chance(40) {
        at.extend([1, 2]);
    }
    at.extend([0, frames]);
    at.sort_unstable();
    at.dedup();
    at.windows(2).map(|w| (w[0], w[1])).collect()
}

/// Interleaved f32 samples.
fn floats(bytes: &[u8]) -> Vec<f32> {
    let (whole, _) = bytes.as_chunks::<4>();
    whole.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// The sound mix of `plan` (before the master stage), stereo, as the renderer makes it.
fn mix(b: &Backend, plan: &RenderPlan) -> Vec<f32> {
    let args = render::compile_mix(plan).expect("a sound run");
    let out = Command::new(&b.ffmpeg)
        .args(&args)
        .output()
        .expect("ffmpeg runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    floats(&out.stdout)
}

/// The decoded sound of a file, stereo f32.
fn decoded(file: &Path) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-map", "0:a:0", "-f", "f32le", "-ac", "2", "pipe:1"])
        .output()
        .expect("ffmpeg runs");
    assert!(out.status.success());
    floats(&out.stdout)
}

/// How the sound of parts differs from the whole's: samples (per channel) more or fewer, the
/// first stereo sample that differs (silence may be -0 in one and 0 in the other), and the
/// largest difference in dB below full scale.
fn compare(whole: &[f32], joined: &[f32]) -> (i64, Option<usize>, f64) {
    let extra = (joined.len() as i64 - whole.len() as i64) / 2;
    let first = (whole.iter().zip(joined))
        .position(|(a, b)| a != b)
        .map(|i| i / 2);
    let peak = (whole.iter().zip(joined))
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    (extra, first, 20.0 * f64::from(peak.max(1e-12)).log10())
}

/// The planned first sample of every part.
fn seams(parts: &[RenderPlan]) -> Vec<i64> {
    parts
        .iter()
        .scan(0, |at, p| {
            let first = *at;
            *at += p.total_samples;
            Some(first)
        })
        .collect()
}

/// How many segments of `parts` start inside a clip read from its first frame on.
fn sought(parts: &[RenderPlan]) -> usize {
    (parts.iter().flat_map(|p| &p.segments))
        .filter(|s| s.seek == Seek::Frame && s.clip_frame > 0)
        .count()
}

/// Films at `fps` and `sr`, each cut at random several times: the sound of every part, joined, is
/// the whole's, sample for sample, or within `level` dB below full scale of it.
fn parts_sound_as_the_whole(tag: &str, (num, den): (u32, u32), sr: u32, s: Sources, level: f64) {
    let Some(b) = backend() else { return };
    let dir = fresh(tag);
    let fps = Rate::new(num, den).expect("a rate");
    let rate = if den == 1 {
        num.to_string()
    } else {
        format!("{num}/{den}")
    };
    footage(&dir, &rate, sr);
    let mut r = Rng(0x5EED_0013_0002 ^ u64::from(num) ^ (u64::from(sr) << 20));
    let (mut sets, mut seeks) = (0, 0);
    for n in 0..3 {
        let p = film(&mut r, &b, &dir, fps, sr, s, false);
        let whole = plan(&p, None).expect("a plan");
        let heard = mix(&b, &whole);
        assert_eq!(
            heard.len() as i64,
            2 * whole.total_samples,
            "{tag}: the whole"
        );
        for k in 0..4 {
            let frames = whole.total_frames;
            let cuts = match (n, k) {
                // A part at each of the first 24 frames: a seam on every frame, inside clips
                // read from their first frame too.
                (0, 3) => {
                    let m = frames.min(25) - 1;
                    (0..m).map(|k| (k, k + 1)).chain([(m, frames)]).collect()
                }
                (_, 3) => continue,
                _ => cuts(&mut r, frames),
            };
            let parts: Vec<RenderPlan> = (cuts.iter())
                .map(|&c| plan(&p, Some(c)).expect("a part"))
                .collect();
            let joined: Vec<f32> = parts.iter().flat_map(|part| mix(&b, part)).collect();
            let (extra, first, db) = compare(&heard, &joined);
            let at = |i: Option<usize>| {
                i.map(|i| {
                    let k = seams(&parts)
                        .iter()
                        .rposition(|&s| s as usize <= i)
                        .unwrap_or(0);
                    format!("sample {i}, in part {:?}", cuts[k])
                })
            };
            assert_eq!(
                extra, 0,
                "{tag}: parts {cuts:?} have {extra} samples more than the whole"
            );
            match s {
                Sources::Exact => assert!(
                    first.is_none(),
                    "{tag}: parts {cuts:?} differ from the whole from {:?} on, by up to {db:.1} dB",
                    at(first)
                ),
                Sources::Others => assert!(
                    db < level,
                    "{tag}: parts {cuts:?} differ from the whole by {db:.1} dB, from {:?} on",
                    at(first)
                ),
            }
            seeks += sought(&parts);
            sets += 1;
        }
    }
    assert!(
        sets == 10 && seeks >= 10,
        "{tag}: {sets} sets of cuts, {seeks} parts sought into a clip"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parts_sound_as_the_whole_at_29_97() {
    parts_sound_as_the_whole("2997", (30000, 1001), 48_000, Sources::Exact, 0.0);
}

#[test]
fn parts_sound_as_the_whole_at_59_94() {
    parts_sound_as_the_whole("5994", (60000, 1001), 48_000, Sources::Exact, 0.0);
}

#[test]
fn parts_sound_as_the_whole_at_24_and_44_1_khz() {
    parts_sound_as_the_whole("24", (24, 1), 44_100, Sources::Exact, 0.0);
}

#[test]
fn parts_sound_as_the_whole_at_23_976_and_44_1_khz() {
    parts_sound_as_the_whole("23976", (24000, 1001), 44_100, Sources::Exact, 0.0);
}

#[test]
fn parts_sound_as_the_whole_at_30() {
    parts_sound_as_the_whole("30", (30, 1), 48_000, Sources::Exact, 0.0);
}

#[test]
fn parts_of_aac_and_other_rates_sound_nearly_as_the_whole() {
    parts_sound_as_the_whole("aac", (30000, 1001), 48_000, Sources::Others, -30.0);
}

/// Real renders, joined and encoded once: the sound of a film in parts, stretched sound included,
/// decodes to the same samples as the film rendered in one piece.
#[test]
fn renders_in_parts_have_the_sound_of_the_whole() {
    let Some(b) = backend() else { return };
    for (tag, (num, den), sr) in [("r2997", (30000, 1001), 48_000), ("r24", (24, 1), 44_100)] {
        let dir = fresh(tag);
        let fps = Rate::new(num, den).expect("a rate");
        let rate = if den == 1 {
            num.to_string()
        } else {
            format!("{num}/{den}")
        };
        footage(&dir, &rate, sr);
        let mut r = Rng(0x5EED_0013_0002 ^ u64::from(sr));
        let p = film(&mut r, &b, &dir, fps, sr, Sources::Exact, true);
        let whole = plan(&p, None).expect("a plan");
        let render = |parts: &[RenderPlan], name: &str| {
            let out = dir.join(name);
            let rep = render::render_parts(
                &b,
                &whole,
                parts,
                Profile::Final,
                &out,
                None,
                &CancelToken::new(),
            )
            .unwrap_or_else(|e| panic!("{tag}: {e}"));
            assert!(rep.ok(), "{tag}: {:?}", rep.problems);
            decoded(&out)
        };
        let one = render(std::slice::from_ref(&whole), "whole.mp4");
        let cuts = cuts(&mut r, whole.total_frames);
        let parts: Vec<RenderPlan> = (cuts.iter())
            .map(|&c| plan(&p, Some(c)).expect("a part"))
            .collect();
        assert!(
            parts
                .iter()
                .any(|p| p.segments.iter().any(|s| s.pace.is_some()))
                || parts
                    .iter()
                    .any(|p| p.audio_layers.iter().any(|l| l.pace.is_some())),
            "{tag}: a part plays stretched sound"
        );
        let joined = render(&parts, "parts.mp4");
        let (extra, first, db) = compare(&one, &joined);
        assert_eq!(
            (extra, first),
            (0, None),
            "{tag}: parts {cuts:?} differ from the whole by up to {db:.1} dB"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
