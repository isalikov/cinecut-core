use super::film::{Film, Look, Pose, Thing, Truth, pose, sin_cos};
use super::*;

/// A measured case: a film, the frames boxes are given at, the cuts told.
pub(crate) struct Case {
    pub name: &'static str,
    pub film: Film,
    pub anchors: Vec<usize>,
    pub cuts: Vec<usize>,
}

fn thing(look: Look, w: f64, h: f64, path: impl Fn(f64) -> Pose + Send + Sync + 'static) -> Thing {
    Thing {
        look,
        w,
        h,
        path: Box::new(path),
    }
}

fn case(name: &'static str, film: Film, anchors: &[usize]) -> Case {
    Case {
        name,
        film,
        anchors: anchors.to_vec(),
        cuts: Vec::new(),
    }
}

/// Triangle wave 0..1..0 with period `p` frames.
fn tri(t: f64, p: f64) -> f64 {
    let u = (t / p).rem_euclid(1.0);
    if u < 0.5 { 2.0 * u } else { 2.0 - 2.0 * u }
}

/// Every case of the brief, for frames of `w` x `h` (30 frames a second).
pub(crate) fn cases(w: usize, h: usize) -> Vec<Case> {
    let aspect = w as f64 / h as f64;
    let pan = |vx: f64, vy: f64| -> Box<dyn Fn(f64) -> (f64, f64) + Send + Sync> {
        Box::new(move |t| (vx * t, vy * t))
    };
    let mut out = Vec::new();

    let mut f = Film::new(
        w,
        h,
        120,
        thing(Look::Texture(1), 0.1, 0.1, |t| {
            pose(0.2 + 0.6 * t / 120.0, 0.5)
        }),
    );
    f.pan = pan(0.001, 0.0);
    out.push(case("straight", f, &[40]));

    let mut f = Film::new(
        w,
        h,
        120,
        thing(Look::Texture(2), 0.1, 0.08, move |t| {
            let (s, c) = sin_cos(360.0 * t / 120.0);
            pose(0.5 + 0.3 * c / aspect, 0.5 + 0.3 * s)
        }),
    );
    f.pan = pan(-0.0005, 0.0003);
    out.push(case("curve", f, &[40]));

    let f = Film::new(
        w,
        h,
        90,
        thing(Look::Texture(3), 0.08, 0.08, |t| {
            let u = t / 90.0;
            pose(0.1 + 0.8 * u * u, 0.45)
        }),
    );
    out.push(case("accelerate", f, &[30]));

    let f = Film::new(
        w,
        h,
        120,
        thing(Look::Texture(4), 0.1, 0.1, |t| Pose {
            s: 1.0 + t / 120.0,
            ..pose(0.45 + 0.1 * t / 120.0, 0.5)
        }),
    );
    out.push(case("grow 2x", f, &[40]));

    let f = Film::new(
        w,
        h,
        120,
        thing(Look::Texture(5), 0.16, 0.16, |t| Pose {
            s: 1.0 - 0.5 * t / 120.0,
            ..pose(0.5, 0.5 - 0.1 * t / 120.0)
        }),
    );
    out.push(case("shrink 2x", f, &[40]));

    let f = Film::new(
        w,
        h,
        120,
        thing(Look::Texture(6), 0.12, 0.09, |t| Pose {
            a: 30.0 * (t - 30.0) / 90.0,
            ..pose(0.4 + 0.2 * t / 120.0, 0.5)
        }),
    );
    out.push(case("turn 30", f, &[30]));

    let mut f = Film::new(
        w,
        h,
        90,
        thing(Look::Texture(7), 0.1, 0.1, |t| {
            pose(0.1 + 0.8 * tri(t, 90.0), 0.5)
        }),
    );
    f.blur = 8;
    f.pan = pan(0.002, 0.0);
    out.push(case("motion blur", f, &[30]));

    let mut f = Film::new(
        w,
        h,
        90,
        thing(Look::Texture(8), 0.1, 0.1, |t| {
            pose(0.3 + 0.4 * t / 90.0, 0.5)
        }),
    );
    f.noise = 12.0;
    out.push(case("noise 12", f, &[30]));

    let mut f = Film::new(
        w,
        h,
        90,
        thing(Look::Texture(9), 0.1, 0.1, |t| {
            pose(0.3 + 0.4 * t / 90.0, 0.5)
        }),
    );
    f.gain = Box::new(|t| 1.0 - 0.5 * ((t - 30.0) / 30.0).clamp(0.0, 1.0));
    out.push(case("light -1 stop", f, &[20]));

    let mut f = Film::new(
        w,
        h,
        90,
        thing(Look::Texture(10), 0.1, 0.1, |t| {
            pose(0.3 + 0.4 * t / 90.0, 0.5)
        }),
    );
    f.gain = Box::new(|t| if t < 45.0 { 1.0 } else { 0.5 });
    out.push(case("light step", f, &[20]));

    let mut f = Film::new(
        w,
        h,
        120,
        thing(Look::Texture(11), 0.1, 0.1, |t| {
            pose(0.25 + 0.5 * t / 120.0, 0.5)
        }),
    );
    f.cover = Some((60, 75));
    out.push(case("cover 0.5 s", f, &[30]));

    let mut f = Film::new(
        w,
        h,
        150,
        thing(Look::Texture(12), 0.1, 0.1, |t| {
            pose(0.25 + 0.4 * t / 150.0, 0.5)
        }),
    );
    f.cover = Some((50, 110));
    out.push(case("cover 2 s", f, &[25]));

    let f = Film::new(
        w,
        h,
        150,
        thing(Look::Texture(13), 0.1, 0.1, |t| {
            pose(0.55 + 0.7 * tri(t, 150.0), 0.5)
        }),
    );
    out.push(case("leave, return", f, &[20]));

    let mut f = Film::new(
        w,
        h,
        120,
        thing(Look::Texture(14), 0.1, 0.1, |t| {
            pose(0.15 + 0.7 * t / 120.0, 0.4)
        }),
    );
    f.others.push(thing(Look::Texture(15), 0.1, 0.1, |t| {
        pose(0.85 - 0.7 * t / 120.0, 0.4 + 0.2)
    }));
    out.push(case("alike near", f, &[20]));

    let mut f = Film::new(
        w,
        h,
        120,
        thing(Look::Texture(16), 0.1, 0.1, |t| {
            pose(0.15 + 0.7 * t / 120.0, 0.5)
        }),
    );
    f.others.push(thing(Look::Texture(17), 0.1, 0.1, |t| {
        pose(0.85 - 0.7 * t / 120.0, 0.52)
    }));
    out.push(case("alike over", f, &[20]));

    let mut f = Film::new(
        w,
        h,
        120,
        thing(Look::Texture(18), 0.1, 0.1, |t| {
            pose(0.15 + 0.7 * t / 120.0, 0.4)
        }),
    );
    f.others.push(thing(Look::Texture(18), 0.1, 0.1, |t| {
        pose(0.85 - 0.7 * t / 120.0, 0.4 + 0.2)
    }));
    out.push(case("twin near", f, &[20]));

    let mut f = Film::new(
        w,
        h,
        90,
        thing(Look::Texture(19), 0.03, 0.03, |t| {
            pose(0.3 + 0.4 * t / 90.0, 0.5)
        }),
    );
    f.pan = pan(0.001, 0.0);
    out.push(case("3 % wide", f, &[30]));

    let mut f = Film::new(
        w,
        h,
        90,
        thing(Look::Texture(20), 0.5, 0.3, |t| {
            pose(0.45 + 0.1 * t / 90.0, 0.5)
        }),
    );
    f.pan = pan(0.001, 0.0);
    out.push(case("50 % wide", f, &[30]));

    let mut f = Film::new(
        w,
        h,
        120,
        thing(Look::Face, 0.1, 0.13, |t| Pose {
            s: 1.0 + 0.2 * t / 120.0,
            ..pose(0.4 + 0.2 * t / 120.0, 0.5 + 0.03 * tri(t, 60.0))
        }),
    );
    f.noise = 4.0;
    out.push(case("flat face", f, &[40]));

    let mut f = Film::new(
        w,
        h,
        90,
        thing(Look::Texture(21), 0.1, 0.1, |t| {
            pose(0.3 + 0.3 * t / 90.0, 0.5)
        }),
    );
    f.cut = Some(60);
    let mut c = case("cut told", f, &[20]);
    c.cuts = vec![60];
    out.push(c);

    let mut f = Film::new(
        w,
        h,
        90,
        thing(Look::Texture(22), 0.1, 0.1, |t| {
            pose(0.3 + 0.3 * t / 90.0, 0.5)
        }),
    );
    f.cut = Some(60);
    out.push(case("cut untold", f, &[20]));
    out
}

