//! cinecut-lang: the Cine-Pipe editing language.
//!
//! `lexer` -> `parser` (AST with source locations) -> `eval` (validated execution against a
//! working copy of a project). Evaluation is pure apart from the `Host` trait, through which
//! the engine imports media and serves indexed analysis. There is no shell, file write or
//! network access in the language.

pub mod ast;
pub mod error;
pub mod eval;
pub mod fx;
pub mod lexer;
pub mod parser;

pub use error::LangError;
pub use eval::{Host, Outcome, TextFile, is_assignable};

use cinecut_model::Project;

/// Parse and evaluate `src` against `base`. Errors are rendered with line, column and a caret.
pub fn eval_source(base: &Project, src: &str, host: &mut dyn Host) -> Result<Outcome, String> {
    let program = parser::parse(src).map_err(|e| e.render(src))?;
    eval::eval_program_in(base, &program, src, host).map_err(|e| e.render(src))
}

/// Parse a time argument as used by tools and the CLI: `12.4s`, `500ms`, `48f` (frames at
/// `fps`), `1.5min`, `01:15.5` / `1:02:03.5`, or a bare number of seconds.
pub fn parse_time(text: &str, fps: cinecut_model::Rate) -> Result<cinecut_model::Time, String> {
    use cinecut_model::Time;
    let t = text.trim();
    if t.contains(':') {
        return eval::parse_clock(t);
    }
    let split = t.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let num = num.trim();
    let secs = |n: &str| Time::parse_secs(n).map_err(|e| e.0);
    match unit.trim().to_ascii_lowercase().as_str() {
        "" | "s" => secs(num),
        "ms" => Ok(Time(
            cinecut_model::time::div_round(secs(num)?.0 as i128, 1000) as i64,
        )),
        "min" | "m" => secs(num)?
            .0
            .checked_mul(60)
            .map(Time)
            .ok_or_else(|| "time out of range".to_string()),
        "f" => num
            .parse::<i64>()
            .map(|n| fps.frames_to_time(n))
            .map_err(|_| format!("invalid frame count '{t}' (frames must be whole numbers)")),
        other => Err(format!(
            "unknown time unit '{other}' in '{t}' (use s, ms, f, min or MM:SS.mmm)"
        )),
    }
}

/// Compact language reference (shown in the MCP `eval` tool description and `cinecut-core spec`).
pub const SPEC: &str = r#"One statement per line; # comments; a leading | continues a line.
Time: 2.5s 500ms 48f (frames) 1.5min 01:15.5; bare numbers = seconds; ranges [from,to).
a = load("a.mp4"|"b.jpg")   import
c = a | trim(from, to)   source time; trim(from, dur=3s); on a clip: clip-relative
c = a | shot(3)   needs watch mode="shots"
c = a | phrase("lazy dog", n=2)   spoken words (needs a transcript)
| mute | loudness(-21) | volume(-6db|keys=[(0s,-20db),(2s,0db)]) | fade_in(0.5s) | fade_out(1s) (picture+sound) | speed(2) | freeze(at=3s,dur=1s) | trim_in(+0.5s) | trim_out(-1s) | grade(exposure=1) | lut("x.cube") | deflicker()
timeline(c1, gap(1s), c2, dissolve(0.5s), c3)   set V1 (asset = whole file); append(c3) insert(c, after=|before=|at=N) remove(c|N) split(c, at=1s) roll(a, b, 5f) slip(c, 5f)
s = sequence(a, b)   nested V1 clip
pip = place(c | transform(scale=0.4, pos=(0.75,0.25)), at=1s, track="V2")   on V2..V9; scale/pos/opacity take keys
bed = music(song, at=2s, duck=-12db)   on A2..A9
t = title("Hi", at=2s, dur=3s, fade=0.3s)   text on T1
subtitles("x.srt"|from=a)   burned-in cues
annotate(a, from, to, "text", tags=[...])   annotate(c, "text")
marker(12s, "drop")   later: at=marker("drop")
project("Name", fps=30, size=(1920,1080), loudness=-14)   del("name")
dur(x) shots(a) beat(bed, 4) bar(bed, 2); t0 = 12.4s persists
Reassigning a name updates it. V1 is magnetic: clips butt together, gap() is black+silence, dissolve(d)/dip/wipe/slide overlap by d; V2+, A2+, T1 are positioned; at=start(c)+1s follows c (also end(c); end(): film's end). Topics: time lint watch annotations audio transitions speech titles subtitles overlays editing color follow effects (draw, effect) export limits"#;

/// Progressive documentation topics, by their names and by the words agents look for: every
/// function and operation of the language is one of them (a test holds that).
pub fn topic(name: &str) -> Option<&'static str> {
    let name = name.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    Some(match name.as_str() {
        "time" | "speed" | "freeze" | "slow_motion" | "slowmo" | "ramp" | "min" | "max" | "dur" => {
            TOPIC_TIME
        }
        "lint" | "lint_policy" | "errors" => TOPIC_LINT,
        "watch" | "proxy" | "proxies" | "sheet" | "frames" | "shot" | "shots" => TOPIC_WATCH,
        "annotations" | "annotate" | "notes" => TOPIC_ANNOTATIONS,
        "audio" | "music" | "sound" | "loudness" | "volume" | "mute" | "duck" | "ducking"
        | "beat" | "beats" | "bar" | "bars" | "fade" | "fades" | "fade_in" | "fade_out"
        | "remove_music" => TOPIC_AUDIO,
        "transitions" | "transition" | "dissolve" | "crossfade" | "dip" | "wipe" | "slide" => {
            TOPIC_TRANSITIONS
        }
        "speech" | "transcript" | "transcripts" | "phrase" | "search" => TOPIC_SPEECH,
        "titles" | "title" | "text" | "remove_title" => TOPIC_TITLES,
        "subtitles" | "subtitle" | "srt" | "captions" | "caption" | "remove_subtitles" => {
            TOPIC_SUBTITLES
        }
        "overlays" | "overlay" | "place" | "transform" | "pip" | "picture_in_picture" | "logo"
        | "watermark" | "zoom" | "ken_burns" | "crop" | "scale" | "fill" | "vertical" => {
            TOPIC_OVERLAYS
        }
        "editing" | "edit" | "split" | "picture" | "pictures" | "photo" | "photos" | "image"
        | "still" | "slideshow" | "load" | "trim" | "trim_in" | "trim_out" | "roll" | "slip"
        | "timeline" | "append" | "insert" | "remove" | "del" | "gap" | "sequence"
        | "sequences" | "marker" | "markers" | "remove_markers" | "start" | "end" | "project"
        | "undo" | "redo" | "checkpoint" | "tx" => TOPIC_EDITING,
        "color" | "colour" | "colors" | "colours" | "grade" | "lut" | "hdr" | "curves"
        | "deflicker" | "flicker" => TOPIC_COLOR,
        "effects" | "effect" | "draw" | "drawing" | "drawings" | "fx" | "svg" | "font"
        | "import" | "packs" | "mask" | "blur" | "split_screen" | "remove_effects" => TOPIC_EFFECTS,
        "follow" | "track" | "tracking" | "face" | "faces" | "smooth" | "label" => TOPIC_FOLLOW,
        "export" | "exports" | "render" | "preview" | "mp4" | "codec" | "otio" | "edl"
        | "fcpxml" | "thumbnail" => TOPIC_EXPORT,
        "limits" | "limit" | "limitations" | "stabilize" | "reverse" | "chroma_key"
        | "green_screen" | "keying" | "denoise" | "noise" | "equalizer" | "eq" | "reverb"
        | "voice_over" | "sync" | "gif" | "h265" | "hevc" | "prores" | "bitrate" => TOPIC_LIMITS,
        _ => return None,
    })
}

pub const TOPICS: &[&str] = &[
    "time",
    "lint",
    "watch",
    "annotations",
    "audio",
    "transitions",
    "speech",
    "titles",
    "subtitles",
    "overlays",
    "editing",
    "color",
    "effects",
    "follow",
    "export",
    "limits",
];

