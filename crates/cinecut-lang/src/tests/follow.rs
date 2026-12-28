//! Following an object in scripts (D67): `follow()`, its notes and what the project keeps, the
//! members an effect reads, `| smooth()`, and what is refused.

use super::*;
use crate::fx::{Effect, Files, Mask, Stage};
use cinecut_model::follow::Seen;
use cinecut_model::fx::FollowArg;

const CITY: &str =
    "project(\"F\", fps=30, size=(1280,720))\ncity = load(\"city.mp4\")\nsea = load(\"sea.mp4\")\n";

/// The first example of the topic: a face hidden, the whole picture where it has no place.
const HIDE: &str = r#"
effect hide(obj, grow=1.5) {
  picture
  picture | pixelate(h * 0.03) | mask("""<svg viewBox="0 0 {w} {h}">{if obj.seen}<ellipse cx="{w * obj.x}" cy="{h * obj.y}" rx="{w * obj.w * grow / 2}" ry="{h * obj.h * grow / 2}" fill="white"/>{else}<rect width="{w}" height="{h}" fill="white"/>{end}</svg>""")
}
"#;

fn eval_with(base: &Project, src: &str, host: &mut FakeHost) -> Result<Outcome, String> {
    eval_source(base, src, host)
}

fn face() -> String {
    format!("{CITY}face = follow(city, box=(0.3, 0.5, 0.1, 0.2), at=3s, from=2s, to=10s)\n")
}

/// The mask drawn on frame `k` of the effect on clip `id`.
fn mask_at(p: &Project, id: &str, k: i64) -> String {
    let c = &p.clips[id];
    let placed = cinecut_model::plan::effects_of(p, c);
    let u = &placed[0];
    let e = Effect::compile(&p.effects[&u.effect].source, &Files::default()).unwrap();
    let fps = p.settings.fps;
    let stage = Stage {
        width: p.settings.width,
        height: p.settings.height,
        fps,
        frames: c.frames(fps),
    };
    let b = e.bind(&u.args, stage).unwrap();
    let layers = b.frame(fps.frames_to_time(k), &Mono).unwrap();
    let mask = (layers.iter().flat_map(|l| &l.ops)).find_map(|op| match op {
        crate::fx::LayerOp::Mask(Mask::Drawing { drawn, .. }) => Some(drawn.svg.clone()),
        _ => None,
    });
    mask.unwrap()
}

/// The number in `name="…"` of `svg`.
fn attr(svg: &str, name: &str) -> f64 {
    let at = svg.find(&format!(" {name}=\"")).unwrap() + name.len() + 3;
    let end = at + svg[at..].find('"').unwrap();
    svg[at..end].parse().unwrap()
}

/// A place as the project keeps it: in 1/16384 of the picture.
fn q(v: f64) -> f64 {
    (v * 16384.0).round() / 16384.0
}

#[test]
fn a_follow_is_kept_with_its_notes_and_run_again_only_when_its_definition_changes() {
    let mut host = FakeHost::new();
    let out = eval_with(&Project::new("t"), &face(), &mut host).unwrap();
    let f = &out.project.follows["face"];
    assert_eq!(
        (f.asset.as_str(), f.from, f.to),
        ("city", Time::from_secs(2), Time::from_secs(10))
    );
    assert_eq!(f.boxes.len(), 1);
    assert_eq!(f.places.len(), 240);
    assert_eq!(host.follows, 1);
    assert_eq!(
        out.notes,
        [
            "follow face: city 2-10s, 240 frames at 640 px: followed 2-5s, 5.6-10s; lost 5-5.6s.",
            "At 8-8.5s it looks less like the box given: check these frames (watch target=\"face\")."
        ]
    );
    assert_eq!(out.project.format_version(), 5);
    // The same script again: the places are kept, nothing runs.
    let again = eval_with(&out.project, &face(), &mut host).unwrap();
    assert_eq!(host.follows, 1);
    assert_eq!(again.project.follows, out.project.follows);
    // A second box (a correction) and a narrower range run it again, once: a follow runs when
    // an effect is given it or the script ends. The boxes stay in order.
    let more = eval_with(
        &out.project,
        "face = follow(face, box=(0.45, 0.5, 0.1, 0.2), at=9s)\nface = follow(face, from=2.5s)",
        &mut host,
    )
    .unwrap();
    assert_eq!(host.follows, 2);
    // Its notes come once, for what the script made of it last.
    let said: Vec<&String> = (more.notes.iter())
        .filter(|n| n.starts_with("follow face:"))
        .collect();
    assert_eq!(
        said,
        ["follow face: city 2.5-10s, 225 frames at 640 px: followed 2.5-5s, 5.6-10s; lost 5-5.6s."]
    );
    assert_eq!(more.follows, ["face"]);
    let f = &more.project.follows["face"];
    assert_eq!(f.from, Time::from_millis(2500));
    let at: Vec<Time> = f.boxes.iter().map(|b| b.at).collect();
    assert_eq!(at, [Time::from_secs(3), Time::from_secs(9)]);
    // A box at the same time replaces the one there.
    let swap = eval_with(
        &more.project,
        "face = follow(face, box=(0.31, 0.5, 0.1, 0.2), at=3s)",
        &mut host,
    )
    .unwrap();
    let f = &swap.project.follows["face"];
    assert_eq!((f.boxes.len(), f.boxes[0].rect[0]), (2, 0.31));
    // Given to an effect, it runs there; a box added after that runs it again at the end.
    let n = host.follows;
    eval_with(
        &swap.project,
        &format!(
            "{HIDE}face = follow(face, box=(0.4, 0.5, 0.1, 0.2), at=6s)\nx = city | trim(4s, 9s) | hide(obj=face)\nface = follow(face, box=(0.5, 0.5, 0.1, 0.2), at=7s)"
        ),
        &mut host,
    )
    .unwrap();
    assert_eq!(host.follows, n + 2);
    // From a clip: its source range.
    let clip = eval_with(
        &Project::new("t"),
        &format!(
            "{CITY}c = city | trim(4s, 7s)\nball = follow(c, box=(0.5, 0.5, 0.1, 0.1), at=4.5s)"
        ),
        &mut host,
    )
    .unwrap();
    let f = &clip.project.follows["ball"];
    assert_eq!((f.from, f.to), (Time::from_secs(4), Time::from_secs(7)));
}