/// Errors of one track against the truth.
#[derive(Debug, Default)]
pub(crate) struct Score {
    /// Frames the object can be seen in (at least 60 % of it) and frames it cannot (under 30 %).
    pub seen: usize,
    pub unseen: usize,
    /// Seen frames without a place.
    pub lost: usize,
    /// Frames with a place where there was nothing to see, or with the centre more than half
    /// the object's size away: the worst error.
    pub wrong: usize,
    /// Errors of the centre (per axis in shares of the object's side, the larger of the two)
    /// and of the size (share of the size) in followed frames.
    pub centre: Vec<f64>,
    pub size: Vec<f64>,
}

impl Score {
    pub fn new(film: &Film, truth: &[Truth], out: &[Sample], anchors: &[usize]) -> Score {
        let (fw, fh) = (film.w as f64, film.h as f64);
        let mut s = Score::default();
        for (k, (t, o)) in truth.iter().zip(out).enumerate() {
            if anchors.contains(&k) {
                continue;
            }
            let seen = t.seen >= 0.6 && !t.cut;
            let unseen = t.seen < 0.3 || t.cut;
            s.seen += seen as usize;
            s.unseen += unseen as usize;
            match o.rect {
                Some(r) => {
                    let ex = (r.x as f64 * fw - t.cx).abs() / t.w;
                    let ey = (r.y as f64 * fh - t.cy).abs() / t.h;
                    let e = ex.max(ey);
                    if unseen || e > 0.5 {
                        s.wrong += 1;
                    } else {
                        s.centre.push(e);
                        let size = (r.w as f64 * fw * r.h as f64 * fh).sqrt();
                        s.size.push((size / (t.w * t.h).sqrt() - 1.0).abs());
                    }
                }
                None => s.lost += seen as usize,
            }
        }
        s
    }