const TOPIC_EXPORT: &str = r#"Export: files made from the timeline (export kind=..., out=...; from=, to= render a part of it)
- final: an MP4 in the project's size and rate (project(size=(1920,1080), fps=30)): H.264, 8-bit SDR BT.709, with stereo AAC. Quality is fixed: there is no choice of codec, bitrate or container. It is checked against the plan (frames, duration, sound) before it gets its name; unchanged parts come from a cache. preview: the same cut at 640 px, fast.
- eval and inspect q=status say whether the last whole export shows the current edit: fresh, or stale (export again).
- subtitles (.srt, .vtt): the cues, also those with burn=false. project (.cinecut): the project itself.
- For another editor: otio (OpenTimelineIO), fcpxml (FCPXML 1.10), edl (CMX3600). They refer to the source files and hold no rendered picture, so what Cinecut computes is not in them: check the cut there, or give the MP4 along.
  otio: V1, overlay and audio tracks, gaps, dissolves, markers, speed; a clip's grade when it is exactly an ASC CDL. Titles, fades, levels, transforms and effects only as Cinecut's own metadata, which other programs ignore.
  fcpxml: V1, overlays and audio on lanes, dissolves, markers, speed with ramps and freezes. Not fades, levels, transforms, grades, effects, titles, subtitles.
  edl: V1 and the sound of A2, cuts, dissolves, one speed a clip; grades that are an ASC CDL. Nothing else.
  edl and fcpxml write every transition as a dissolve of its length; otio keeps the kind of a dip, wipe or slide and writes one drawn by an effect as a dissolve. otio and edl were read back with OpenTimelineIO, fcpxml with its adapter; none was opened in an editing program, so say so when you hand one over. By what their makers say, Final Cut Pro takes fcpxml, DaVinci Resolve otio, fcpxml and edl, and current Premiere Pro otio.
- A still of the film: watch target="timeline" mode="frames" times=[...] format="png" gives frames of up to 640 px with a label on them; there is no export of a clean still.
- What no kind gives (sound alone, GIF, other codecs): topic limits."#;

const TOPIC_LIMITS: &str = r#"What Cinecut does not do. Tell the user instead of imitating it; another program can often make a file that load() then takes.
- Picture: no keying (chroma key, green screen), stabilizing, noise or grain reduction, playing backwards, new in-between frames for slow motion (frames repeat), grading by hue or brightness alone (a mask limits a grade to a place, topic effects). It does not find faces or things by itself: give follow() a box on one frame.
- Sound: no noise or hiss removal, equalizer, compressor, reverb, choice of one channel, or sync of a separate recorder (place its sound by hand: mute the clip and music(rec, at=..., volume=0db)). There are volume and its keys, fades, loudness, ducking, and a peak limiter with a loudness target.
- Making material: it generates no video, pictures, voice-over or music, and downloads nothing. Drawings are the SVG you write. Speech is only recognised where inspect q=doctor shows a transcription backend.
- Output: video only as SDR H.264 MP4 with stereo AAC. No H.265, ProRes, choice of bitrate, HDR, transparent video, GIF, sound alone or clean still. With a shell, FFmpeg can make those from the exported MP4 (not HDR or transparency); Cinecut does not check such files.
- Sources: HDR footage is tone-mapped to SDR, and refused where FFmpeg lacks zscale (inspect q=doctor). GIF, animated WebP and CMYK pictures are refused: convert them first."#;

const TOPIC_TIME: &str = r#"Time semantics
- Canonical time is integer flicks (1/705600000 s): exact for 23.976/24/25/29.97/30/50/59.94/60 fps and 8-192 kHz audio. No floating-point seconds are stored.
- Source time 0 is where a file starts (container start offsets are removed): its first frame, or its sound where that starts first. Sound that starts later than the picture comes after silence.
- All ranges are half-open [from, to). A clip's timeline length is round((to-from)/speed*fps) whole frames, ties to even; the effective source out point is from + speed*frames/fps (speed 1 unless set). With speed keys or freezes, see below.
- 48f means 48 frames at the project frame rate. 01:15.5 is 1 min 15.5 s; 1:02:03 is h:mm:ss.
- Replies give times in seconds, except the asset object (inspect q=asset), which is in flicks as the project file holds it.
- Times add, subtract, multiply and divide by numbers: start(c) + 1s, dur(a) / 2. min(x, y, ...) and max(...) take times or numbers, or one list: max([dur(a), dur(b)]). dur(x) is a length; dur() the film's, at the moment it is computed.
- Sources at a different frame rate are resampled to the project rate (nearest frame); VFR sources likewise.
- Audio sample counts derive from cumulative frame positions, so A/V stay in sync within one sample at any length.
Speed (fast and slow motion): c | speed(2) plays twice as fast, speed(0.5) at half speed (0.1..10; BAD_SPEED otherwise; there is no reverse playback). The factor is an exact ratio (1.25 = 5/4).
- A clip lasts round(source length / speed * fps) frames, ties to even; timeline frame k shows the source frame nearest to src_in + k*speed/fps (at 0.5x a source at the timeline rate shows each frame twice: no frames are made in between). trim/phrase still select source time; fades and dissolves are timeline durations; dur(c) is the timeline length.
- Sound is time-stretched with its pitch kept (FFmpeg atempo, in steps of 0.5..2) and cut to the exact sample count; works on V1, overlay and A2 clips.
- A range render that starts inside a sped clip decodes it from its start (a rate-converted one from near the range, through the same graph), so it shows exactly the frames of the full render.
Speed keys (a ramp: one moment in slow motion): c | speed(keys=[(30.8s, 1), (31s, 0.25), (32s, 0.25), (32.4s, 1)]) changes speed smoothly. Key times are SOURCE times, like trim's (volume and transform keys are clip-local timeline times), so a change stays on its moment when the clip is trimmed, rolled or slipped. Speeds 0.1..10 in steps of 0.001, times increasing, at most 64 keys; the first key's speed holds before it, the last's after it; speed(f) drops the keys.
- Between keys (s0, v0) and (s1, v1) the speed changes with constant acceleration: the stretch lasts 2*(s1-s0)/(v0+v1) of timeline. The map is exact integer arithmetic; frame k shows the source frame nearest to the map's source time at k.
- The sound is stretched by Cinecut, not atempo: pitch kept, 24 ms windows placed by the map, sharp onsets played once and in place (clicks measured within 1.6 ms of the map).
Freeze (a freeze frame): c | freeze(at=12.2s, dur=1.5s) holds the frame the clip shows at source time 12.2 s for 1.5 s more (whole timeline frames), then goes on with the next frame; freeze(dur=2s) holds the last frame. Freezes add up (at most 64), work at any speed and inside a ramp; freeze(false) removes them. A freeze outside the clip's source range does nothing and stays (a trim outward finds it again).
- The sound is silent from the frozen frame until the picture moves on (5 ms ramps outside). Words, subtitles, beat and ducking follow the map; watch target="timeline" labels repeated frames "held".
- split keeps every frame, also inside a ramp or a freeze; trim_in/trim_out/roll/slip amounts are timeline time through the map and never move keys or freezes. A clip with keys or freezes is decoded from its start in ranges and parts.
- Lint: BAD_SPEED, BAD_FREEZE. Observations: c[00:00.000+241f ramp 1x→0.25x→1x], freeze 1.5s@12.2s, 2 freezes 0.7s, +1 outside."#;

