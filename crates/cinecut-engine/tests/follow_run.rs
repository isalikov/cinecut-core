//! The tracker over a source's frames (D67, `follow::run`): an object on a known path is
//! followed in every frame of a range from a box in its middle; the backward pass held from the
//! forward read and read again in blocks give the same places; a cut found in the range's own
//! frames ends what is followed; progress is reported by frames under the follow's name, a
//! cancelled run fails, and boxes that cannot be followed are refused with their times.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::cache::Cache;
use cinecut_engine::follow::{self, Ask};
use cinecut_media::follow::Source;
use cinecut_media::process::Progress;
use cinecut_media::{Backend, CancelToken};
use cinecut_model::follow::{FollowBox, Seen};
use cinecut_model::project::Asset;
use cinecut_model::time::{FLICKS, Rate, Time};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const W: f64 = 320.0;
const H: f64 = 180.0;
/// The object's side in pixels.
const SIDE: f64 = 40.0;

/// The object's top-left corner at time `t` (seconds), as `overlay` puts it.
fn corner(t: f64) -> (f64, f64) {
    (
        (30.0 + 45.0 * t).floor(),
        (60.0 + 30.0 * (1.5 * t).sin()).floor(),
    )
}

/// Its box at `t`: centre and size as fractions of the picture.
fn truth(t: f64) -> [f64; 4] {
    let (x, y) = corner(t);
    [
        (x + SIDE / 2.0) / W,
        (y + SIDE / 2.0) / H,
        SIDE / W,
        SIDE / H,
    ]
}

/// `moving.mp4`: a gridded square moving over a pattern for 4 s at 30 fps. `cut.mp4`: the same
/// square on the same path, over a pattern for 2 s and then, after a cut, over another.
fn footage() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let object = "color=c=0xd04020:s=40x40:r=30,drawgrid=w=10:h=10:t=3:c=0xf0e040,drawbox=x=12:y=12:w=16:h=16:c=0x102060:t=fill";
        let scene = format!(
            "testsrc2=s=320x180:r=30:d=4[bg];{object}[o];[bg][o]overlay=x='floor(30+45*t)':y='floor(60+30*sin(1.5*t))':shortest=1,format=yuv420p"
        );
        let graph = format!(
            "testsrc2=s=320x180:r=30:d=2[a];smptehdbars=s=320x180:r=30:d=2[b];[a][b]concat=n=2:v=1:a=0[bg];{object}[o];[bg][o]overlay=x='floor(30+45*t)':y='floor(60+30*sin(1.5*t))':shortest=1,format=yuv420p"
        );
        let enc = ["-c:v", "libx264", "-preset", "veryfast", "-crf", "14", "-g", "30", "-threads", "2"];
        let jobs: Vec<common::Job> = [(scene, "moving.mp4"), (graph, "cut.mp4")]
            .into_iter()
            .map(|(source, file)| {
                let mut args = common::job(&["-f", "lavfi", "-i", &source]);
                args.extend(common::job(&enc));
                args.push(file.into());
                args
            })
            .collect();
        common::kept("follow-run", &jobs)
    })
}

fn asset(b: &Backend, file: &str) -> Asset {
    let path = footage().join(file);
    Asset {
        id: "street".into(),
        path: path.to_string_lossy().into_owned(),
        fingerprint: cinecut_media::probe::fingerprint(&path).unwrap(),
        media: cinecut_media::probe::probe(b, &path, &CancelToken::new()).unwrap(),
        drawing: None,
        picture: None,
    }
}

fn source<'a>(b: &Backend, a: &'a Asset) -> Source<'a> {
    let clock = cinecut_media::entry::clock(b, Path::new(&a.path), &CancelToken::new())
        .unwrap()
        .unwrap();
    Source {
        path: Path::new(&a.path),
        entries: None,
        clock,
        rate: Rate::fps(30),
        size: (320, 180),
        hwaccel: None,
    }
}

fn secs(s: f64) -> Time {
    Time((s * FLICKS as f64).round() as i64)
}

fn ask(from: f64, to: f64, boxes: &[f64]) -> Ask {
    Ask {
        name: "square".into(),
        from: secs(from),
        to: secs(to),
        boxes: (boxes.iter())
            .map(|&t| FollowBox {
                at: secs(t),
                rect: truth(t),
            })
            .collect(),
    }
}