    fn stat(v: &[f64]) -> (f64, f64, f64) {
        if v.is_empty() {
            return (0.0, 0.0, 0.0);
        }
        let mut v = v.to_vec();
        v.sort_by(|a, b| a.total_cmp(b));
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        (
            mean,
            v[(v.len() * 95 / 100).min(v.len() - 1)],
            v[v.len() - 1],
        )
    }

    pub fn row(&self, name: &str) -> String {
        let (cm, cp, cx) = Self::stat(&self.centre);
        let (sm, sp, _) = Self::stat(&self.size);
        format!(
            "| {name:<14} | {:>3}/{:<3} | {:>5.1} {:>5.1} {:>5.1} | {:>5.1} {:>5.1} | {:>4} | {:>4} |",
            self.seen,
            self.unseen,
            cm * 100.0,
            cp * 100.0,
            cx * 100.0,
            sm * 100.0,
            sp * 100.0,
            self.lost,
            self.wrong
        )
    }
}

pub(crate) fn run(c: &Case, frames: &[Vec<u8>], p: Params) -> Vec<Sample> {
    let rects: Vec<(usize, Rect)> = c.anchors.iter().map(|&a| (a, c.film.rect(a))).collect();
    let mut t = Track::with(c.film.w, c.film.h, c.film.frames, &rects, &c.cuts, p).unwrap();
    for i in t.forward_range() {
        t.forward(i, &frames[i]).unwrap();
    }
    for i in t.backward_range().rev() {
        t.backward(i, &frames[i]).unwrap();
    }
    t.finish()
}

const HEAD: &str =
    "| case           | seen/not | centre % mean p95 max | size % mean p95 | lost | wrong |";

/// The measurement (release build: `cargo test --release -p cinecut-perception compare --
/// --ignored --nocapture`; `TRACK_SIZE=320x180` and `TRACK_CASE=name` narrow it).
#[test]
#[ignore = "a measurement"]
fn compare() {
    let (w, h) = std::env::var("TRACK_SIZE")
        .ok()
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .unwrap_or((640, 360));
    let only = std::env::var("TRACK_CASE").ok();
    println!("\n{w}x{h}\n{HEAD}");
    let (mut time, mut frames) = (0.0, 0);
    for c in cases(w, h) {
        if only.as_deref().is_some_and(|o| !c.name.contains(o)) {
            continue;
        }
        let (fr, truth) = c.film.render();
        let t0 = std::time::Instant::now();
        let out = run(&c, &fr, Params::default());
        time += t0.elapsed().as_secs_f64();
        frames += c.film.frames;
        println!(
            "{}",
            Score::new(&c.film, &truth, &out, &c.anchors).row(c.name)
        );
    }
    println!(
        "{:.0} frames a second (each frame once per direction it is followed in)",
        frames as f64 / time
    );
}

