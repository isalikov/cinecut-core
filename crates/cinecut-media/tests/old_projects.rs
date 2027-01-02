//! A film made with 0.5.0 renders as it did then. Recorded are the FFmpeg arguments of its
//! picture and sound runs, not pictures: the same arguments give the same pixels and samples on
//! any FFmpeg version, and a difference shows which filter changed. Nothing here runs FFmpeg or
//! opens a file, and every path is made up, so the text is the same on every machine.
//!
//! `data/film-0.5.0.runs.txt` was recorded with commit d9fcd80 and replaced eight times after
//! 0.6.0: when overlays and titles were put on whole frames (they flashed at cuts at 59.94 fps),
//! when the growing logo ("mark", with scale keys) was blended in 4:2:0, `format=yuv420` in its
//! six `overlay` lines (with the transitions on V1, FFmpeg 9 blended it in 4:4:4 and held it at
//! its first size), when footage at another constant rate (the 30 fps logo in the 29.97 fps
//! film) started decoding near a range instead of from the item's start (P13.1, D56): the same
//! frames, other arguments in the ranges' picture runs only, when the sound of a V1 clip was
//! timed by counting its samples (`asetpts=round(N/SR/TB)`): the same samples, and FFmpeg before 9 no
//! longer refuses a film with a clip from after the end of its source's sound, and when every read
//! of a source's sound was placed by its timestamps (`aresample=48000:first_pts=0`), A2..A9 were
//! read from half a second before their in points as V1 is, and sound read from its source's start
//! was no longer sought (D61): the sound runs only; and when every look was baked exactly, as a
//! table per channel, a cube of saturation and the LUT on its own grid instead of one cube of 33³
//! points (D69): the looks' filters only; when BT.601 footage was converted exactly (D70); and when
//! the growing logo was placed by the painter (D76), its frame read from a file like a title. A change that is meant to alter how existing films look
//! replaces it with the file named in the failure; nothing else does.

use cinecut_media::Profile;
use cinecut_media::painted::{At, PaintedFiles};
use cinecut_media::render::{
    LookFiles, TitleImage, compile_part_picture_painted, compile_part_sound,
};
use cinecut_model::Project;
use cinecut_model::duck::duck_keys;
use cinecut_model::plan::{Master, RenderPlan, plan};
use cinecut_model::time::Time;
use cinecut_perception::look::{Stage, stages};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Uses everything 0.5.0 had; described in `cinecut-model/tests/old_projects.rs`.
const FILM: &str = include_str!("../../cinecut-model/tests/data/film-0.5.0.cinecut");
const RUNS: &str = include_str!("data/film-0.5.0.runs.txt");

/// The plan as the engine passes it to a render: what it measures in the sound (levels, where
/// V1 is heard, the loudness of the mix) is fixed here.
fn planned(p: &Project, range: Option<(i64, i64)>) -> RenderPlan {
    let mut plan = plan(p, range).expect("the film plans");
    let level = |clip: &str| match clip {
        "reply" => Some(4.25),
        "wind" => Some(-6.5),
        _ => None,
    };
    for s in &mut plan.segments {
        if let Some(g) = s.clip.as_deref().and_then(level) {
            s.gain_db = g;
        }
    }
    let heard = [(400, 2900), (8600, 12_050), (16_000, 17_200)];
    for l in &mut plan.audio_layers {
        if let Some(g) = level(&l.clip) {
            l.gain_db = g;
        }
        let Some(duck) = &p.clips[&l.clip].duck else {
            continue;
        };
        let bed = p.audio_layout().into_iter().find(|x| x.clip == l.clip);
        let (start, end) = bed.map(|x| (x.start, x.end)).expect("the bed is placed");
        let local = heard.map(|(a, b)| {
            let at = |ms| Time::from_millis(ms).saturating_sub(start);
            (at(a), at(b))
        });
        let len = end.saturating_sub(start);
        l.volume_keys =
            duck_keys(l.gain_db, &l.volume_keys, &local, duck, len).expect("ducking keys");
    }
    plan.master = Some(Master {
        gain_db: 3.375,
        limit_db: -1.0,
    });
    plan
}