#[test]
fn a_follow_that_cannot_be_made_is_refused_with_its_reason() {
    let err = |src: &str| {
        run(&format!("{CITY}{src}"))
            .err()
            .unwrap_or_else(|| panic!("{src} passed"))
    };
    for (src, want) in [
        (
            "follow(city, box=(0.5, 0.5, 0.1, 0.1), at=3s, from=2s, to=4s)",
            "needs a name",
        ),
        (
            "f = follow(city, box=(0.5, 0.5, 0.1, 0.1), at=3s)",
            "needs from= and to=",
        ),
        (
            "f = follow(city, box=(0.5, 0.5, 0.1, 0.1), at=3s, from=2s, to=30s)",
            "runs 0-20s",
        ),
        (
            "f = follow(city, box=(0.5, 0.5, 0.1, 0.1), at=5s, from=2s, to=4s)",
            "at=5s lies outside 2s-4s: at is source time, like trim",
        ),
        (
            "c = city | trim(4s, 7s) | speed(2)\nf = follow(c, box=(0.5, 0.5, 0.1, 0.1), at=0.5s)",
            "at=0.5s lies outside 4s-7s: at is source time, like trim; 0.5s into the clip shows source 5s (watch target=<clip> gives both",
        ),
        (
            "f = follow(city, box=(0.5, 0.5, 0.1), at=3s, from=2s, to=4s)",
            "box must be (x, y, w, h)",
        ),
        (
            "f = follow(city, at=3s, from=2s, to=4s)",
            "at= goes with box=",
        ),
        ("f = follow(city, from=2s, to=4s)", "needs box="),
        (
            "f = follow(city, box=(0.5, 0.5, 0.001, 0.1), at=3s, from=2s, to=4s)",
            "too small",
        ),
        (
            "f = follow(sea | trim(1s, 2s) | volume(-3db), box=(0.5, 0.5, 0.1, 0.1), at=1.5s, wrong=1)",
            "no argument 'wrong'",
        ),
        (
            "c = city | trim(1s, 2s)\nc = follow(city, box=(0.5, 0.5, 0.1, 0.1), at=1.5s, from=1s, to=2s)",
            "already names something else",
        ),
        (
            "f = follow(city, box=(0.5, 0.5, 0.1, 0.1), at=3s, from=2s, to=4s)\nf = follow(f | smooth(1s), box=(0.5, 0.5, 0.1, 0.1), at=3s)",
            "smoothed follow",
        ),
        (
            "f = follow(city, box=(0.5, 0.5, 0.1, 0.1), at=3s, from=2s, to=4s)\ng = f",
            "already has a name",
        ),
        (
            "f = follow(city, box=(0.5, 0.5, 0.1, 0.1), at=3s, from=2s, to=4s)\nf.x",
            "inside effects",
        ),
        (
            "f = follow(city, box=(0.5, 0.5, 0.1, 0.1), at=3s, from=2s, to=4s)\nc = f | trim(1s, 2s)",
            "takes | smooth(d)",
        ),
        ("c = city | smooth(1s)", "smooths a follow"),
        (
            "f = follow(city, box=(0.5, 0.5, 0.1, 0.1), at=3s, from=2s, to=4s)\ng = f | smooth(0s)",
            "over 0 and up to 10s",
        ),
    ] {
        let e = err(src);
        assert!(e.contains(want), "{src}: {e}");
    }
}