/// Frame by frame: `TRACK_CASE=name cargo test --release ... trace -- --ignored --nocapture`.
#[test]
#[ignore = "a trace to read"]
fn trace() {
    let name = std::env::var("TRACK_CASE").unwrap_or_default();
    let (w, h) = (640, 360);
    for c in cases(w, h).iter().filter(|c| c.name.contains(&name)) {
        let (fr, truth) = c.film.render();
        let out = run(c, &fr, Params::default());
        println!("CASE {} {:?}", c.name, c.anchors);
        for (k, (t, o)) in truth.iter().zip(&out).enumerate() {
            let e = o.rect.map(|r| {
                let ex = (r.x as f64 * w as f64 - t.cx) / t.w;
                let ey = (r.y as f64 * h as f64 - t.cy) / t.h;
                let es = (r.w as f64 * w as f64 * r.h as f64 * h as f64).sqrt()
                    / (t.w * t.h).sqrt()
                    - 1.0;
                format!("dx {:+.3} dy {:+.3} ds {:+.3}", ex, ey, es)
            });
            println!(
                "{k:4} seen {:.2} {:?} sure {:.2} {}",
                t.seen,
                o.state,
                o.sure,
                e.unwrap_or_default()
            );
        }
    }
}

/// A film, its frames, the truth and what the tracker said.
type Shot = (Case, Vec<Vec<u8>>, Vec<Truth>, Vec<Sample>);

/// Two short films for the checks that run in every build (debug ones too, so they are small):
/// several hard things in each, the box in the middle so both directions are followed.
/// A: a textured object on a curve over a panning background; a look-alike passes over it,
/// then it is covered for half a second, then comes a cut no one tells of.
/// B: a soft, low-contrast face that grows, leaves the frame and comes back, then a cut that
/// is told.
fn acceptance() -> &'static [Shot; 2] {
    static FILMS: std::sync::OnceLock<[Shot; 2]> = std::sync::OnceLock::new();
    FILMS.get_or_init(|| {
        let (w, h) = (240, 136);
        let mut a = Film::new(
            w,
            h,
            120,
            thing(Look::Texture(31), 0.12, 0.12, |t| {
                let (s, c) = sin_cos(180.0 * t / 120.0);
                pose(0.5 - 0.25 * c, 0.45 + 0.15 * s)
            }),
        );
        a.pan = Box::new(|t| (0.0008 * t, -0.0003 * t));
        a.others.push(thing(Look::Texture(32), 0.12, 0.12, |t| {
            pose(0.95 - 0.9 * t / 60.0, 0.3)
        }));
        a.cover = Some((62, 77));
        a.cut = Some(100);
        let a = case("A", a, &[45]);
        let mut b = Film::new(
            w,
            h,
            120,
            thing(Look::Face, 0.14, 0.18, |t| Pose {
                s: 1.0 + 0.25 * t / 120.0,
                ..pose(0.6 + 0.55 * tri(t, 100.0), 0.5)
            }),
        );
        b.noise = 4.0;
        b.cut = Some(100);
        let mut b = case("B", b, &[15]);
        b.cuts = vec![100];
        [a, b].map(|c| {
            let (fr, truth) = c.film.render();
            let out = run(&c, &fr, Params::default());
            (c, fr, truth, out)
        })
    })
}

#[test]
fn follows_where_seen_and_is_lost_where_not() {
    // Most seen frames lost, centre p95 and size p95 (% of the object's size).
    for ((c, _, truth, out), (lost, centre, size)) in
        acceptance().iter().zip([(6, 1.0, 3.0), (6, 5.0, 9.0)])
    {
        let s = Score::new(&c.film, truth, out, &c.anchors);
        let row = s.row(c.name);
        println!("{row}");
        assert_eq!(s.wrong, 0, "{row}");
        assert!(s.lost <= lost, "{row}");
        let (_, cp, _) = Score::stat(&s.centre);
        let (_, sp, _) = Score::stat(&s.size);
        assert!(cp * 100.0 <= centre && sp * 100.0 <= size, "{row}");
        // Nothing after the cut, told or not.
        assert!(out[100..].iter().all(|s| s.rect.is_none()), "{row}");
    }
}