#[test]
fn an_object_is_followed_both_ways_and_blocks_read_again_give_the_same() {
    if !common::ffmpeg_available() {
        return;
    }
    let b = Backend::detect().unwrap();
    let a = asset(&b, "moving.mp4");
    let src = source(&b, &a);
    // From half a second to 3.5 s, the box at 2 s: 45 frames back, 45 on.
    let q = ask(0.5, 3.5, &[2.0]);
    let (held, spent) =
        follow::run(&b, &a, &src, &q, (640, 256 << 20), &CancelToken::new()).unwrap();
    assert_eq!((spent.frames, spent.again), (90, 0));
    let times = held.places.times();
    assert_eq!(
        (times[0], times[89]),
        (secs(0.5), Rate::fps(30).frames_to_time(104))
    );
    assert_eq!(held.places.data().next, Some(secs(3.5)));
    assert!(!held.places.data().starts);
    // Every frame followed, within a pixel and a half of the truth.
    for (t, s) in times.iter().zip(held.places.seen()) {
        let r = s.rect().unwrap_or_else(|| panic!("lost at {}", t.short()));
        let want = truth(t.as_secs_f64());
        let off = ((r[0] - want[0]) * W).hypot((r[1] - want[1]) * H);
        assert!(off <= 1.5, "{} px off at {}", off, t.short());
        assert!(
            (r[2] * W - SIDE).abs() <= 2.0,
            "size {} at {}",
            r[2] * W,
            t.short()
        );
    }
    // Holding the last 7 of the 46 frames to the box, and the 39 before read again in blocks
    // of 7: the same.
    let (blocks, spent) =
        follow::run(&b, &a, &src, &q, (640, 7 * 320 * 180), &CancelToken::new()).unwrap();
    assert_eq!(spent.again, 39);
    assert!(spent.peak <= 40 * 320 * 180, "{} bytes held", spent.peak);
    assert_eq!(blocks, held);
    // Two boxes, the second a correction: both directions between them.
    let (two, _) = follow::run(
        &b,
        &a,
        &src,
        &ask(0.0, 4.0, &[0.6, 3.0]),
        (640, 256 << 20),
        &CancelToken::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(two.places.data().starts && two.places.data().next.is_none());
    assert!(
        two.places
            .seen()
            .iter()
            .all(|s| matches!(s, Seen::Place(_)))
    );
}

#[test]
fn a_cut_in_the_range_ends_what_is_followed() {
    if !common::ffmpeg_available() {
        return;
    }
    let b = Backend::detect().unwrap();
    let a = asset(&b, "cut.mp4");
    let src = source(&b, &a);
    // The square goes on after the cut, in the same place, but what is seen after a cut is not
    // taken for what was followed before it: that needs a box of its own.
    let run = |boxes: &[f64]| {
        follow::run(
            &b,
            &a,
            &src,
            &ask(0.0, 4.0, boxes),
            (640, 256 << 20),
            &CancelToken::new(),
        )
        .unwrap()
        .0
    };
    let before = run(&[1.0]);
    let seen = before.places.seen();
    assert_eq!(seen.len(), 120);
    assert!(seen[..60].iter().all(|s| matches!(s, Seen::Place(_))));
    assert!(
        seen[60..].iter().all(|s| *s == Seen::Lost),
        "{:?}",
        &seen[60..]
    );
    assert_eq!(before.ranges().followed, vec![(Time::ZERO, secs(2.0))]);
    assert_eq!(before.ranges().lost, vec![(secs(2.0), secs(4.0))]);
    // After it only: the frames before the cut are not followed back across it, nor read
    // again: holding the 7 frames to the box (84 to 90), the 24 from the cut (60) to them are.
    let after = run(&[3.0]);
    let seen = after.places.seen();
    assert!(
        seen[..60].iter().all(|s| *s == Seen::Lost),
        "{:?}",
        &seen[..60]
    );
    assert!(seen[60..].iter().all(|s| matches!(s, Seen::Place(_))));
    let q = ask(0.0, 4.0, &[3.0]);
    let (blocks, spent) =
        follow::run(&b, &a, &src, &q, (640, 7 * 320 * 180), &CancelToken::new()).unwrap();
    assert_eq!(spent.again, 24);
    assert!(blocks == after);
    // A box on either side: both.
    assert!(
        run(&[1.0, 3.0])
            .places
            .seen()
            .iter()
            .all(|s| matches!(s, Seen::Place(_)))
    );
}

#[test]
fn progress_is_by_frames_a_cancelled_run_fails_and_bad_boxes_are_refused() {
    if !common::ffmpeg_available() {
        return;
    }
    let b = Backend::detect().unwrap();
    let a = asset(&b, "moving.mp4");
    let src = source(&b, &a);
    let heard: Arc<Mutex<Vec<(f64, String)>>> = Arc::default();
    let h = heard.clone();
    let cancel = CancelToken::new().reporting(Progress::new(move |f, s| {
        h.lock().unwrap().push((f, s.to_string()));
    }));
    // Blocks of 10 frames: the forward read is 90 frames of 165 to read in all.
    follow::run(
        &b,
        &a,
        &src,
        &ask(0.0, 3.0, &[2.5]),
        (640, 10 * 320 * 180),
        &cancel,
    )
    .unwrap();
    let heard = heard.lock().unwrap().clone();
    assert!(!heard.is_empty());
    assert!(
        heard.iter().all(|(_, s)| s == "following square"),
        "{heard:?}"
    );
    assert!(heard.windows(2).all(|w| w[0].0 <= w[1].0), "{heard:?}");
    assert!(heard.iter().all(|(f, _)| *f < 1.0), "{heard:?}");
    // Cancelled once it has begun: it fails, and says so.
    let cancel = CancelToken::new();
    let c = cancel.clone();
    let cancel = cancel.reporting(Progress::new(move |_, _| c.cancel()));
    let err = follow::run(
        &b,
        &a,
        &src,
        &ask(0.0, 4.0, &[0.2]),
        (640, 256 << 20),
        &cancel,
    )
    .unwrap_err();
    assert!(err.contains("cancel"), "{err}");
    // Boxes that cannot be followed, said with their times.
    let mut tiny = ask(0.0, 2.0, &[1.0]);
    tiny.boxes[0].rect[2] = 3.0 / W;
    let err = follow::run(&b, &a, &src, &tiny, (640, 256 << 20), &CancelToken::new()).unwrap_err();
    assert!(
        err.contains("box at 1s") && err.contains("too small"),
        "{err}"
    );
    let mut gone = ask(0.0, 2.0, &[1.0]);
    gone.boxes[0].rect[0] = 1.2;
    let err = follow::run(&b, &a, &src, &gone, (640, 256 << 20), &CancelToken::new()).unwrap_err();
    assert!(err.contains("outside the picture"), "{err}");
    let err = follow::run(
        &b,
        &a,
        &src,
        &ask(0.0, 2.0, &[1.0, 1.01]),
        (640, 256 << 20),
        &CancelToken::new(),
    )
    .unwrap_err();
    assert!(err.contains("on one frame"), "{err}");
    let err = follow::run(
        &b,
        &a,
        &src,
        &ask(1.0, 2.0, &[0.5]),
        (640, 256 << 20),
        &CancelToken::new(),
    )
    .unwrap_err();
    assert!(err.contains("outside the range"), "{err}");
    // A hardware decoder that fails is given up for the software one.
    let hard = Source {
        hwaccel: Some("none-such"),
        ..src
    };
    let (soft, spent) = follow::run(
        &b,
        &a,
        &hard,
        &ask(0.0, 1.0, &[0.5]),
        (640, 256 << 20),
        &CancelToken::new(),
    )
    .unwrap();
    assert!(!spent.hwaccel);
    let (plain, _) = follow::run(
        &b,
        &a,
        &src,
        &ask(0.0, 1.0, &[0.5]),
        (640, 256 << 20),
        &CancelToken::new(),
    )
    .unwrap();
    assert!(soft == plain);
    // What `find` runs is kept: the second time it is read from the cache, for any name.
    let cache = Cache::new(footage().join("cache"), "8.0");
    let q = ask(0.0, 1.0, &[0.5]);
    let first = follow::find(Some(&b), "", &cache, &a, &q, &CancelToken::new()).unwrap();
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let other = Asset {
        id: "again".into(),
        ..a.clone()
    };
    let again = follow::find(Some(&b), "", &cache, &other, &q, &cancelled).unwrap();
    assert_eq!(
        (again.asset.as_str(), &again.places),
        ("again", &first.places)
    );
}
