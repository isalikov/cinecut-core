//! A render in parts is one film, through real FFmpeg: the joined file shows every frame at its
//! planned time, its last frame lasts a frame and the picture the planned length, and it plays
//! the parts' sound without a slip, whatever lengths the parts' own files state (P12.5c).
//!
//! - The film that failed its verification at 30.01 fps: a part of 20 frames at 30 fps said
//!   666 ms in its MP4 edit list instead of 666.67, and the next part started 0.65 ms early.
//!   Joined again from the part cache, it is the same file.
//! - A sweep over cut points and rates (24, 25, 29.97, 30, 59.94 and 60 fps): parts of 1 to 50
//!   frames, with and without B-frames, some ending on a part of a frame.
//! - Forty parts of a frame of silence: a WAV's length reached the join rounded to a
//!   microsecond, and after about thirty parts the sound slipped by a sample.

use cinecut_media::render::{self, PartCache, Profile};
use cinecut_media::{Backend, CancelToken};
use cinecut_model::Project;
use cinecut_model::plan::{RenderPlan, plan};
use cinecut_model::project::{Asset, Clip, Item, Transform};
use cinecut_model::time::{Rate, Speed, Time};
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

fn ms(n: i64) -> Time {
    Time::from_millis(n)
}

/// A fresh, empty work folder with a folder `out`.
fn fresh(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cinecut-joins-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).expect("a work folder");
    dir.canonicalize().expect("canonical")
}

/// A fresh folder with the footage of `painted.rs`: `hd.mp4` (320x180, 30 fps, 3 s, the source
/// frame number as blocks, BT.709), `pal.mp4` (640x480, 25 fps, 3 s, a test pattern) and
/// `vfr.mp4` (320x180, a test pattern at 30 fps with 0.7 s left out: a variable rate).
fn workdir(tag: &str) -> PathBuf {
    let dir = fresh(tag);
    let code = "color=c=red:s=320x180:r=30:d=3,format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*8/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))',setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";
    let x264 = [
        "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
    ];
    let file = |name: &str| dir.join(name).to_string_lossy().into_owned();
    for (source, name) in [
        (code, "hd.mp4"),
        ("testsrc=s=640x480:r=25:d=3", "pal.mp4"),
        (
            "testsrc=s=320x180:r=30:d=3,select='not(between(n,20,40))'",
            "vfr.mp4",
        ),
    ] {
        let mut args = vec!["-f", "lavfi", "-i", source];
        if name == "vfr.mp4" {
            args.extend(["-fps_mode", "vfr"]);
        }
        args.extend(x264);
        let out = file(name);
        args.push(&out);
        ffmpeg(&args);
    }
    dir
}

fn footage(b: &Backend, id: &str, path: &Path) -> Asset {
    Asset {
        id: id.into(),
        path: path.to_string_lossy().into_owned(),
        fingerprint: cinecut_media::probe::fingerprint(path).expect("fingerprint"),
        media: cinecut_media::probe::probe(b, path, &CancelToken::new()).expect("probe"),
        drawing: None,
        picture: None,
    }
}

/// The film of P12.5c at `fps` (2 s): V1 25 fps footage 0-1000 ms, then footage of a variable
/// rate 300-1300 ms; V2 BT.709 footage at 1.5x from 300 ms, fading in and out over 200 ms,
/// smaller. No effects.
fn film(b: &Backend, dir: &Path, fps: Rate) -> Project {
    let mut p = Project::new("joins");
    p.settings.width = 320;
    p.settings.height = 180;
    p.settings.fps = fps;
    for id in ["hd", "pal", "vfr"] {
        let asset = footage(b, id, &dir.join(format!("{id}.mp4")));
        p.assets.insert(id.into(), asset);
    }
    let mut o = Clip::new("o", "hd", ms(0), ms(1800));
    o.speed = Speed::new(3, 2).expect("a speed");
    o.fade_in = ms(200);
    o.fade_out = ms(200);
    o.transform = Some(Transform {
        scale: 0.5,
        x: 0.7,
        y: 0.6,
        ..Transform::default()
    });
    for c in [
        Clip::new("v", "pal", ms(0), ms(1000)),
        Clip::new("w", "vfr", ms(300), ms(1300)),
        o,
    ] {
        p.clips.insert(c.id.clone(), c);
    }
    p.main_track_mut().items = vec![
        Item::Clip { clip: "v".into() },
        Item::Clip { clip: "w".into() },
    ];
    p.overlay_track_mut("V2").items.push(Item::Placed {
        clip: "o".into(),
        at: ms(300),
    });
    p
}