#[test]
fn sure_falls_where_the_object_looks_less_like_its_box() {
    // An object that turns 40 degrees away from how its box shows it: still followed, but
    // `sure` falls as it turns.
    let film = Film::new(
        240,
        136,
        60,
        thing(Look::Texture(6), 0.16, 0.12, |t| Pose {
            a: 40.0 * t / 59.0,
            ..pose(0.4 + 0.2 * t / 60.0, 0.5)
        }),
    );
    let c = case("turn 40", film, &[0]);
    let (fr, truth) = c.film.render();
    let out = run(&c, &fr, Params::default());
    let s = Score::new(&c.film, &truth, &out, &c.anchors);
    let row = s.row(c.name);
    println!("{row}");
    assert!(s.wrong == 0 && s.lost == 0, "{row}");
    // Measured: from 0.99 to 0.85 in frames 1-10, from 0.28 to 0.12 in frames 50-59.
    assert!(out[1..11].iter().all(|o| o.sure > 0.8), "{out:?}");
    assert!(out[50..].iter().all(|o| o.sure < 0.35), "{out:?}");
}

#[test]
fn a_box_at_another_frame_is_kept_and_both_directions_meet() {
    let (c, fr, truth, _) = &acceptance()[0];
    let anchors = [(10, c.film.rect(10)), (45, c.film.rect(45))];
    // The first 50 frames are enough.
    let mut t = Track::new(c.film.w, c.film.h, 50, &anchors, &[]).unwrap();
    for i in t.forward_range() {
        t.forward(i, &fr[i]).unwrap();
    }
    for i in t.backward_range().rev() {
        t.backward(i, &fr[i]).unwrap();
    }
    let out = t.finish();
    assert_eq!(out[45].rect, Some(c.film.rect(45)));
    assert_eq!(out[45].sure, 1.0);
    // Between the boxes both directions meet.
    let s = Score::new(&c.film, &truth[..45], &out[..45], &[10]);
    assert_eq!(s.wrong, 0, "{}", s.row("two boxes"));
    assert!(s.lost <= 6, "{}", s.row("two boxes"));
}

#[test]
fn a_box_past_the_edge_is_cut_to_the_frame() {
    let (c, fr, truth, _) = &acceptance()[1];
    // The face is leaving the frame: about three quarters of its box is inside.
    let k = 33;
    let given = c.film.rect(k);
    assert!(given.x + given.w / 2.0 > 1.0);
    let mut t = Track::new(c.film.w, c.film.h, k + 1, &[(k, given)], &[]).unwrap();
    for i in t.forward_range() {
        t.forward(i, &fr[i]).unwrap();
    }
    for i in t.backward_range().rev() {
        t.backward(i, &fr[i]).unwrap();
    }
    let out = t.finish();
    let cut = out[k].rect.unwrap();
    assert_eq!(Ok(cut), clip(given, c.film.w, c.film.h));
    assert!(cut.x + cut.w / 2.0 <= 1.0 + 1e-6 && cut.w < given.w);
    let s = Score::new(&c.film, &truth[..k], &out[..k], &[]);
    assert_eq!(s.wrong, 0, "{}", s.row("cut box"));
    assert!(s.lost <= 6, "{}", s.row("cut box"));
}

#[test]
fn where_the_two_directions_disagree_the_frame_is_lost() {
    let at = |x: f32, sure: f32| Sample {
        state: State::Followed,
        rect: Some(Rect {
            x,
            y: 0.5,
            w: 0.1,
            h: 0.1,
        }),
        sure,
    };
    let outside = Sample {
        state: State::Outside,
        rect: None,
        sure: 0.0,
    };
    // Agreeing: the nearer box weighs more, in the place and in how sure it is.
    let j = join(at(0.50, 0.9), at(0.52, 0.8), 0.75);
    assert_eq!(j.state, State::Followed);
    assert!((j.rect.unwrap().x - 0.505).abs() < 1e-6 && (j.sure - 0.875).abs() < 1e-6);
    // A box apart by more than a quarter of the object's size: neither is believed.
    assert_eq!(join(at(0.50, 0.9), at(0.53, 0.9), 0.5), Sample::LOST);
    // One found it: that one.
    assert_eq!(join(Sample::LOST, at(0.5, 0.7), 0.5), at(0.5, 0.7));
    assert_eq!(join(outside, Sample::LOST, 0.5), outside);
}