/// The files a render writes first: one image per title, one file per stage of each look (a
/// table, a cube of saturation, the LUT; `perception::look::stages`), named after what it does.
fn made_up_files(plan: &RenderPlan) -> (Vec<TitleImage>, LookFiles) {
    let titles = plan.titles.iter().enumerate().map(|(j, t)| TitleImage {
        path: PathBuf::from(format!("/titles/{}.png", t.id)),
        x: 100 + j as i64,
        y: 200 - j as i64,
    });
    let mut looks = LookFiles::new();
    for l in (plan.segments.iter().filter_map(|s| s.look.as_ref()))
        .chain(plan.overlays.iter().filter_map(|o| o.look.as_ref()))
        .chain(plan.look.as_ref())
    {
        // The LUTs are made up too: each a 3D cube, applied on its own grid.
        let grade = stages(&l.grade, None);
        let kinds = (grade.iter().map(Stage::is_table)).chain(l.lut.as_ref().map(|_| false));
        let files = kinds.enumerate().map(|(k, table)| {
            let name = match k {
                0 => format!("/looks/{}.cube", l.key()),
                k => format!("/looks/{}.{k}.cube", l.key()),
            };
            (PathBuf::from(name), table)
        });
        looks.insert(l.key(), files.collect());
    }
    (titles.collect(), looks)
}

/// One argument per line, and one filter chain per line of the graph.
fn written(what: &str, args: &[OsString]) -> String {
    let lines: Vec<String> = args
        .iter()
        .map(|a| a.to_str().expect("text").replace(';', ";\n    "))
        .collect();
    format!("== {what}\n{}\n\n", lines.join("\n"))
}

/// The ranges below cut where their names say, so the recorded runs cover those cases.
#[test]
fn the_recorded_ranges_cut_into_a_dissolve_a_wipe_and_a_sped_clip() {
    let p = Project::from_json(FILM).unwrap();
    let r = plan(&p, Some((80, 474))).unwrap();
    assert_eq!((r.pre_roll, r.post_roll), (5, 5));
    let r = plan(&p, Some((100, 110))).unwrap();
    let skips: Vec<(Option<&str>, i64)> = r
        .segments
        .iter()
        .map(|s| (s.clip.as_deref(), s.skip))
        .collect();
    assert_eq!(skips, [(Some("street"), 25)]);
}

#[test]
fn an_old_film_gives_the_same_ffmpeg_runs() {
    let p = Project::from_json(FILM).unwrap();
    let mut got = String::new();
    for (name, range) in [
        ("whole", None),
        // Starts inside a dissolve and ends inside a wipe.
        ("frames 80..474", Some((80, 474))),
        // Inside a sped clip: decoded from its start.
        ("frames 100..110", Some((100, 110))),
    ] {
        let plan = planned(&p, range);
        let (titles, looks) = made_up_files(&plan);
        let painted: PaintedFiles = (plan.overlays.iter().enumerate())
            .filter(|(_, o)| o.paint.is_some())
            .map(|(j, o)| (At::Overlay(j), format!("/painted/{}.mkv", o.clip).into()))
            .collect();
        for profile in [Profile::Preview, Profile::Final] {
            let out = Path::new("/out/part.mp4");
            let args = compile_part_picture_painted(
                &plan, profile, "libx264", out, &titles, &looks, &painted,
            )
            .unwrap();
            got.push_str(&written(&format!("picture, {profile:?}, {name}"), &args));
        }
        let args = compile_part_sound(&plan, Path::new("/out/part.wav")).unwrap();
        got.push_str(&written(&format!("sound, {name}"), &args));
    }
    let recorded = RUNS.replace("\r\n", "\n");
    if got != recorded {
        let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("film-0.5.0.runs.txt");
        std::fs::write(&file, &got).unwrap();
        let (mut was, mut is) = (recorded.lines(), got.lines());
        let mut n = 1;
        let (was, is) = loop {
            match (was.next(), is.next()) {
                (a, b) if a != b => break (a, b),
                _ => n += 1,
            }
        };
        panic!(
            "films made with 0.5.0 would render differently, from line {n}:\n  was {was:?}\n  is  {is:?}\nall of it: {}",
            file.display()
        );
    }
}