/// A stream of a file as FFmpeg reads it.
struct Stream {
    /// Its time base, `(num, den)`.
    tb: (i64, i64),
    /// Its length in ticks of the time base, cut to its edit list.
    length: i64,
    /// The presentation time and the duration of each packet, in presentation order.
    packets: Vec<(i64, i64)>,
}

/// `stream` (`v:0`, `a:0`) of `file`.
fn stream(file: &Path, stream: &str) -> Stream {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", stream])
        .args([
            "-show_entries",
            "stream=time_base,duration_ts:packet=pts,duration",
            "-of",
            "json",
        ])
        .arg(file)
        .output()
        .expect("ffprobe");
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let s = &v["streams"][0];
    let tb = s["time_base"].as_str().expect("a time base");
    let (n, d) = tb.split_once('/').expect("n/d");
    let mut packets: Vec<(i64, i64)> = (v["packets"].as_array().expect("packets").iter())
        .map(|p| {
            let field = |k: &str| p[k].as_i64().unwrap_or_else(|| panic!("a packet {k}"));
            (field("pts"), field("duration"))
        })
        .collect();
    packets.sort_unstable();
    Stream {
        tb: (n.parse().expect("n"), d.parse().expect("d")),
        length: s["duration_ts"].as_i64().expect("a length"),
        packets,
    }
}

/// Renders `p` in the parts `cuts` (with `cache`, if any) and checks the joined file: it
/// verifies (frame count, rate, length), frame k starts exactly k frames after the first, the
/// last frame lasts a frame and the picture, as its edit list states it, its planned length,
/// and every packet of sound starts where the one before ends.
fn joins_exactly(
    b: &Backend,
    p: &Project,
    cuts: &[(i64, i64)],
    out: &Path,
    cache: Option<&PartCache>,
) -> render::RenderReport {
    let whole = plan(p, None).expect("a plan");
    let fps = whole.fps;
    let plans: Vec<RenderPlan> = cuts
        .iter()
        .map(|&c| plan(p, Some(c)).expect("a part"))
        .collect();
    let r = render::render_parts(
        b,
        &whole,
        &plans,
        Profile::Final,
        out,
        cache,
        &CancelToken::new(),
    )
    .unwrap_or_else(|e| panic!("{fps} fps, parts {cuts:?}: {e}"));
    assert!(r.ok(), "{fps} fps, parts {cuts:?}: {:?}", r.problems);
    let n = whole.total_frames;
    assert_eq!(r.frames, Some(n as u64), "{cuts:?}");
    let picture = stream(out, "v:0");
    let (tn, td) = picture.tb;
    // Whether `t` ticks of the time base are `k` frames: t * tn / td == k * den / num seconds.
    let frames = |t: i64, k: i64| {
        i128::from(t) * i128::from(tn) * i128::from(fps.num)
            == i128::from(k) * i128::from(fps.den) * i128::from(td)
    };
    let pts = &picture.packets;
    assert_eq!(pts.len() as i64, n, "{cuts:?}");
    let t0 = pts[0].0;
    for (k, &(t, _)) in pts.iter().enumerate() {
        assert!(
            frames(t - t0, k as i64),
            "{fps} fps, parts {cuts:?}: frame {k} at {t} of {tn}/{td}"
        );
    }
    let (last, lasts) = pts[pts.len() - 1];
    assert!(
        frames(last + lasts - t0, n) && frames(picture.length, n),
        "{fps} fps, parts {cuts:?}: the picture ends at {} and lasts {} of {tn}/{td}",
        last + lasts - t0,
        picture.length
    );
    // AAC packets of 1024 samples, each starting where the one before ends.
    let sound = stream(out, "a:0");
    let (tn, td) = sound.tb;
    let step = 1024 * td / (tn * i64::from(whole.sample_rate));
    let steps: Vec<i64> = (sound.packets.windows(2))
        .map(|w| w[1].0 - w[0].0)
        .collect();
    assert!(
        !steps.is_empty() && steps.iter().all(|&s| s == step),
        "{fps} fps, parts {cuts:?}: the sound slips: {steps:?}"
    );
    r
}