/// A second box on another place than the object's: following on from the first box and back
/// from the second part ways, and every frame between them is told as such (and lost).
#[test]
fn a_box_that_leads_elsewhere_is_told() {
    let (c, fr, _, _) = &acceptance()[0];
    let mut wrong = c.film.rect(45);
    wrong.x += if wrong.x > 0.5 { -0.3 } else { 0.3 };
    for (second, want) in [(c.film.rect(45), Vec::new()), (wrong, (11..45).collect())] {
        let anchors = [(10, c.film.rect(10)), (45, second)];
        let mut t = Track::new(c.film.w, c.film.h, 50, &anchors, &[]).unwrap();
        for i in t.forward_range() {
            t.forward(i, &fr[i]).unwrap();
        }
        for i in t.backward_range().rev() {
            t.backward(i, &fr[i]).unwrap();
        }
        let apart = t.apart();
        let out = t.finish();
        assert_eq!(apart, want, "{second:?}");
        assert!(apart.iter().all(|&i| out[i] == Sample::LOST));
    }
}

#[test]
fn refuses_what_it_cannot_follow_and_frames_out_of_order() {
    let r = Rect {
        x: 0.5,
        y: 0.5,
        w: 0.1,
        h: 0.1,
    };

    let (c, fr, _, _) = &acceptance()[0];
    let (w, h) = (c.film.w, c.film.h);
    // Refused when given, with the frame and the reason.
    for (bad, why) in [
        (Rect { x: f32::NAN, ..r }, BoxError::Invalid),
        (Rect { w: -0.1, ..r }, BoxError::Invalid),
        (Rect { w: 0.005, ..r }, BoxError::Small),
        // 5 pixels wide: under the least side.
        (
            Rect {
                w: 5.0 / w as f32,
                ..r
            },
            BoxError::Small,
        ),
        (Rect { x: 1.2, ..r }, BoxError::Outside),
        // 40 % of it inside.
        (Rect { x: 1.01, ..r }, BoxError::Outside),
    ] {
        assert_eq!(
            Track::new(w, h, 10, &[(1, r), (3, bad)], &[]).err(),
            Some(TrackError::Box { frame: 3, why }),
            "{bad:?}"
        );
    }
    // 7 pixels wide is taken.
    assert!(
        Track::new(
            w,
            h,
            10,
            &[(
                3,
                Rect {
                    w: 7.0 / w as f32,
                    ..r
                }
            )],
            &[]
        )
        .is_ok()
    );
    // 60 % of it inside: cut to the frame.
    let t = Track::new(w, h, 10, &[(3, Rect { x: 0.99, ..r })], &[]).unwrap();
    let cut = t.anchors[0].1;
    assert!((cut.x + cut.w / 2.0 - 1.0).abs() < 1e-6 && (cut.w - 0.06).abs() < 1e-6);
    // Flat: refused when its frame is fed.
    let flat = vec![128u8; w * h];
    let mut t = Track::new(w, h, 10, &[(0, r)], &[]).unwrap();
    assert_eq!(
        t.forward(0, &flat),
        Err(TrackError::Box {
            frame: 0,
            why: BoxError::Flat
        })
    );
    assert_eq!(
        Track::new(8, 8, 10, &[(0, r)], &[]).err(),
        Some(TrackError::FrameSize)
    );
    assert_eq!(
        Track::new(w, h, 10, &[], &[]).err(),
        Some(TrackError::Anchor)
    );
    assert_eq!(
        Track::new(w, h, 10, &[(10, r)], &[]).err(),
        Some(TrackError::Anchor)
    );
    assert_eq!(
        Track::new(w, h, 10, &[(3, r), (3, r)], &[]).err(),
        Some(TrackError::Anchor)
    );

    let mut t = Track::new(w, h, 10, &[(2, c.film.rect(2))], &[]).unwrap();
    assert_eq!(t.forward_range(), 2..10);
    assert_eq!(t.backward_range(), 0..3);
    assert_eq!(t.forward(3, &fr[3]), Err(TrackError::Order));
    assert_eq!(t.forward(2, &fr[2][..100]), Err(TrackError::FrameSize));
    t.forward(2, &fr[2]).unwrap();
    t.forward(3, &fr[3]).unwrap();
    assert_eq!(t.backward(1, &fr[1]), Err(TrackError::Order));
    t.backward(2, &fr[2]).unwrap();
    assert_eq!(t.forward(4, &fr[4]), Err(TrackError::Order));
    t.backward(1, &fr[1]).unwrap();
    t.backward(0, &fr[0]).unwrap();
    assert_eq!(t.backward(0, &fr[0]), Err(TrackError::Order));
    let out = t.finish();
    assert_eq!(out.len(), 10);
    // Frames not fed have nothing.
    assert!(
        out[4..]
            .iter()
            .all(|s| s.state == State::Lost && s.rect.is_none())
    );
    assert!(out[..4].iter().all(|s| s.state == State::Followed));
}