#[test]
fn an_effect_reads_where_the_object_is_at_each_frame_of_its_clip() {
    let src = format!(
        "{}{HIDE}walk = city | trim(4s, 7s) | hide(obj=face)\ntimeline(walk)\n",
        face()
    );
    let out = run(&src).unwrap();
    let p = &out.project;
    let u = &p.clips["walk"].fx[0];
    assert_eq!(u.args["obj"], FxValue::Follow(FollowArg::new("face", None)));
    assert_eq!(p.effects["hide"].source.lines().count(), 4);
    // Frame 0 shows source 4s: x = 0.2 + 0.03 * 4 = 0.32 of 1280 (the picture fills the frame),
    // the size grown by half.
    let m = mask_at(p, "walk", 0);
    let near = |a: f64, b: f64| (a - b).abs() < 1e-3;
    assert!(near(attr(&m, "cx"), 1280.0 * q(0.32)), "{m}");
    assert!(near(attr(&m, "cy"), 360.0), "{m}");
    assert!(near(attr(&m, "rx"), 1280.0 * q(0.1) * 0.75), "{m}");
    assert!(near(attr(&m, "ry"), 720.0 * q(0.2) * 0.75), "{m}");
    // Frame 33 shows source 5.1s, where the object is lost: the whole picture is hidden.
    let m = mask_at(p, "walk", 33);
    assert!(m.contains(r#"<rect width="1280" height="720""#), "{m}");
    // Smoothed: a steady motion stays where it is.
    let out = run(&format!(
        "{}{HIDE}walk = city | trim(3s, 4s) | hide(obj=face | smooth(0.5s))\ntimeline(walk)\n",
        face()
    ))
    .unwrap();
    let u = &out.project.clips["walk"].fx[0];
    assert_eq!(
        u.args["obj"],
        FxValue::Follow(FollowArg::new("face", Some(Time::from_millis(500))))
    );
    let m = mask_at(&out.project, "walk", 15);
    // Source 3.5s: 0.2 + 0.105 = 0.305 of 1280.
    assert!((attr(&m, "cx") - 1280.0 * 0.305).abs() < 0.05, "{m}");
    // The project writes the follow by its name, and keeps its places packed.
    let json: String = out.project.to_json().split_whitespace().collect();
    assert!(
        json.contains(r#""obj":{"type":"follow","value":{"name":"face","smooth":352800000}}"#),
        "{json}"
    );
    assert!(json.contains(r#""places":""#));
}

#[test]
fn members_are_read_only_of_a_parameter_given_a_follow() {
    let err = |body: &str| {
        let src = format!(
            "{}effect e(obj, k=1) {{\n  picture | opacity(k)\n{body}\n}}\nwalk = city | trim(4s, 7s) | e(obj=face)\n",
            face()
        );
        run(&src).err().unwrap_or_else(|| panic!("{body} passed"))
    };
    for (body, want) in [
        ("  picture | opacity(obj.z)", "no member 'z'"),
        (
            "  picture | opacity(obj)",
            "obj takes a value, got follow 'face'",
        ),
        ("  picture | opacity(obj + obj.x)", "it is a follow"),
        ("  picture | opacity(obj.x + obj)", "'obj' is a follow"),
        (
            "  picture | opacity(k.x + obj.x)",
            "has a default (a number), so it is not a follow",
        ),
        ("  picture | opacity(t.x + obj.x)", "not a parameter"),
        (
            "  a = obj.x\n  picture | opacity(b.x + a)",
            "unknown name 'b'",
        ),
    ] {
        let e = err(body);
        assert!(e.contains(want), "{body}: {e}");
    }
    // A follow given to a parameter that is not read by members.
    let src = format!(
        "{}effect e(k=1) {{\n  picture | opacity(k)\n}}\nwalk = city | trim(4s, 7s) | e(k=face)\n",
        face()
    );
    let e = run(&src).unwrap_err();
    assert!(e.contains("got follow 'face'"), "{e}");
    // The follows of another source, and of what has no source frames, are refused.
    let src = format!(
        "{}{HIDE}walk = sea | trim(4s, 7s) | hide(obj=face)\n",
        face()
    );
    let e = run(&src).unwrap_err();
    assert!(
        e.contains("'face' follows 'city', and the clip shows 'sea'"),
        "{e}"
    );
    let src = format!(
        "{}effect tag(obj) {{\n  draw(\"<svg><text x='{{obj.x}}'>a</text></svg>\")\n}}\nc = tag(obj=face, dur=2s)\n",
        face()
    );
    let e = run(&src).unwrap_err();
    assert!(e.contains("has no source frames to follow 'face'"), "{e}");
    let src = format!(
        "{}c = draw(\"<svg><text>{{n.x}}</text></svg>\", n=face, dur=2s)\n",
        face()
    );
    let e = run(&src).unwrap_err();
    assert!(e.contains("a drawing has no source frames"), "{e}");
}

#[test]
fn a_follow_in_use_is_not_deleted() {
    let src = format!(
        "{}{HIDE}walk = city | trim(4s, 7s) | hide(obj=face)\ntimeline(walk)\n",
        face()
    );
    let out = run(&src).unwrap();
    let mut host = FakeHost::new();
    let e = eval_with(&out.project, "del(\"face\")", &mut host).unwrap_err();
    assert!(
        e.contains("follow 'face' is given to effects on clips walk (hide)"),
        "{e}"
    );
    let e = eval_with(&out.project, "del(\"city\")", &mut host).unwrap_err();
    assert!(e.contains("used by clips"), "{e}");
    let gone = eval_with(
        &out.project,
        "walk = walk | remove_effects(\"hide\")\ndel(face)",
        &mut host,
    )
    .unwrap();
    assert!(gone.project.follows.is_empty());
    assert_eq!(gone.project.format_version(), 2);
    // The words of follows stay free as names in old scripts.
    run("follow = 3\nsmooth = 2").unwrap();
    assert!(Seen::Lost.rect().is_none());
}

#[test]
fn lint_names_where_clips_show_frames_without_a_place_and_where_to_look() {
    let src = format!(
        "{}{HIDE}walk = city | trim(4s, 9s) | hide(obj=face)\nearly = city | trim(0s, 3s) | speed(2) | hide(obj=face)\ntimeline(walk, early)\n",
        face()
    );
    let mut p = run(&src).unwrap().project;
    let said = |p: &Project| -> Vec<String> {
        let mut said: Vec<String> = (cinecut_model::validate::validate(p).into_iter())
            .filter(|d| d.code.contains("FOLLOW"))
            .map(|d| d.to_string())
            .collect();
        said.sort();
        said
    };
    assert_eq!(
        said(&p),
        [
            "INFO FOLLOW_CHECK walk [00:04.000..00:04.500]: hide(obj=face): at 00:04.000-00:04.500 (city 8-8.5s) it looks less like the box given: check these frames (watch target=\"face\")",
            "WARN FOLLOW_LOST early [00:05.000..00:06.000]: hide(obj=face) has no place where it is beyond its range at 00:05.000-00:06.000 (city 0-2s)",
            "WARN FOLLOW_LOST walk [00:01.000..00:01.600]: hide(obj=face) has no place where it is lost at 00:01.000-00:01.600 (city 5-5.6s)",
        ]
    );
    // Another file at the path: nothing is drawn with the old places.
    p.assets.get_mut("city").unwrap().fingerprint = "fp-other".into();
    let bad = said(&p);
    assert_eq!(bad.len(), 2, "{bad:?}");
    assert!(
        bad[0].starts_with("ERROR BAD_FOLLOW early: hide(obj=face): the file of 'city' changed since 'face' was followed"),
        "{bad:?}"
    );
    let placed = cinecut_model::plan::effects_of(&p, &p.clips["walk"]);
    assert_eq!(
        placed[0].args["obj"]
            .follow()
            .and_then(|f| f.places.as_ref()),
        None
    );
    // Followed again: clean.
    let mut host = FakeHost::new();
    let again = eval_with(&p, "face = follow(face)", &mut host).unwrap();
    assert_eq!(host.follows, 1);
    assert!(
        said(&again.project)
            .iter()
            .all(|d| !d.contains("BAD_FOLLOW"))
    );
    // A project file changed by other means: the clip shows another source, the follow is
    // gone, or its source is.
    let mut p = again.project.clone();
    p.clips.get_mut("walk").unwrap().asset = "sea".into();
    assert!(
        said(&p).contains(
            &"ERROR BAD_FOLLOW walk: hide(obj=face): 'face' follows 'city', and the clip shows 'sea'"
                .to_string()
        ),
        "{:?}",
        said(&p)
    );
    p.follows.clear();
    assert!(
        said(&p).contains(
            &"ERROR BAD_FOLLOW early: hide(obj=face): there is no follow 'face'".to_string()
        ),
        "{:?}",
        said(&p)
    );
    let mut p = again.project.clone();
    p.assets.remove("city");
    assert!(
        said(&p).contains(
            &"ERROR BAD_FOLLOW face: follow 'face' follows 'city', which is not in the project"
                .to_string()
        ),
        "{:?}",
        said(&p)
    );
}