#[test]
fn the_film_that_came_out_at_30_01_fps_joins_at_30() {
    let Some(b) = backend() else { return };
    let dir = workdir("film");
    let p = film(&b, &dir, Rate::fps(30));
    let cuts = [(0, 20), (20, 40), (40, 60)];
    let out = dir.join("out/film.mp4");
    let cache = PartCache::new(dir.join("cache"), 1 << 30);
    let r = joins_exactly(&b, &p, &cuts, &out, Some(&cache));
    // Two parts have the same silence: one sound is taken from the cache already.
    assert_eq!((r.parts, r.reused), (3, (0, 1)));
    // From the part cache: every part is taken from it, and the join is the same file.
    let first = std::fs::read(&out).expect("the film");
    let r = joins_exactly(&b, &p, &cuts, &out, Some(&cache));
    assert_eq!(r.reused, (3, 3));
    assert!(std::fs::read(&out).expect("the film") == first);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parts_join_exactly_at_any_cut_and_rate() {
    let Some(b) = backend() else { return };
    let dir = workdir("sweep");
    // Parts of lengths that are no whole number of milliseconds at most rates, starting on
    // frames of different B-frame orders; parts of one and two frames have no reordering delay,
    // and the join then evens out the decode times (also when the film ends on such a part).
    // Before the fix, FFmpeg 9.1 shortened parts at 24, 30 and 60 fps here.
    for (fps, lengths) in [
        (Rate::fps(30), vec![7, 13, 20, 1, 2, 17]),
        (Rate::fps(24), vec![9, 20, 1, 17, 1]),
        (Rate::fps(60), vec![3, 20, 27, 20, 49, 1]),
        (
            Rate::new(30000, 1001).expect("a rate"),
            vec![7, 13, 20, 1, 2, 17],
        ),
        (
            Rate::new(60000, 1001).expect("a rate"),
            vec![18, 18, 1, 82, 1],
        ),
        (Rate::fps(25), vec![7, 20, 1, 22]),
    ] {
        let p = film(&b, &dir, fps);
        let mut cuts = Vec::new();
        for n in lengths {
            let a = cuts.last().map_or(0, |&(_, z)| z);
            cuts.push((a, a + n));
        }
        let whole = plan(&p, None).expect("a plan");
        assert_eq!(cuts.last().map(|c| c.1), Some(whole.total_frames));
        joins_exactly(&b, &p, &cuts, &dir.join("out/sweep.mp4"), None);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forty_parts_of_a_frame_keep_the_sound_in_place() {
    let Some(b) = backend() else { return };
    let dir = fresh("frames");
    // 2 s of black and silence at 30 fps: a part of a frame has 1600 samples, 33333.33 us, which
    // a WAV's length said as 33333; the 33rd part started a sample early.
    let mut p = Project::new("joins");
    p.settings.width = 320;
    p.settings.height = 180;
    p.settings.fps = Rate::fps(30);
    p.main_track_mut().items = vec![Item::Gap { duration: ms(2000) }];
    let cuts: Vec<(i64, i64)> = (0..40).map(|k| (k, k + 1)).chain([(40, 60)]).collect();
    let cache = PartCache::new(dir.join("cache"), 1 << 30);
    let r = joins_exactly(&b, &p, &cuts, &dir.join("out/frames.mp4"), Some(&cache));
    // The parts of a frame are the same runs: each is made once and taken from the cache after.
    assert_eq!((r.parts, r.reused), (41, (39, 39)));
    let _ = std::fs::remove_dir_all(&dir);
}