/// A track told its boxes and cuts as the frames come (`Track::open`), as a source read once
/// forward tells them, gives what one told them first gives.
#[test]
fn an_open_track_gives_what_a_track_told_first_gives() {
    let (a, fa, _, _) = &acceptance()[0];
    let (b, fb, _, _) = &acceptance()[1];
    // The start of A with two boxes, a cut between them and one before both; the start of B
    // from its first frame with a cut.
    for (c, fr, anchors, cuts) in [
        (a, &fa[..50], vec![20, 40], vec![8, 30]),
        (b, &fb[..40], vec![0], vec![25]),
    ] {
        let rects: Vec<(usize, Rect)> = anchors.iter().map(|&i| (i, c.film.rect(i))).collect();
        let mut told = Track::new(c.film.w, c.film.h, fr.len(), &rects, &cuts).unwrap();
        for i in told.forward_range() {
            told.forward(i, &fr[i]).unwrap();
        }
        for i in told.backward_range().rev() {
            told.backward(i, &fr[i]).unwrap();
        }
        let want = told.finish();
        let mut t = Track::open(c.film.w, c.film.h).unwrap();
        for (i, f) in fr.iter().enumerate() {
            // What the reader has learnt by frame i: the boxes and cuts there.
            if let Some(&(_, r)) = rects.iter().find(|x| x.0 == i) {
                t.anchor(i, r).unwrap();
            }
            if cuts.contains(&i) && i >= anchors[0] {
                t.cut(i).unwrap();
            }
            if i >= anchors[0] {
                t.forward(i, f).unwrap();
            }
        }
        t.forward_done();
        // Cuts before the first box matter to the backward pass only.
        for &i in cuts.iter().filter(|&&i| i < anchors[0]) {
            t.cut(i).unwrap();
        }
        assert_eq!(t.forward(fr.len(), &fr[0]), Err(TrackError::Order));
        assert_eq!(t.anchor(fr.len() + 5, rects[0].1), Err(TrackError::Anchor));
        for i in t.backward_range().rev() {
            t.backward(i, &fr[i]).unwrap();
        }
        assert_eq!(t.cut(3), Err(TrackError::Order));
        assert_eq!(t.finish(), want, "{} {anchors:?}", c.name);
    }
    // Told late or out of order.
    let (w, h) = (a.film.w, a.film.h);
    let mut t = Track::open(w, h).unwrap();
    assert_eq!(t.forward(0, &fa[0]), Err(TrackError::Anchor));
    t.anchor(2, a.film.rect(2)).unwrap();
    assert_eq!(t.anchor(2, a.film.rect(2)), Err(TrackError::Anchor));
    t.forward(2, &fa[2]).unwrap();
    assert_eq!(t.anchor(1, a.film.rect(1)), Err(TrackError::Anchor));
    assert_eq!(t.cut(2), Err(TrackError::Order));
    t.cut(3).unwrap();
    assert!(Track::open(8, 100).is_err());
    let small = Rect {
        w: 0.001,
        ..a.film.rect(5)
    };
    assert!(matches!(
        t.anchor(5, small),
        Err(TrackError::Box {
            frame: 5,
            why: BoxError::Small
        })
    ));
}

/// The same numbers on every platform: every sample of both films, bit for bit, hashed.
/// Recorded on macOS (ARM); CI runs it on Linux (x86).
#[test]
fn same_numbers_on_every_platform() {
    let mut bytes = Vec::new();
    for (_, _, _, out) in acceptance() {
        for s in out {
            bytes.push(s.state as u8);
            let r = s.rect.map_or([0.0; 4], |r| [r.x, r.y, r.w, r.h]);
            for v in r.into_iter().chain([s.sure]) {
                bytes.extend(v.to_bits().to_le_bytes());
            }
        }
    }
    assert_eq!(
        cinecut_model::project::fnv1a64(&bytes),
        0x951e_10d9_ba7b_6c9f
    );
}