const TOPIC_EFFECTS: &str = r##"Drawings and effects: pictures from SVG, and effects written in Cine-Pipe that a clip shows instead of its picture; computed by Cinecut frame by frame (resvg, no browser, no system fonts), the same in previews and exports.
  talk = load("talk.mp4")
  card = draw("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h}" fill="#101820"/><text x="{w / 2}" y="{h / 2}" font-size="{h / 10}" fill="white" text-anchor="middle" opacity="{ramp(t, 0s, 0.5s)}">{title}</text></svg>""", dur=3s, title="Day two")
  effect tag(label="LIVE", color="#e03030") {
    k = ease_out(t, 0s, 0.3s)
    picture
    draw("""<svg viewBox="0 0 {w} {h}"><g opacity="{k}"><rect x="{w * 0.04}" y="{h * 0.05}" width="{w * 0.14}" height="{h * 0.08}" fill="{color}"/><text x="{w * 0.11}" y="{h * 0.105}" font-size="{h * 0.045}" font-weight="700" fill="white" text-anchor="middle">{label}</text></g></svg>""")
  }
  live = talk | trim(2s, 6s) | tag(label="ON AIR")
  timeline(card, live)
draw(svg, dur=, name=value...): a clip without sound over a drawing. svg: inline SVG (starts with "<"; write it in """...""", where nothing is escaped) or the path of an .svg file. dur= is required: a time, or end() / end(c) ± a time to follow the film's or V1 clip c's end through later edits (while the clip shows the whole drawing and is not on V1). Each name given must be used in the template. On V1 over black; place() puts it on V2..V9 with its transparency. Re-running a script reuses the same drawings (assets d1, d2...).
effect NAME(param=default, ...) { lines }, one per line:
- name = expression   a local value, computed for every frame
- picture   the clip's picture, after its grade, lut, crop and the effects before this one
- draw(svg, name=value...)   a drawing as a layer; it sees the parameters and locals
- fill(color)   the whole frame: "#rrggbb", "#rrggbbaa", white black yellow red green blue gray
Layers are drawn bottom first: each takes operations in the order written, then lies over those below; where none covers, transparent (black on V1). Lengths are pixels of the frame (w, h); every value may follow time.
- | opacity(0..1) | grade(exposure=, contrast=, saturation=, temp=, tint=, lift=, gamma=, gain=, curve=...) | lut("x.cube", mix=)
- | transform(scale=1, pos=(0.5, 0.5), rotate=0, crop=(l, t, r, b), opacity=1): crop cuts fractions of the layer first; scale (a number or (x, y); negative mirrors) about its middle, rotate in degrees clockwise, pos puts its middle (fractions of the frame); smooth, never rounded to pixels
- | mask("""<svg ...>""", name=value..., invert=false): keeps the layer where the drawing is opaque; | mask(round=r): inside its rect, corners rounded by r
- | blend("multiply"): normal multiply screen overlay darken lighten add soft_light hard_light difference exclusion color_dodge color_burn; once per layer
- | blur(r): Gaussian, r up to a quarter of the frame's larger side | sharpen(amount, radius=1) | pixelate(size) | vignette(amount=0.5, size=0.5) | grain(amount, size=1, seed=frame): new every frame unless seed is fixed | shift(r=(x, y), g=, b=): moves the colour channels
- A picture neither moved nor masked keeps sharp, opaque edges when blurred. At most 16 operations on pixels per layer, 32 per effect (opacity, grade, lut not counted).
- clip | NAME(args): only for effects with picture; args by position or name; up to 8 per clip, in order, after the clip's grade, lut and crop; its scale, pos, opacity and fades come after. NAME(args, dur=3s): an effect without picture as a clip (dur= as for draw()). clip | remove_effects() / remove_effects("NAME"). Not on sequences (put it on their clips).
- A parameter with a default takes that kind (number, text, true/false, list, image(), font()); without one it is required. Every parameter and local must be used. Defaults cannot use t, p, frame. A parameter may be called at (not dur, which every effect has).
- t: seconds since the clip's start; dur: its length; p: 0 at the first frame, 1 at the last; frame; fps; w, h: the project's frame (draw in these units). Times are seconds: 2s = 2, 500ms = 0.5, 10f = 10 frames.
- split keeps the clock over both parts; trim, trim_in, trim_out, speed, freeze, slip, roll restart it. A second effect NAME replaces the first everywhere. A definition cannot use effects: combine them on the clip, clip | a() | b(x=1).
- Names no effect can have: annotate append beat deflicker del dip dissolve draw dur end fade fade_in fade_out follow font freeze gap grade image import insert lint_policy load loudness lut marker max min music mute phrase place project remove remove_effects remove_markers remove_music remove_subtitles remove_title roll sequence shot shots slide slip smooth speed split start subtitles timeline title transform trim trim_in trim_out volume wipe (Cine-Pipe); abs and atan2 blend blink blur ceil chars clamp cos ease ease_in ease_out effect else exp false fill fixed floor for fps frame grain h if in item join keys len lerp lines lower mask mix mod noise not opacity or p pad pi picture pixelate pow ramp random range round sharpen shift sign sin slice sqrt t text_width timecode true upper vignette w words wrap (effects). Effects and clips have separate names.
A picture in a rounded frame over its blurred copy, and a slow zoom into the point (x, y) of the frame (a push-in, Ken Burns; a constant scale is a punch-in):
  effect inset(size=0.8) {
    picture | blur(h * 0.03) | grade(exposure=-0.5)
    picture | transform(scale=size) | mask(round=h * 0.04)
  }
  effect push(to=1.2, x=0.5, y=0.5) {
    s = lerp(1, to, ease(p))
    picture | transform(scale=s, pos=(x + (0.5 - x) * s, y + (0.5 - y) * s))
  }
  framed = talk | trim(6s, 8s) | inset() | push(x=0.7, y=0.4)
On a picture (photo = load("photo.jpg"); photo | trim(0s, 6s) | push(to=1.5)) the first effect's picture | transform(...) layers are drawn from the photo itself, kept at least twice the size that covers the frame: a slow zoom shows the photo's own detail and moves without steps.
Clips in effects (split screen): a parameter used as a layer takes a clip (a named clip, or asset | trim(...); no default), shown as it would look alone (speed, fit, look, crop, its own effects). Frame k of the effect shows its frame k (split keeps that clock); after its end its last frame holds. An effect showing clips but not picture is a clip of its own (dur= defaults to its shortest clip). At most 4 clips per effect, 8 per clip in all, 3 levels deep; each is decoded while drawn. del of a clip takes the effects showing it off.
  cam = load("cam.mp4")
  effect side_by_side(right, gap=0.01) {
    fill("#111111")
    picture | transform(scale=0.5 - gap, pos=(0.25, 0.5))
    right | transform(scale=0.5 - gap, pos=(0.75, 0.5))
  }
  both = talk | trim(0s, 3s) | side_by_side(right=cam | trim(4s, 7s))
Transitions: an effect that shows from (the end of the clip before) and to (the start of the next) is a transition, NAME(dur=) between two V1 clips, overlapping them exactly as dissolve(dur) does (same frames, rules, sound crossfade); t, dur, p run over it.
  effect reveal() {
    from
    to | mask("""<svg viewBox="0 0 {w} {h}"><rect width="{w * p}" height="{h}" fill="white"/></svg>""")
  }
  timeline(card, live, reveal(dur=0.5s), both)
Expressions: + - * / ("text" + x joins), == != < <= > >=, and or not, if(c, a, b), mod(a, b) (no %; the sign of b: mod(-1, 3) = 2), lists [...] of any values, lists too (item(item(rows, 1), 0); == compares them; min, max and join take lists of plain values).
Functions: min max (of numbers, or of one list) abs sign floor ceil sqrt exp sin cos pow(x, y) atan2(y, x) round(x, digits) clamp(x, lo=0, hi=1) lerp(a, b, k); ramp(x, from, to) progress 0..1; ease, ease_in, ease_out (x 0..1, or x, from, to); keys([(0s, 0), (1s, 1, "ease_out")], x=t); blink(x, period, on=0.5) true/false; random(seed, ...) 0..1, fixed per seed; noise(x, seed) smooth -1..1; timecode(x) HH:MM:SS:FF; fixed(x, digits); pad(n, width); upper lower len words chars lines slice(x, from, to) join(list, sep) item(list, i) (positions from 0, negative from the end) range(n) range(a, b) (whole numbers a, a+1 … b-1, below zero too: range(-2, 2) is [-2, -1, 0, 1]); text_width(text, size, weight=, font=) and wrap(text, width, size, weight=, font=) in pixels of the frame (text_width of a text with line breaks is its widest line: text_width(join(wrap(…), "\n"), size) is the width of a wrapped text); mix(color, color, k).
Templates (SVG): {expr} inserts numbers (up to 4 decimals), true/false as 1/0, texts XML-escaped; {for x in list}...{end}, {for i, x in list}...{end}, {if c}...{else}...{end}; {{ and }} are literal braces. Loops nest, each with names of its own ({for row in rows}{for x in row}…{end}{end}); inside a loop no other value can be named: write the expression where it is needed.
SVG: shapes, paths, text, tspan, gradients, patterns, mask, clipPath, filters, use, style, image. Fonts: the bundled Inter (font-weight 400 500 600 700) or font-family="{font("fonts/My.ttf")}"; no system fonts. Pictures: href="{logo}" with logo=image("logo.png") (the files load() takes as pictures); an SVG reads no files or URLs itself. No animate (follow time with {...}), scripts or links. What cannot be drawn is an error that names it.
Not possible: keying (chroma key, green screen), stabilizing (the whole list: topic limits). Where a face or a thing is in every frame: topic follow.
Packs: import("packs/x.cine") reads effect definitions and comments, nothing else; imports do not nest. Paths in a pack (and its SVG files) are relative to the pack, in a script to the project folder.
  # packs/lower.cine
  effect strap(name, role="") {
    k = ease_out(t, 0s, 0.4s)
    draw("""<svg viewBox="0 0 {w} {h}"><g opacity="{k}"><rect x="{w * 0.05}" y="{h * 0.74}" width="{w * 0.42}" height="{h * 0.13}" fill="black" fill-opacity="0.75"/><text x="{w * 0.07}" y="{h * 0.8}" font-size="{h * 0.045}" font-weight="700" fill="white">{upper(name)}</text>{if role != ""}<text x="{w * 0.07}" y="{h * 0.85}" font-size="{h * 0.03}" fill="#f5c400">{role}</text>{end}</g></svg>""")
  }
In the script:
  import("packs/lower.cine")
  ann = place(strap(name="Ann Lee", role="Director", dur=4s), at=start(live) + 0.5s)
Each run checks every new or changed drawing and effect use at its first, middle and last frame; an error names the call, the frame and the line:col inside the script, pack or SVG file ("the whole drawing" when no element is to blame). Nothing invalid is stored. To look while writing: watch target="effect:NAME" (3 s, defaults, over grey squares if it uses picture; clips it shows as coloured squares, a transition from orange to blue, a follow as a square crossing the middle, lost for 0.6 s), a drawing's clip or asset (on grey), a clip with effects (alone: no transform, fades), "timeline" (the cut). inspect q=effects lists definitions and uses (id=NAME: source). Errors met most:
  x = talk | strap(name="A")
  ERR line 1:12: effect strap draws without a picture: use it as a clip of its own, strap(…, dur=3s)
  y = tag(dur=2s)
  ERR line 1:5: effect tag treats a picture: put it on a clip, clip | tag(…)
  z = talk | tag(lable="x")
  ERR line 1:16: tag(): tag has no parameter 'lable' (did you mean 'label'?); it takes label, color"##;

const TOPIC_COLOR: &str = r#"Colour (renders are SDR BT.709, limited range)
- Sources are converted: other sizes and aspects are fitted and letterboxed (non-square pixels stretched first), other frame rates resampled, BT.601 and full-range video converted, HDR (PQ/HLG) tone-mapped where FFmpeg has zscale (HDR_TONEMAPPED), refused where it has not (HDR_UNSUPPORTED); pictures' colour profiles (Display P3, Adobe RGB, grey) to sRGB.
- To fill the frame instead of bars (the edges cut): scale = max(a * H / W, W / (a * H)), a = the source's width / height, W x H the frame. On a clip: transform(fill=true) does it (pos=(x, 0.5) picks the part, scale= counts from there); in an effect picture | transform(scale=3.16) for 16:9 in 9:16, 2.37 for 4:3 photos.
- c = clip | grade(exposure=0.5, contrast=1.1, saturation=1.2, temp=0.2, tint=0): exposure in stops (-5..5); contrast around mid grey (1 unchanged, 0..4); saturation (1 unchanged, 0 grey, 0..4); temp -1 cooler .. 1 warmer; tint -1 greener .. 1 more magenta. Only the values given change; grade() resets.
- Wheels: grade(lift=(-0.02, 0, 0.03), gamma=1.1, gain=(1.05, 1, 0.95)), one number or (r, g, b): lift is where black goes (-0.5..0.5), gain where white goes (0..4, above lift), gamma bends the middle (0.25..4, above 1 lighter): v = lift + (gain - lift) * v, then v^(1/gamma) (an ASC CDL).
- Curves: grade(curve=[(0.25, 0.2), (0.75, 0.8)]), curve_r=, curve_g=, curve_b= likewise: up to 16 points (x, y) of BT.709 values, x rising; (0, 0) and (1, 1) are added where no point lies at 0 or 1; a monotone cubic that never overshoots. The master first, then the channel's own; curve=[] removes one.
- c = clip | lut("looks/film.cube", mix=0.8): a .cube LUT (1D or 3D, up to 129 points) after the grade, blended by mix (0..1, default 1); lut(mix=0.5) changes the mix, lut() removes it.
- grade(...) and lut(...) with no clip on the left grade the whole frame: after overlays, before titles.
- Order: white balance and exposure on linear light; contrast, wheels, curves and saturation on BT.709 values; then the LUT. On V1 clips and overlays; split() keeps the look on both halves.
- Numbers: watch target=<asset or clip> mode=colour (times= or n=) gives per frame the mean R/G/B of the darkest, middle and brightest tenth by luma and the share of pixels at 0 and 255; a clip is measured before its grade, target="timeline" with every grade (from the preview render).
- EDL and OTIO exports carry a clip's grade as an ASC CDL only when it is exactly one (contrast, wheels, saturation); one with exposure, temp, tint, curves or a LUT is named as not a CDL and not written as one.
- Flicker of artificial light (the picture pulses, or bands roll through it): c | deflicker() takes it out, before the grade; measured once in the whole source at the first render, footage without it stays as it is; deflicker(false) removes it. inspect q=lint after a render says what was found (DEFLICKERED, NO_FLICKER). Bands that stand still or drift slower than 1.5 times a second stay.
- Lint: BAD_GRADE (out of range, gain not above lift, curve points not rising), MISSING_LUT, LUT_CHANGED (the file changed since lut() read it: run it again)."#;

const TOPIC_FOLLOW: &str = r##"Following a face or a thing: where it is in each frame of footage, for effects that hide it, label it or keep it in the frame
face = follow(street, box=(0.44, 0.34, 0.08, 0.12), at=12.3s, from=10s, to=20s)
- box=(x, y, w, h): its centre and size as fractions of the picture as watch target=<asset or clip> shows the source (upright, whole), like transform(pos=). at=: the source time of that frame, like trim (watch labels a clip's frames with the time into the clip first and the source time below it). from=, to=: source times; for a clip they default to its source range. At most 10 min and 64 boxes; footage only.
- face = follow(face, box=(...), at=17.5s) adds a box (or replaces the one at that time) where the place goes wrong; from=, to= change the range. face = follow(face) follows it again after its file changed. An unchanged definition is not followed again. del("face") is refused while an effect uses it.
- The reply, in source time: "follow face: street 10-20s, 300 frames at 640 px: followed 10-13.233s, 13.9-20s; lost 13.233-13.9s." (outside: it left the picture), then the frames where the place looks less like the boxes given ("check these frames"). Where two boxes lead to different places the frames between are lost and it says which: "lost 13.233-13.9s (the boxes at 12.3s and 17.5s lead to different places: check both boxes)"; one of them is likely wrong. watch target="face" shows the frames with the place drawn (green; orange: to check; blue: a box given) or LOST/OUTSIDE written, the frames of the boxes among them; from=, to= are source times there.
- A wrong place can pass as followed. A hidden face has to be watched through before the film is given away; watch target="face" is the quick way.
- In an effect, a parameter read with a member takes a follow: obj.x, obj.y (centre) and obj.w, obj.h (size) in fractions of the frame (w, h), where the clip's picture lies in it (fitted, turned upright, an overlay's crop). obj.seen is false where it has no place (lost, outside, beyond from..to); there x, y, w, h hold the nearest place, which is not a found one. Each frame of the clip reads the source frame it shows (trim, speed, freeze, split).
- face | smooth(1s): each place the mean of those within 0.5 s of source time on either side, nearer ones weighing more; for a moving crop or a label, not a mask (it would lag behind).
- Lint: FOLLOW_LOST (WARN): where a clip shows frames without a place, with the timeline ranges (and the two boxes, where they lead to different places); FOLLOW_CHECK (INFO): the frames to check; BAD_FOLLOW (ERROR): a follow missing, of another source, or of a file changed since (nothing is drawn with it).
- The places are kept in the project (a few to 22 KB a minute at 60 fps), so the film stays the same. Cost: the range is read once at 640 px, the part before the last box partly twice: a minute of 4K at 60 fps took 16-37 s on a busy Mac.
  effect hide(obj, grow=1.5) {
    picture
    picture | pixelate(h * 0.03) | mask("""<svg viewBox="0 0 {w} {h}">{if obj.seen}<ellipse cx="{w * obj.x}" cy="{h * obj.y}" rx="{w * obj.w * grow / 2}" ry="{h * obj.h * grow / 2}" fill="white"/>{else}<rect width="{w}" height="{h}" fill="white"/>{end}</svg>""")
  }
  crossing = street | trim(11s, 19s) | hide(obj=face)
hides the face, and the whole picture where it has no place. In a 9:16 project, a speaker kept in the middle of wide footage, the picture's edge never shown (s: the footage's shape over the frame's, 16/9 over 9/16; 4/3 footage: 4 / 3 * 16 / 9):
  effect reframe(obj) {
    s = 16 / 9 * 16 / 9
    picture | transform(scale=s, pos=(clamp(0.5 + (0.5 - obj.x) * s, lo=1 - s / 2, hi=s / 2), 0.5))
  }
  upright = talk | trim(2s, 12s) | reframe(obj=speaker | smooth(1s))
A label beside someone who moves (not drawn where the follow has no place):
  effect name_tag(obj, name="") {
    picture
    draw("""<svg viewBox="0 0 {w} {h}">{if obj.seen}<text x="{w * (obj.x + obj.w * 0.7)}" y="{h * obj.y}" font-size="{h * 0.045}" font-weight="700" fill="white">{name}</text>{end}</svg>""")
  }
  ann = talk | trim(1s, 5s) | name_tag(obj=runner | smooth(0.3s), name="Ann")"##;

const TOPIC_LINT: &str = r#"Lint codes (ERROR blocks strict eval; WARN/INFO never block and can be ignored via lint_policy)
ERROR: BAD_RANGE OUT_OF_RANGE TOO_SHORT MISSING_ASSET MISSING_MEDIA SOURCE_CHANGED UNKNOWN_CLIP BAD_GAP BAD_FADE BAD_GAIN BAD_LEVEL BAD_DUCK BAD_SPEED BAD_FREEZE BAD_KEYS NO_VIDEO NO_AUDIO_STREAM AUDIO_OVERLAP BAD_PLACEMENT BAD_ITEM BAD_TRACK BAD_TRANSFORM VIDEO_OVERLAP BAD_TRANSITION TRANSITION_TOO_LONG BAD_TITLE UNKNOWN_TITLE BAD_SUBTITLES BAD_MARKER BAD_SEQUENCE UNKNOWN_SEQUENCE HDR_UNSUPPORTED BAD_GRADE MISSING_LUT LUT_CHANGED MISSING_FONT MISSING_IMAGE BAD_EFFECT EFFECT_UNKNOWN TOO_MANY_EFFECTS TOO_MANY_DRAWINGS BAD_FOLLOW (a follow missing, of another source, or of a file changed since) RENDER_TOO_COMPLEX EMPTY_RENDER BAD_LOUDNESS BAD_SIZE BAD_FPS BAD_SAMPLE_RATE TOO_MANY_ITEMS TOO_MANY_ASSETS
WARN: SHORT_CLIP (below min_clip) BLACK_FRAMES FROZEN_FRAMES BLURRY_SHOT AUDIO_CLIPPING LOUD_AUDIO QUIET_AUDIO LOUDNESS_OFF_TARGET CUT_IN_SPEECH TEXT_OUTSIDE_SAFE_AREA (leaves the central 90%) TEXT_TOO_SMALL (font height under 3.5% of the frame's shorter side: 38 px at 1080p, 25 px at 720p) TEXT_MISSING_GLYPHS FONT_CHANGED IMAGE_CHANGED EFFECT_EMPTY FLASHING SUBTITLE_OVERFLOW SUBTITLE_UNCONFIRMED OVERLAY_OUTSIDE_FRAME OFF_FRAME (a V1 clip's transform leaves none of its picture in the frame) ANCHOR_LOST FOLLOW_LOST (frames an effect gets no place of its follow in) TEXT_HEAVY (titles and burned subtitles over 30% of a film of 1 min or more)
INFO: NO_AUDIO RATE_CONVERSION VFR_SOURCE LETTERBOX UPSCALED (a V1 clip's transform shows a source pixel over more than 1.5 pixels of the frame) GAP EMPTY_TIMELINE AUDIO_PAST_END TITLE_PAST_END VIDEO_PAST_END MARKER_PAST_END HDR_TONEMAPPED DEFLICKERED NO_FLICKER (what deflicker() found in a source, once measured) HEAVY_SOURCE (4K or 10-bit without a proxy) SUBTITLE_UNCHECKED INPUT_HELD (a clip an effect shows ends first: its last frame holds) FOLLOW_CHECK (frames to watch: the place looks less like the boxes given)
Analysis-based checks (BLACK_FRAMES, FROZEN_FRAMES, BLURRY_SHOT, AUDIO_CLIPPING, LOUD_AUDIO, QUIET_AUDIO) run only for assets that have been analyzed (watch mode="shots" or `cinecut-core scan`); CUT_IN_SPEECH only for transcribed ones (inspect q=transcript); inspect q=lint names the sound of V1 it could not check.
Drawings and effects: TEXT_TOO_SMALL and TEXT_OUTSIDE_SAFE_AREA also judge texts in drawings, at about 5 frames a second (at most 39 a clip), placed by the overlay's transform; a text is outside when it leaves the 90% area in more than half of the frames that show it, and its size is the one it shows longest. EFFECT_EMPTY: a drawing that shows nothing, or an effect that shows nothing or only its picture unchanged, in every frame checked (with the box of what lies outside the frame). BAD_EFFECT also: a frame lint checks cannot be drawn though eval's first, middle and last could; strict eval refuses it when the frame is one lint reads for texts (also on every eval), and a frame found only while drawing for flashes stops an export before writing. FLASHING: only in inspect q=lint and before an export, never on eval; more than 3 flashes a second over a tenth of the frame (WCAG 2.3.1), judged over neutral grey: the footage, what lies under an overlay and red flashes are not judged. The same problem of one effect's definition on several clips is one finding, at the first clip, naming the others ("also on 5 more clips: …"). Texts of a clip an effect shows are judged where it shows them ("drawing of clip 'card'"); a transition drawn by an effect is judged as its V1 item (itemN, as BAD_TRANSITION names it), EFFECT_EMPTY when it never shows to.
SUBTITLE_UNCONFIRMED: a cue has words that a speech check (inspect q=transcript verify=true) of the V1 sound under it does not confirm; it names them and what the passes heard; re-checking another range does not clear it, unless the word was at the edge of the checked range. SUBTITLE_UNCHECKED: burned transcript cues with words that no check covers, with the call to make. The line "subtitles: N of M cues compared with speech checks" above the findings says how many were compared. Lint never runs a check itself.
Each finding names the object and its timeline range; fix it with trim/remove/volume or suppress it with lint_policy(ignore=["LETTERBOX", ...]); lint_policy(min_clip=0.2s) sets the length below which SHORT_CLIP warns (0.5 s unless set). Both hold for the whole project, not for one clip."#;

const TOPIC_WATCH: &str = r#"watch: actual images of source footage or of the rendered timeline
target: asset id, clip id, a follow's name, or "timeline" (renders a cached low-res preview of the current state first). A follow shows its source over its range, each frame with its place drawn (green; orange where to check; blue on a box given) or LOST/OUTSIDE written; from/to are source times. A picture (a photo) shows its one frame, upright. A drawing (its clip or asset) is drawn directly, on grey where it is transparent; "effect:NAME" shows a definition alone, 3 s with its defaults, over a neutral picture of grey squares when it uses picture. A clip with effects is shown alone with them, without a render (no timeline scale, position, opacity or fades; on V2..V9 cropped, on grey); its times run from its first frame, captions add the source time.
mode: "sheet" (contact sheet, n frames, default) | "shots" (one frame per detected shot; analyzes on first use) | "frames" (individual larger frames at times=[...]) | "audio" (waveform, levels, silence) | "colour" (numbers, no image: per frame the mean R/G/B of the darkest, middle and brightest tenth by luma and the shares at 0 and 255, for a sheet's frames or times=[...] up to 48; size = width measured, default 640; the reply names the picture measured: a clip's source before its grade, the timeline with every grade).
from/to: limit the range (asset/clip: source time; timeline: timeline time).
n: frames per sheet (1-48, default 12). times=[...]: 1 to 8 moments per call; for more, a sheet (n=, from/to).
size: px of each frame's longer side, not of the whole image: sheet 96-640 (default 400, down to 160 as n grows), frames 96-1280 (default 960), never above the picture (the timeline's preview is 640); audio: image width 320-1600 (default 1200).
Every frame is labelled with its asset or clip id and exact time (MM:SS.mmm): in a sheet under the frame, in mode frames over its top-left corner (22 px high; at size 320 up to the whole width). The text part repeats the mapping, and a time it prints names that frame again: paste it into trim(), at=, split() or times=[...].
target="timeline" renders only the frames shown, by the faster route: one preview from the first to the last, or each frame alone when they lie more than 90 frames apart per frame shown; once all of the revision is rendered, that preview serves them. The reply says what was rendered.
Proxies: inspect q=proxy id=a makes a 720p copy of a 4K or 10-bit source (lint HEAVY_SOURCE), which watch, analysis and previews then read, about 5x faster; exports use the original.
Narrow down progressively: shots -> sheet of one range -> frames around a cut point."#;

const TOPIC_ANNOTATIONS: &str = r#"Annotations: persistent, timestamped notes about source media, written by the agent after looking at it.
annotate(a, 12s, 15.5s, "subject enters room", tags=["action","best"], confidence=0.9, evidence=[13.2s], method="agent", model="...")
annotate(c, "usable b-roll") annotates a clip's source range.
Fields: asset, [start,end), text, tags, optional confidence, method (default "agent"), optional model, evidence frame times.
Query with inspect(q="annotations", tag="best") or text="room"; notes other projects wrote about the same files (matched by content fingerprint) follow, marked source=library (read-only; copy one with annotate() to keep it). Cinecut never invents semantic labels: shot boundaries and levels are measured; everything semantic comes from you."#;

const TOPIC_AUDIO: &str = r#"Audio tracks: V1 clips carry their source audio (A1); A2..A9 hold music and ambience, mixed together.
bed = music(source, at=0s, volume=-18db, fade_in=1s, fade_out=2s, track="A2")
- duck=-12db (duck_fade=0.25s): the bed is turned down while V1 is heard — under the words of transcribed clips, otherwise wherever V1 sound is above -45 dBFS — with linear ramps; pauses under two ramps keep it down. Computed at render time (analysis runs if missing). duck=false turns it off. BAD_DUCK: -60..0 dB, ramp 0..5s.
- c | loudness(-21): the clip (V1, overlay or bed) is brought to -21 LUFS — its whole source range is measured, so ranges and trims keep one gain; the gain replaces volume(db), volume keys keep their shape around it, and it never lifts the peak over -1 dBFS. Typical: speech -21..-23, ambience -28..-30, music beds via duck=. BAD_LEVEL: -60..-5. loudness(false) removes it.
- beat(x, n): the n-th beat (from 1) of an asset in source time, or of a placed clip (a bed, a V1 clip) in timeline time, counting the beats inside the clip; needs the audio analysis (inspect q=asset id=song analyze=true lists tempo and beats). Cut on the beat: c = a | trim(0, beat(bed, 9) - 1s), marker(beat(bed, 17), "drop").
- bar(x, n): the n-th downbeat (the first beat of a bar, from 1) in the same way, counting bars that start inside the clip; beats before the first bar (a pick-up) are not one. The metre (3 or 4 beats a bar) and the downbeats are read from the beats: an onset in the low band, the level of the bass and a change of the spectrum from bar to bar, not loudness (a snare on 2 and 4 is often louder than the kick). None when they are not clear; inspect q=asset shows them with how sure they are. An analysis made before 0.11.0 has none until analyze=true is run again. To cut V1 on the bars, place the bed first and measure each clip from the cut so far, so that rounding to frames does not add up:
  bed = music(song, at=0s)
  timeline(a | trim(0s, bar(bed, 2)))
  append(b | trim(0s, dur=bar(bed, 3) - dur()))
  append(c | trim(0s, dur=bar(bed, 4) - dur()))
- track: A2 (default) .. A9. Beds on different tracks may overlap (crossfade two beds: fade_out on one, fade_in on the other track); music(..., track="A3") moves a bed.
- source: an asset (its whole audio stream) or a clip (song | trim(30s, 60s)). A clip keeps its own volume()/fades unless volume=/fade_in=/fade_out= are given; otherwise the bed sits at -18 dB.
- at: timeline time of the bed's first sample. A2 items are positioned, not magnetic: V1 edits never move them.
- A bed plays its exact source range, sample-accurate (no frame rounding); fades are linear over the item's full length, also when a range render starts inside a fade.
- Rules: items on one audio track must not overlap (AUDIO_OVERLAP), other tracks may; audio track ids are A2..A9 (BAD_TRACK); the source needs an audio stream (NO_AUDIO_STREAM); audio past the timeline end is cut (AUDIO_PAST_END, info).
- Re-running `bed = music(...)` updates the clip and its position in place. remove_music(bed) takes it off its track (the clip stays; del("bed") deletes it); remove_music() clears every audio track. Put options inside music(): piping music() into other operations is an error.
- Volume keyframes (any clip: V1, overlay, A2): c | volume(keys=[(0s, -20db), (2s, 0db)]) — times from the clip's start on its track, values in dB, linear in dB between keys unless eased (a third element: (0s, -20db, "ease"); or ease= on the call for all keys: "linear", "ease" (slow start and end), "ease_in", "ease_out", "hold" (jump at the next key)), held before the first and after the last; they replace volume(db) (volume(-6db) drops them). Rendered per 256-sample frame (5 ms steps); a range render inside a ramp continues it. BAD_KEYS when times do not increase from 0 or values leave -100..40 dB.
- fade_in/fade_out on a clip fade its picture too; to fade the sound alone, use keys: c | volume(keys=[(0s, 0db), (3s, 0db), (4s, -40db)]) ends a 4 s clip quietly.
- Mix: A2..A9 are added to the V1 audio without normalization (levels add, V1 is not turned down). watch target="timeline" mode="audio" measures the rendered mix.
- Sound across a hard cut of the picture (J and L cuts): mute the V1 clips and lay their sound on two tracks, overlapping the cut, faded over the overlap:
  a = street | trim(0s, 3.4s) | mute
  b = hall | trim(2.4s, 5.6s) | mute
  timeline(a, b)
  sa = music(street | trim(0s, 3.9s), at=start(a), volume=0db, fade_out=1s)
  sb = music(hall | trim(1.9s, 5.6s), at=start(b) - 0.5s, volume=0db, fade_in=1s, track="A3")
  Fades are linear: two unrelated sounds are each at -6 dB half way, together 3 dB below either alone; a short overlap keeps the dip short.
Loudness: project(loudness=-14) (LUFS, -50..-5; YouTube and Spotify play at -14, EBU broadcast is -23; loudness=false turns it off). Every render (preview, export, ranges) gets one gain from the measured loudness of the whole timeline's mix, then a -1 dBFS sample-peak limiter; the export reply reports the measured loudness, peak and gain. A final export that misses by more than 0.5 LU without hitting the limiter is re-rendered once with the corrected gain. LOUDNESS_OFF_TARGET (WARN) when the last full render of the current state is more than 1 LU off (the limiter caps very dynamic or noisy mixes)."#;

const TOPIC_TRANSITIONS: &str = r#"Transitions between two V1 clips: dissolve(d) blends (a crossfade); dip(d, color="black"|"white") fades out to the colour (a fade to black and back) over the first half and in from it over the second; wipe(d, dir="left"|"right"|"up"|"down") moves a straight edge in that direction, revealing the next clip; slide(d, dir=...) pushes the clip out in that direction with the next one. Sound always crossfades.
timeline(a, dissolve(0.5s), b)   append(dip(12f), c)   insert(wipe(1s, dir="up"), after=b)
- The clips overlap by d: b starts d before a ends, so the timeline is d shorter. The dissolve uses the last d of a and the first d of b (no media beyond the trims is needed).
- Picture: dissolve is a linear blend, wipes and slides are FFmpeg xfade transitions, dips are linear fades (half the span each; the middle frame is the colour). Sound: linear crossfade over the same span, sample-exact.
- Exports: OTIO keeps the kind (Custom_Transition with metadata.cinecut.kind); EDL and FCPXML write other kinds as a dissolve of the same span, named.
- Rules (all kinds): a transition must sit between two clips (BAD_TRANSITION: not first/last, not next to a gap or another dissolve, at least one frame); a clip must be at least as long as the dissolves on both its sides (TRANSITION_TOO_LONG).
- remove(clip)/del() also remove the dissolves touching that clip; remove(N) on a dissolve removes only it.
- Range renders that start or end inside a dissolve render the whole dissolve and trim it, so the blend continues exactly. watch target="timeline" labels frames inside a dissolve as a>b.
- An effect that shows from and to is a transition too: timeline(a, reveal(dur=0.5s), b), with the overlap, rules and sound of dissolve(0.5s) (topic effects)."#;

const TOPIC_SPEECH: &str = r#"Speech (optional backend: whisper.cpp with CINECUT_WHISPER_MODEL; inspect q=doctor shows it)
inspect(q="transcript", id="a", from=, to=)   transcribe on first use (cached per file and model); lines "00:02.010-00:04.800 The quick brown fox …"
inspect(q="transcript", id="a", from=12.1, to=15.4, verify=true)   check one line before captioning it (steps: topic subtitles): six passes over 0.2-25 s, cached; needs no transcript
inspect(q="search", text="lazy dog")          the phrase in every transcribed asset (and where V1 plays it) and in annotation texts
c = a | phrase("lazy dog")                    clip from the first matched word's start to the last one's end
c = a | phrase("lazy dog", n=2, pad=0.1s)     n picks an occurrence (required when there are several); pad widens both ends
c | phrase("dog")                             searches within a clip's range and keeps its volume/fades
- Matching ignores case and punctuation; words are the model's ("Seneca" for "Cinecut" happens), so check with inspect q=transcript (a single run: enough to find a place, not to caption it).
- verify=true: take the line with about 0.5 s more on both sides; a word that starts before from= is left out. Marks in the reading:
  ready               confirmed: 3 or more passes agree, at most one differs
  ship{5 of 6}        confirmed, but one pass heard another word
  ship{3 of 6}        THIN SUPPORT: the other passes heard no speech; listen to the place or ask the owner before captioning the line
  [? ship 3 | chip 3]   unknown: what the passes heard, and how many of them. It breaks the line: never join words across it
  [? ship 4 | (nothing) 2]   "(nothing) 2": two passes heard speech but no word here; that counts as differing, so ship is not confirmed
  (? so 1)            a word most passes do not have: leave it out; the words around it may be joined
  NO SPEECH           no pass heard a word (music, noise): no caption
  The line "confirmed, source seconds: 12.60-13.40 we are | 13.90-14.80 on Friday" gives the unbroken runs with their times, for the cue and the cut.
  Never pick a variant, not even the most frequent or the one that makes sense. Agreement is not proof: all passes share one model.
- phrase() never transcribes: without a transcript it is an error, never a guess.
- Words the model invents on noise are dropped and counted in the transcript header: subtitle-credit phrases, a phrase repeated 3+ times in a row, words over 2.5 s. A ggml-silero*.bin next to the model turns on VAD.
- watch mode="audio" adds transcript lines for the range (asset/clip: source time; timeline: words of the unmuted V1 clips at their timeline times).
- CUT_IN_SPEECH (WARN): a clip starts or ends inside a spoken word (by at least 50 ms); move the cut to a pause.
- Word times are the model's estimates (about 0.1 s with ggml-tiny.en on clean speech); long silences are skipped before transcription so they do not shift the times."#;

const TOPIC_TITLES: &str = r##"Titles: text drawn over the picture on track T1 (rendered by Cinecut with the bundled Inter or your font file, not drawtext)
t = title("Hello, world", at=2s, dur=3s, pos="bottom", size=0.07, color="white", bg="#000000aa", fade=0.3s)
- at/dur: timeline time, rounded to frames. Positioned, not magnetic: V1 edits never move titles. Later titles draw on top.
- style: "classic" (default: Inter Bold, dark outline or bg box) | "clean" (Inter Medium, white, soft shadow, no box or outline; the light look) | "boxed" (Inter Medium on a compact translucent rounded box). Any parameter below wins over the style. subtitles() takes the same style= and look parameters.
- pos: "center" (default) | "top" | "bottom" | (x, y): box centre at fractions of the frame (a lower third: "Name\nRole", pos=(0.3, 0.82), style="boxed"; with motion or a logo: a drawing, topic effects). margin=0.08: distance of top/bottom from the edge (fraction of the frame height).
- size: font height as a fraction of the frame height (default 0.07, clean/boxed 0.066); previews and exports match. Vertical 9:16: about 0.037 for titles and 0.025 for subtitles, with margin=0.32 to clear the Shorts/Reels interface. Text wraps to 90% of the width; "\n" breaks lines.
- color/bg: "#rrggbb", "#rrggbbaa" or white/black/yellow/red/green/blue/gray. bg=false: no box.
- weight: "regular" | "medium" | "semibold" | "bold" of Inter; or font="fonts/My.ttf" (.ttf .otf .ttc inside the roots), with face="Medium" or face=2 (from 0) for a collection. Not both.
- outline=false | 0.03, outline_color=; shadow=false | true | (blur, dy, opacity), true = (0.12, 0.04, 0.6); radius=, padding= of the box: all but opacity are fractions of the font height. line_height=1.1 multiplies the font's line distance.
- fade= (both), fade_in=, fade_out=: alpha fades, frame-exact; a range render that starts inside a fade continues it.
- Re-running `t = title(...)` updates it in place; remove_title(t) takes it off T1 (the title stays; del("t") deletes); remove_title() clears T1.
- Lint: TEXT_OUTSIDE_SAFE_AREA (box leaves the central 90%), TEXT_TOO_SMALL (< 3.5% of the shorter side), TEXT_MISSING_GLYPHS (the font lacks a character, e.g. emoji), MISSING_FONT (error), FONT_CHANGED (the file changed since title() read it), TITLE_PAST_END (info).
- Check placement with watch target="timeline" mode="frames" times=[...] (the preview includes titles)."##;

const TOPIC_SUBTITLES: &str = r##"Subtitles: cues in timeline time, drawn like titles and exported as SubRip/WebVTT.
subtitles("subs.srt", offset=0s)          read a .srt/.vtt file (times are timeline times, shifted by offset)
subtitles(from=a)                          build cues from a's transcript where V1 plays it (inspect q=transcript first)
subtitles(from="timeline")                 from the transcripts of every V1 clip
options: burn=true (draw into renders; false = export only), size=0.055 (clean/boxed 0.044), pos="bottom"|"top"|"center", and the look of titles: style="clean", color=, bg=, weight=, font=, shadow=, margin=, ... (topic titles)
remove_subtitles()                         export(kind="subtitles", out="x.srt"|"x.vtt", from=, to=) writes them (a range shifts them to 0)
- Transcript cues are rebuilt after every eval, so they follow the cut; a cue ends at a pause (0.5 s), a sentence end, 2 lines of 42 characters or 6 s.
- File cues are fixed: they belong to the edit they were written for. Markup (<i>, {\an8}) is dropped.
- SUBTITLE_OVERFLOW (WARN): more than 2 lines, a line over 42 characters, or more than 20 characters per second.
From "caption this line" to a correct caption (a transcript is one run of a model and contains wrong words):
1. inspect(q="transcript", id="a")   find the line and its source times.
2. inspect(q="transcript", id="a", from=<start - 0.5>, to=<end + 0.5>, verify=true)   one call per line.
3. Read the marks (topic speech). Plain words are confirmed; [? ...] and (? ...) are not; word{3 of 6} needs a listen or the owner's word.
4. Write only confirmed words, unchanged and in order; case and punctuation are yours. Leave out (? ...), also from the middle of a line. [? ...] breaks the line: caption only an unbroken run on one side of it, never join across it, and only if the run makes sense on its own; otherwise ask the owner or leave the line without a caption. Names, numbers and dates: from the owner or the picture.
5. Put them on screen at timeline times: a .srt with subtitles("subs.srt"), or title("...", at=start(c)+1s, dur=2s) for a single line. subtitles(from=a) shows the transcript as it is, so check every line of it.
6. inspect(q="lint"): SUBTITLE_UNCONFIRMED names words that a check does not confirm (correct the text; re-checking another range does not clear it, except for a word at the edge of the checked range, which a wider one decides), SUBTITLE_UNCHECKED gives the next call for transcript cues. The line "subtitles: 1 of 1 cues compared with speech checks, all words confirmed" says what was compared; no such line, no comparison. Words you left out are not reported. Titles are not compared: check them against step 2 yourself.
Correct transcript cues as a file: export(kind="subtitles", out="fixed.srt"), fix the text, subtitles("fixed.srt") with the same options. They no longer follow the cut, so do it when the cut is final."##;

const TOPIC_OVERLAYS: &str = r#"Overlay video tracks V2..V9: clips drawn over V1 (cutaways, picture in picture, photos, logos and watermarks: place(load("logo.png") | trim(0s, 10s) | transform(scale=0.1, pos=(0.9, 0.1)), at=0s), transparent where the file is); higher tracks draw on top, titles and subtitles above all.
pip = place(cam | trim(5s, 12s) | transform(scale=0.3, pos=(0.82, 0.8)), at=4s)    V2 by default; track="V3" for another layer
cut = place(broll | trim(0, 3s) | mute, at=10s)    no transform: fitted into the frame like V1; V1 shows where it does not cover (a photo of another shape: fill=true covers the frame)
- at: timeline time, rounded to a frame; the item lasts the clip's frame count. Positioned, not magnetic: V1 edits never move it.
- transform(scale=, pos=, opacity=, crop=, fill=) sets the picture, here and on V1: crop=(left, top, right, bottom) cuts fractions of the source first; the rest is fitted into the frame keeping its aspect ratio, times scale (1 = fitted; with fill=true 1 = covering the frame, the edges cut); pos=(x, y) is its centre as fractions of the frame (default (0.5, 0.5)); opacity 0..1. Without keys on them, sizes and positions round to even pixels per render, so previews and exports match; with keys each frame is placed exactly, so a slow move has no steps. Unspecified values keep the clip's current ones; transform() with no arguments removes it.
- On V1 the picture lies over black: transform(scale=1.3, pos=(0.5, 0.45)) is a punch-in, transform(scale=[(0s, 1), (4s, 1.2)]) a push-in. It comes after the clip's look, crop and effects and before its fades and transitions (a dissolve blends both placed pictures); places from follow() stay on the picture. To place point (x, y) of the picture in the middle: pos=(0.5 + (0.5 - x) * s, 0.5 + (0.5 - y) * s) for scale s when the picture has the frame's shape.
- A vertical film from wide footage: project(size=(1080,1920)), then transform(fill=true, pos=(x, 0.5)) on each clip (x above 0.5 shows more of its left); to keep someone who moves in the middle: topic follow.
- Keyframes: scale=, pos=, opacity= also take a list of (time, value) pairs, e.g. transform(scale=[(0s, 0.2), (1s, 0.6)], pos=[(0s, (0.25, 0.5)), (1s, (0.75, 0.5))], opacity=[(0s, 0), (0.5s, 1)]): times from the clip's start, linear between keys unless eased (per key: (1s, 0.6, "ease"), or transform(..., ease="ease_out")), held outside; a plain value drops that property's keys. BAD_KEYS for times that do not increase from 0, values out of range, or not finite; OVERLAY_OUTSIDE_FRAME is checked at every key time.
- fade_in/fade_out on an overlay clip are alpha fades over the picture below, frame-exact; a range render that starts inside a fade continues it.
- Sound: the clip's source audio is mixed like V1 audio (volume/fades apply); | mute silences it.
- Re-running `pip = place(...)` moves it (also to another track); remove(pip) takes it off (the clip stays); del("pip") deletes it.
- Lint: VIDEO_OVERLAP (items on one track overlap), BAD_TRANSFORM (scale outside 0.01..4, opacity outside 0..1, pos outside -1..2, crop leaving nothing), NO_VIDEO, OVERLAY_OUTSIDE_FRAME (WARN: the picture leaves the frame), VIDEO_PAST_END (info). On V1: LETTERBOX (black shows beside the picture), OFF_FRAME (WARN: none of it is in the frame), UPSCALED (info: a source pixel covers more than 1.5 of the frame's).
- watch target="timeline" labels frames with the overlays on them (c1@00:02.000 +pip)."#;

const TOPIC_EDITING: &str = r#"Editing operations
split(c, at=1.5s)   cut the named clip c at 1.5 s from its start (timeline time, rounded to a frame) into c_a and c_b; they replace c everywhere it is used (V1, overlay tracks, A2) and c is deleted. Both keep the source, speed, gain, mute and transform; c_a keeps the fade-in, c_b the fade-out; keyframes are split so both halves play the same curves. The render does not change, also inside a ramp or a freeze (c_a keeps its share of the hold; a sped clip's time-stretched sound meets with a slight phase jump at the cut). Errors: at not inside the clip (1 frame .. length - 1 frame), c_a/c_b already taken, an unnamed or modified clip.
Then edit the halves by name: c_b = c_b | trim(0.5s), remove(c_a), insert(gap(1s), after=c_a), timeline(c_b, c_a).
Pictures: photo = load("IMG_0042.heic") (png jpg jpeg heic heif avif webp tif tiff) is a picture: no length and no sound of its own, shown upright as the camera held it; photo | trim(0s, 3s) is a clip of any length (5 s untrimmed), used like any other on V1 and V2..V9, with transitions, grade, lut, fades and effects (a slideshow: timeline(p1, dissolve(0.5s), p2, ...), then music(song | trim(0s, dur()), at=0s); a slow zoom: transform(scale=[(0s, 1), (4s, 1.2)]); no bars: transform(fill=true)). speed(), freeze() and slip() are errors (it does not move); split, trim_in/trim_out and roll work. watch shows its one frame; a transparent picture is transparent on V2..V9 and over black on V1. Refused with the reason: GIF, animated WebP, CMYK or CIELab files, over 200 MP, damaged files; convert one to PNG or JPEG first (a moving one to a video). A still of a video is freeze(), topic time. image("logo.png") is not a clip but a value for a drawing (topic effects).
Anchors: place/music/title at=start(c)+0.3s or end(c)-1s follows V1 clip c through every V1 edit (ANCHOR_LOST if c leaves V1); end() is the end of V1, so at=end()-2s stays 2 s before the film's end. dur= of a drawing (draw(), an effect clip) follows them too (topic effects). Anywhere else they are times fixed when computed (marker(end(), "x") stays). Whole-edit scripts: eval(file="edit.cine", replace=true) rebuilds from the script each time (assets and annotations kept).
Edits relative to the cut (amounts are timeline time, so at 2x speed 1s is 2 s of source; +/- signs as written):
c = c | trim_in(+0.5s)   start 0.5 s later (negative: earlier); V1 is magnetic, so everything after it moves (ripple). Keyframes stay with the material.
c = c | trim_out(-12f)   end 12 frames earlier (positive: later), rippling likewise.
roll(a, b, +5f)          move the cut between adjacent V1 clips a and b (a dissolve between them may stay): a ends 5 frames later, b starts 5 frames later; the timeline length stays.
slip(c, +10f)            play c's source 10 frames later (in and out move together); its length and position stay.
Errors when an edit leaves less than a frame; OUT_OF_RANGE/BAD_RANGE when it runs past the source.
Sequences: s = sequence(a, dissolve(0.5s), b, gap(1s)) names a list of V1 items; timeline(intro, s, outro) plays it in place (several times if used several times), and re-assigning s changes every use. Sequences nest (up to 8 deep, never themselves); a dissolve next to a sequence blends with its first/last clip. dur(s) is its length; remove(s) takes it off V1; del("s") deletes it and its uses; split() also works inside sequences. Observations show its clips as s/clip. BAD_SEQUENCE (empty, contains itself), UNKNOWN_SEQUENCE.
Markers: labelled timeline times, positioned (V1 edits never move them), listed in observations and inspect q=timeline.
marker(12s, "drop")      add one (the same time and label once); several may share a label
marker("drop")           its time, usable anywhere a time is: music(song, at=marker("drop")), place(c, at=marker("beat", n=3)); n= picks among markers with that label (required when there are several)
remove_markers("beat")   remove those with the label; remove_markers() removes all
BAD_MARKER (empty label, negative time), MARKER_PAST_END (info).
Project: project("Name", fps=30, size=(1920,1080), sample_rate=48000, loudness=-14) sets the film's name, rate, size, sound and loudness target; only what is given changes. tx undo, redo, checkpoint and rollback cover every edit, and with a project file (--project, or tx save) they survive a restart of the server; rolling back never deletes exported files.
remove(c|N) takes a clip off V1 and the overlay tracks (the clip stays; del("c") deletes it); insert(item, at=N|before=c|after=c); append(...); timeline(...) replaces V1.
Names a clip or value cannot have: annotate append beat del dip dissolve dur end fade fade_in fade_out false gap grade insert lint_policy load loudness lut marker music mute phrase place project remove remove_markers remove_music remove_subtitles remove_title roll sequence shot shots slide slip speed split start subtitles timeline title transform trim trim_in trim_out true volume wipe."#;

#[cfg(test)]
mod tests;
