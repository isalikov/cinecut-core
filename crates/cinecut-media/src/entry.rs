//! Where FFmpeg starts reading a source (D57). Containers whose demuxer lands at or before every
//! time asked for, and whose seeks FFmpeg times alike in every version, are sought with `-ss` as
//! before. Others are read as their `Entries` (learnt by `scan` from the source's packets) say:
//! MPEG-TS from the byte where a key frame before the time begins and each stream read begins
//! with a time of its own, Ogg whose only stream is Opus from a second earlier than asked,
//! anything else from its start. FFmpeg counts the timestamps
//! from where reading starts, and the graph moves them to count from the time asked for and drops
//! what lies before it (`Shift`). `-itsoffset` cannot move them that far: in these containers
//! FFmpeg takes a first timestamp more than 10 s from 0 for a broken clock and puts it back to 0
//! (`dts_delta_threshold`), which a time more than 10 s after where reading starts would need.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use cinecut_model::entry::{Clock, Entries, Row};
use cinecut_model::time::{FLICKS, Time, div_round};

use crate::backend::Backend;
use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};

/// Containers sought with `-ss`: their demuxers land at or before every time asked for
/// (measured from frame codes and samples, the media tests' seek.rs and the engine's entries.rs:
/// MP4 and MOV with long and open GOPs, fragmented within a frame, which the half second renders
/// seek earlier covers; Matroska and WebM with and without cues; AVI, MXF, FLV, ASF, NUT and the
/// sound files; DV and CAF, the engine's kinds.rs, D65), and FFmpeg does not move the timestamps
/// of their seeks.
const SOUGHT: [&str; 14] = [
    "mov,mp4,m4a,3gp,3g2,mj2",
    "matroska,webm",
    "avi",
    "mxf",
    "flv",
    "asf",
    "nut",
    "wav",
    "aiff",
    "flac",
    "mp3",
    "aac",
    "dv",
    "caf",
];

/// Demuxers whose timestamps FFmpeg corrects (`AVFMT_TS_DISCONT`, every one FFmpeg 9.1 has but
/// a subtitle format): it counts them from where the streams it reads start, and moves them where
/// the clock jumps; for a seek it counts them differently in FFmpeg 6 and 7 than from 8 on (the
/// precedence fix of `abs_start_seek`, FFmpeg Trac #11188).
const DISCONT: [&str; 9] = [
    "mpegts",
    "mpegtsraw",
    "mpeg",
    "ogg",
    "live_flv",
    "m4v",
    "dhav",
    "ty",
    "hls",
];

/// How much earlier FFmpeg seeks when a stream has B-frames (`3 * AV_TIME_BASE / 23`).
const DTS_HEURISTIC: i64 = 130_434;

/// How far before the time asked for an Ogg source that may be sought (`OGG_SOUGHT`) is: its
/// demuxer lands up to a page late, and Opus needs 80 ms to settle.
const OGG_LEAD: i64 = 1_000_000;

/// The codecs of the only stream of an Ogg source that may be sought. In Ogg the packets read
/// first after a seek, up to the end of their page, have no timestamps of their own unless the
/// codec's parser works them out from the page; FFmpeg gives them the time the seek found, and
/// where the page's own time then comes more than 0.1 s earlier it moves every stream of the file
/// by the difference (`ts_discontinuity_detect`, which FFmpeg 9.1 runs for streams nobody reads
/// too, 6.1 not). Opus works them out in every version (`opus_packet`, whenever the stream's last
/// timestamp is unknown). Vorbis does so in FFmpeg 9.1 only where the packet begins its page and
/// the page is not the stream's first, Speex only at the file's start, FLAC never: sources with
/// them were heard, and Theora with Vorbis seen, up to a second off (measured; D57).
const OGG_SOUGHT: [&str; 1] = ["opus"];

/// Sound decoded before the first sample a reader keeps, when it starts at a row: decoders
/// settle within it (AAC, AC-3 and MP2 within a frame, Opus in 80 ms).
const SOUND_SETTLE: i64 = 100_000;

/// Rows at most this often (an intra-only stream has a key frame in every frame).
const ROW_SPACING: i64 = 250_000;

/// How far apart the timestamps of two packets of a stream may lie for rows to be made. Where
/// they jump by more than 10 s or go back by more than 0.1 s, FFmpeg moves those after
/// (`ts_discontinuity_detect`), from the start as from a row before, and a row after would be
/// read with the file's own; half of that here, and none back.
const STEADY: i64 = 5_000_000;

/// Whether sources in `container` (FFmpeg's format name) are read through `Entries`.
pub fn needed(container: &str) -> bool {
    !SOUGHT.contains(&container)
}

/// How sources in `container` are read, a number that changes where that changed: 0 sought with
/// `-ss`, 1 through `Entries` (D57), 2 Ogg, sought then and now read from its start unless its
/// only stream is Opus, 3 MPEG-TS, whose rows now need each stream read to begin with a time of
/// its own (D57, amended). What was kept of a source read so (frames `watch` read, transcripts
/// and checked speech) is keyed by it.
pub fn reading(container: &str) -> u32 {
    match container {
        "ogg" => 2,
        "mpegts" => 3,
        c if needed(c) => 1,
        _ => 0,
    }
}

/// Which stream of the source a reader takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Video,
    Audio,
}

/// The microseconds FFmpeg reads from `t.decimal_secs()`: it truncates after the sixth digit.
pub fn micros(t: Time) -> i64 {
    let ns = div_round(t.0 as i128 * 1_000_000_000, FLICKS as i128);
    (ns / 1000) as i64
}

/// Whole microseconds as seconds, exactly.
fn secs_text(us: i64) -> String {
    let sign = if us < 0 { "-" } else { "" };
    let a = us.unsigned_abs();
    format!("{sign}{}.{:06}", a / 1_000_000, a % 1_000_000)
}

fn secs(us: i64) -> OsString {
    secs_text(us).into()
}

/// Microseconds (not negative) as flicks, rounded up.
fn flicks(us: i64) -> Time {
    Time(((us.max(0) as i128 * 7056 + 9) / 10) as i64)
}

/// Microseconds in units of time base `tb`, as FFmpeg moves timestamps by an offset
/// (`av_rescale_q`: to nearest, halves away from zero).
fn ticks(us: i64, tb: (i64, i64)) -> i64 {
    let n = us as i128 * tb.1 as i128;
    let d = tb.0 as i128 * 1_000_000;
    let q = (n.abs() * 2 + d) / (2 * d);
    (if n < 0 { -q } else { q }) as i64
}

/// How a reader reads a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    /// Input options, before `-t` and `-i`.
    pub args: Vec<OsString>,
    /// What the chains of its video and its sound do first.
    pub video: Shift,
    pub audio: Shift,
    /// How much source is read before the time asked for: `-t`, which counts from the first
    /// frame read, must reach that much further.
    pub head: Time,
}

/// How a graph moves the timestamps of a stream read from elsewhere than the time asked for, so
/// that they count from that time, and drops what lies before it: video by whole units of its
/// time base, so that every frame gets the timestamp a seek there would give it; sound by
/// microseconds, which FFmpeg rounds to a sample as it rounds a seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shift {
    #[default]
    None,
    Ticks(i64),
    Micros(i64),
}

impl Shift {
    /// Filters, each followed by a comma, that begin the stream's chain.
    pub fn filters(self) -> String {
        match self {
            Shift::Ticks(n) if n > 0 => format!("trim=start_pts={n},setpts=PTS-{n},"),
            Shift::Ticks(n) if n < 0 => format!("setpts=PTS+{},", -n),
            Shift::Micros(us) if us > 0 => {
                let s = secs_text(us);
                format!("atrim=start={s},asetpts=PTS-round({s}*SR),")
            }
            Shift::Micros(us) if us < 0 => format!("asetpts=PTS+round({}*SR),", secs_text(-us)),
            _ => String::new(),
        }
    }
}

/// Where `stream` starts, as FFmpeg reckons it, in the whole source or from `row` on.
fn first_of(e: &Entries, row: Option<&Row>, stream: Stream) -> Option<i64> {
    match (row, stream) {
        (None, Stream::Video) => e.video,
        (None, Stream::Audio) => e.audio,
        (Some(r), Stream::Video) => r.video,
        (Some(r), Stream::Audio) => r.audio,
    }
}

/// The shifts of `streams` read with FFmpeg counting timestamps from `base` (microseconds of the
/// file's clock), to count from `zero` (microseconds of source time) instead.
fn shifts(e: &Entries, streams: &[Stream], base: i64, zero: i64) -> (Shift, Shift) {
    let tb = e.tb.unwrap_or((1, 1_000_000));
    let video = match streams.contains(&Stream::Video) {
        true => Shift::Ticks(ticks(-base, tb) - ticks(-(e.start + zero), tb)),
        false => Shift::None,
    };
    let audio = match streams.contains(&Stream::Audio) {
        true => Shift::Micros(e.start + zero - base),
        false => Shift::None,
    };
    (video, audio)
}

/// How to read `streams` of a source from source time `from` on, with timestamps counted from
/// source time `zero` and the frames from `zero` on kept: `-ss from -itsoffset (from - zero)`
/// for a source without `Entries`, whose demuxer lands at or before `from`. Its sound alone read
/// from the start is not sought at all: FFmpeg's seek in MP4, MOV and Matroska puts every stream
/// where the picture's first key frame is, and the sound before a picture that starts later was
/// lost (D61).
///
/// One with `Entries` is read from a row or from its start, where FFmpeg makes no seek that lands
/// anywhere (`-ss 0` keeps the trim at 0 that a seek brings), or from a seek it does not move
/// (Ogg). FFmpeg counts its timestamps from where the streams read start, in every version, and
/// the shifts count them from `zero`: every frame and sample gets the timestamp `-ss zero` would
/// give it.
pub fn seek(e: Option<&Entries>, streams: &[Stream], zero: Time, from: Time) -> Read {
    let Some(e) = e else {
        if from == Time::ZERO && streams == [Stream::Audio] {
            return Read {
                args: Vec::new(),
                video: Shift::None,
                audio: Shift::None,
                head: Time::ZERO,
            };
        }
        let mut args: Vec<OsString> = vec!["-ss".into(), from.decimal_secs().into()];
        if from != zero {
            args.push("-itsoffset".into());
            args.push(from.saturating_sub(zero).decimal_secs().into());
        }
        return Read {
            args,
            video: Shift::None,
            audio: Shift::None,
            head: Time::ZERO,
        };
    };
    let (z, f) = (micros(zero), micros(from));
    // Where the streams read start, in the whole source or from a row on (FFmpeg passes over
    // those whose start it does not know).
    let first = |row: Option<&Row>| streams.iter().filter_map(|&s| first_of(e, row, s)).min();
    // Where reading starts, and the time of the file's clock FFmpeg counts timestamps from.
    let (args, base): (Vec<OsString>, i64) = if let Some(r) = row(e, streams, f) {
        (
            vec![
                "-skip_initial_bytes".into(),
                r.pos.to_string().into(),
                "-ss".into(),
                "0".into(),
            ],
            first(Some(r)).unwrap_or(e.start),
        )
    } else if let Some(lead) = e.lead
        && (!e.discont || first(None) == Some(e.start))
    {
        // A seek FFmpeg does not move (the streams read start with the container) lands within
        // the lead.
        let s = (f - lead).max(0);
        (vec!["-ss".into(), secs(s)], e.start + s)
    } else {
        // From the start: in a container it corrects, FFmpeg counts from where the streams start.
        let base = match e.discont {
            true => first(None).unwrap_or(e.start),
            false => e.start,
        };
        (vec!["-ss".into(), "0".into()], base)
    };
    let (video, audio) = shifts(e, streams, base, z);
    Read {
        args,
        video,
        audio,
        head: flicks(e.start + z - base),
    }
}

/// How a reader that decodes `streams` of a source whole, from its start, gets timestamps that
/// count from the container's start in every FFmpeg version (in containers it corrects, FFmpeg
/// counts them from where the earliest of those streams starts): no options, only shifts.
pub fn whole(e: Option<&Entries>, streams: &[Stream]) -> Read {
    let (video, audio) = match e.filter(|e| e.discont) {
        Some(e) => {
            let base = streams
                .iter()
                .filter_map(|&s| first_of(e, None, s))
                .min()
                .unwrap_or(e.start);
            shifts(e, streams, base, 0)
        }
        None => (Shift::None, Shift::None),
    };
    Read {
        args: Vec::new(),
        video,
        audio,
        head: Time::ZERO,
    }
}

/// The units of the clock's time base by which a reader of the video stream that `seek` makes
/// moves its timestamps: what `-ss` and `-itsoffset` say (read to the microsecond, truncated),
/// rounded to a unit as FFmpeg moves them, or what the shift of a source read as its entries say
/// makes it: what `-ss zero` would.
pub fn offset(e: Option<&Entries>, c: &Clock, zero: Time, from: Time) -> i64 {
    let us = match e {
        Some(e) => -(e.start + micros(zero)),
        None if from != zero => micros(from.saturating_sub(zero)) - micros(from) - c.start,
        None => -micros(from) - c.start,
    };
    ticks(us, c.tb)
}

/// The container's start in flicks (to the nearest, as a probe reads it): frames count from it.
fn start_flicks(c: &Clock) -> i128 {
    div_round(c.start as i128 * 7056, 10)
}

/// What a graph takes from the timestamps of the video stream of a reader that moves them by
/// `offset` units (`offset`), once they are counted in flicks (`settb=1/705600000`, rounded to
/// the nearest as FFmpeg puts them there), so that every frame gets its source time from `zero`
/// exactly: its units times the time base, less the container's start, less `zero` (D58). The
/// frames read lie at or after where it starts reading, so a half flick rounds up.
pub fn exact(c: &Clock, offset: i64, zero: Time) -> i64 {
    let (num, den) = (c.tb.0 as i128, c.tb.1 as i128);
    let moved = (2 * offset as i128 * num * FLICKS as i128 + den).div_euclid(2 * den);
    (moved + start_flicks(c) + zero.0 as i128) as i64
}

/// The first unit of the clock's time base whose time is at or after source time `t`: where
/// the first frame at or after `t` may lie.
pub fn unit_at_or_after(c: &Clock, t: Time) -> i64 {
    let (num, den) = (c.tb.0 as i128, c.tb.1 as i128);
    let x = (t.0 as i128 + start_flicks(c)) * den;
    let d = num * FLICKS as i128;
    (-((-x).div_euclid(d))) as i64
}

/// The source time of unit `u` of the clock's time base, to the nearest flick.
pub fn time_of_unit(c: &Clock, u: i64) -> Time {
    let (num, den) = (c.tb.0 as i128, c.tb.1 as i128);
    Time((div_round(u as i128 * num * FLICKS as i128, den) - start_flicks(c)) as i64)
}

/// Learn the clock of the first video stream of a source (`Clock`); `None` when it has none.
pub fn clock(
    backend: &Backend,
    path: &Path,
    cancel: &CancelToken,
) -> Result<Option<Clock>, MediaError> {
    let mut args: Vec<OsString> = [
        "-v",
        "error",
        "-hide_banner",
        "-protocol_whitelist",
        "file",
        "-of",
        "compact",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=time_base:format=start_time",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(Backend::input(path));
    let limits = Limits {
        timeout: Duration::from_secs(60),
        max_stdout: 1 << 20,
    };
    let (out, fin) = process::run(&backend.ffprobe, &args, limits, cancel)?;
    process::check(&fin, "reading the time base of a source")?;
    parse_clock(&String::from_utf8_lossy(&out))
}

/// The clock of ffprobe's compact listing of a source's format and first video stream.
pub(crate) fn parse_clock(text: &str) -> Result<Option<Clock>, MediaError> {
    let field = |line: &str, k: &str| {
        line.split('|')
            .find_map(|f| f.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
            .filter(|v| *v != "N/A")
            .map(String::from)
    };
    let mut tb = None;
    let mut stream = false;
    let mut start = None;
    for line in text.lines() {
        match line.split('|').next().unwrap_or("") {
            "stream" if !stream => {
                stream = true;
                tb = field(line, "time_base")
                    .and_then(|v| {
                        let (n, d) = v.split_once('/')?;
                        Some((n.parse::<i64>().ok()?, d.parse::<i64>().ok()?))
                    })
                    .filter(|&(n, d)| n > 0 && d > 0);
            }
            "format" => start = field(line, "start_time").and_then(|v| parse_micros(&v)),
            _ => {}
        }
    }
    if !stream {
        return Ok(None);
    }
    let tb = tb.ok_or_else(|| MediaError::Parse("the video stream has no time base".into()))?;
    // Without a start FFmpeg counts timestamps from 0.
    Ok(Some(Clock {
        tb,
        start: start.unwrap_or(0),
    }))
}

/// Learn how many microseconds after its container's start the first audio stream of a source
/// starts, with one ffprobe call; `None` when it has no sound.
pub fn sound_start(
    backend: &Backend,
    path: &Path,
    cancel: &CancelToken,
) -> Result<Option<i64>, MediaError> {
    let mut args: Vec<OsString> = [
        "-v",
        "error",
        "-hide_banner",
        "-protocol_whitelist",
        "file",
        "-of",
        "compact",
        "-select_streams",
        "a:0",
        "-show_entries",
        "stream=start_time:format=start_time",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(Backend::input(path));
    let limits = Limits {
        timeout: Duration::from_secs(60),
        max_stdout: 1 << 20,
    };
    let (out, fin) = process::run(&backend.ffprobe, &args, limits, cancel)?;
    process::check(&fin, "reading where the sound of a source starts")?;
    Ok(parse_sound_start(&String::from_utf8_lossy(&out)))
}

/// The start of the first audio stream after the container's start in ffprobe's compact listing
/// of both. A start FFmpeg does not know is the container's (WAV has neither).
pub(crate) fn parse_sound_start(text: &str) -> Option<i64> {
    let start = |section: &str| {
        text.lines()
            .filter(|l| l.split('|').next() == Some(section))
            .find_map(|l| l.split('|').find_map(|f| f.strip_prefix("start_time=")))
            .and_then(parse_micros)
    };
    let stream = text.lines().any(|l| l.starts_with("stream|"));
    let container = start("format").unwrap_or(0);
    stream.then(|| start("stream").unwrap_or(container) - container)
}

/// The last row from which `streams` are read from `f` (microseconds of source time) on: where
/// each starts at or before `f`, video at a key frame; sound a little earlier, so that the
/// decoder has settled.
fn row<'a>(e: &'a Entries, streams: &[Stream], f: i64) -> Option<&'a Row> {
    e.rows.iter().rev().find(|r| {
        streams.iter().all(|&s| {
            let settle = match s {
                Stream::Video => 0,
                Stream::Audio => SOUND_SETTLE,
            };
            first_of(e, Some(r), s).is_some_and(|t| t <= e.start + f - settle)
        })
    })
}

/// What `scan` lists of every source: the container's start and the streams.
const STREAMS: &str =
    "format=start_time:stream=index,codec_name,codec_type,time_base,start_pts,has_b_frames";

/// Learn the `Entries` of a source in `container` (one that `needed`) of `size` bytes: where its
/// streams start and, for MPEG-TS, where its key frames begin, from its packets (read, not
/// decoded: about a second for 870 MB from memory, twice for MPEG-TS).
pub fn scan(
    backend: &Backend,
    path: &Path,
    container: &str,
    size: u64,
    cancel: &CancelToken,
) -> Result<Entries, MediaError> {
    let list = |fflags: Option<&str>, entries: String| -> Result<String, MediaError> {
        let mut args: Vec<OsString> = [
            "-v",
            "error",
            "-hide_banner",
            "-protocol_whitelist",
            "file",
            "-of",
            "compact",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        if let Some(f) = fflags {
            args.extend(["-fflags".into(), f.into()]);
        }
        args.push("-show_entries".into());
        args.push(entries.into());
        args.push(Backend::input(path));
        let limits = Limits {
            timeout: Duration::from_secs(120 + size / 10_000_000),
            max_stdout: 1 << 30,
        };
        let (out, fin) = process::run(&backend.ffprobe, &args, limits, cancel)?;
        process::check(&fin, "reading the packets of a source")?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    };
    let text = match container {
        "mpegts" => {
            let all = list(
                None,
                format!("{STREAMS}:packet=stream_index,pts,dts,pos,flags"),
            )?;
            // The same packets with no timestamp filled in: which PES have a time of their own.
            // The first listing stays as readers get the packets: where a seek stays depends on
            // the times FFmpeg fills in.
            let own = list(Some("+nofillin"), "packet=stream_index,pts,pos".to_string())?;
            return parse(&all, Some(&own), container);
        }
        "ogg" => {
            // Only an Ogg that may be sought needs its packets: whether its clock runs on through
            // the file (a chain of streams starts it again).
            let streams = list(None, STREAMS.to_string())?;
            match ogg_may_be_sought(&lines(&streams).1) {
                true => list(None, format!("{STREAMS}:packet=stream_index,pts,dts"))?,
                false => streams,
            }
        }
        _ => list(None, STREAMS.to_string())?,
    };
    parse(&text, None, container)
}

/// A stream as `ffprobe -of compact` lists it.
struct StreamLine {
    index: i64,
    codec: String,
    video: bool,
    audio: bool,
    tb: (i64, i64),
    start: Option<i64>,
    b_frames: bool,
}

/// A packet: its stream, timestamps, byte and whether it is a key frame.
struct Packet {
    stream: i64,
    pts: Option<i64>,
    dts: Option<i64>,
    pos: Option<u64>,
    key: bool,
}

/// `ts` in time base `tb` as microseconds, rounded to nearest, halves away from zero (FFmpeg's
/// `av_rescale_q`).
fn rescale(ts: i64, tb: (i64, i64)) -> i64 {
    let n = ts as i128 * tb.0 as i128 * 1_000_000;
    let d = tb.1 as i128;
    let q = (n.abs() * 2 + d) / (2 * d);
    (if n < 0 { -q } else { q }) as i64
}

/// Seconds as ffprobe prints them (`1.458667`) in microseconds, exactly.
fn parse_micros(s: &str) -> Option<i64> {
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    if frac.len() > 6 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let us = int.parse::<i64>().ok()? * 1_000_000 + format!("{frac:0<6}").parse::<i64>().ok()?;
    Some(if neg { -us } else { us })
}

/// The container's start, the streams and the packets of ffprobe's compact listing.
fn lines(text: &str) -> (Option<i64>, Vec<StreamLine>, Vec<Packet>) {
    let mut start = None;
    let mut streams: Vec<StreamLine> = Vec::new();
    let mut packets: Vec<Packet> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split('|');
        let section = fields.next().unwrap_or("");
        let kv = |k: &str| {
            line.split('|')
                .find_map(|f| f.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
                .filter(|v| *v != "N/A")
        };
        let num = |k: &str| kv(k).and_then(|v| v.parse::<i64>().ok());
        match section {
            "packet" => packets.push(Packet {
                stream: num("stream_index").unwrap_or(-1),
                pts: num("pts"),
                dts: num("dts"),
                pos: kv("pos").and_then(|v| v.parse::<u64>().ok()),
                key: kv("flags").is_some_and(|f| f.starts_with('K')),
            }),
            "stream" => {
                let tb = kv("time_base")
                    .and_then(|v| v.split_once('/'))
                    .and_then(|(n, d)| Some((n.parse::<i64>().ok()?, d.parse::<i64>().ok()?)))
                    .filter(|&(n, d)| n > 0 && d > 0)
                    .unwrap_or((1, 1_000_000));
                let kind = kv("codec_type").unwrap_or("");
                streams.push(StreamLine {
                    index: num("index").unwrap_or(-1),
                    codec: kv("codec_name").unwrap_or("").to_string(),
                    video: kind == "video",
                    audio: kind == "audio",
                    tb,
                    start: num("start_pts").map(|p| rescale(p, tb)),
                    b_frames: num("has_b_frames").is_some_and(|b| b > 0),
                });
            }
            "format" => start = kv("start_time").and_then(parse_micros),
            _ => {}
        }
    }
    (start, streams, packets)
}

/// The `Entries` of ffprobe's compact listing of a source's format, streams and (MPEG-TS, Ogg
/// that may be sought) packets; for MPEG-TS, `own` lists its packets with no timestamp filled in
/// (`timed`; `None`: every PES has a time of its own).
pub(crate) fn parse(text: &str, own: Option<&str>, container: &str) -> Result<Entries, MediaError> {
    let (start, streams, packets) = lines(text);
    let discont = DISCONT.contains(&container);
    let video = streams.iter().find(|s| s.video);
    let audio = streams.iter().find(|s| s.audio);
    // Without a start FFmpeg counts timestamps from 0 and corrects nothing.
    let start = start.unwrap_or(0);
    let mut e = Entries {
        start,
        discont,
        video: video.and_then(|s| s.start),
        audio: audio.and_then(|s| s.start),
        tb: video.map(|s| s.tb),
        lead: (container == "ogg" && ogg_sought(&streams, &packets)).then_some(OGG_LEAD),
        rows: Vec::new(),
    };
    if container == "mpegts" {
        let heuristic = if streams.iter().any(|s| s.b_frames) {
            DTS_HEURISTIC
        } else {
            0
        };
        let timed = own.map(timed);
        e.rows = rows(&packets, (video, audio), heuristic, timed.as_ref());
    }
    Ok(e)
}

/// Where the PES of each stream of an MPEG-TS begin (bytes, ascending), and whether each has a
/// time of its own.
type Timed = HashMap<i64, Vec<(u64, bool)>>;

/// The `Timed` of ffprobe's listing of the packets of an MPEG-TS with `-fflags +nofillin`, where
/// FFmpeg fills in no timestamp: a packet that begins a PES without a time is listed without one,
/// and those that do not begin a PES without a byte.
fn timed(text: &str) -> Timed {
    let mut out = Timed::new();
    for p in lines(text).2 {
        if let Some(pos) = p.pos {
            out.entry(p.stream)
                .or_default()
                .push((pos, p.pts.is_some()));
        }
    }
    for v in out.values_mut() {
        v.sort_unstable();
    }
    out
}

/// Whether the only stream of an Ogg source is one whose first packets after a seek get their own
/// timestamps (`OGG_SOUGHT`).
fn ogg_may_be_sought(streams: &[StreamLine]) -> bool {
    matches!(streams, [s] if OGG_SOUGHT.contains(&s.codec.as_str()))
}

/// Whether an Ogg source may be sought, a second before the time asked for: `ogg_may_be_sought`,
/// and its packets show that its clock runs on through the file.
fn ogg_sought(streams: &[StreamLine], packets: &[Packet]) -> bool {
    let [s] = streams else {
        return false;
    };
    ogg_may_be_sought(streams) && packets.iter().any(|p| p.stream == s.index) && steady(packets, s)
}

/// Whether the timestamps of the packets of stream `s` never go back and never jump by more than
/// `STEADY`.
fn steady(packets: &[Packet], s: &StreamLine) -> bool {
    let mut last: Option<i64> = None;
    packets
        .iter()
        .filter(|p| p.stream == s.index)
        .filter_map(|p| p.dts.or(p.pts))
        .all(|t| {
            let t = rescale(t, s.tb);
            let ok = last.is_none_or(|l| t >= l && t - l <= STEADY);
            last = Some(t);
            ok
        })
}

/// The rows of an MPEG-TS: its video key frames (its sound packets without video) where reading
/// lands. Read from the start of what follows a row, FFmpeg's `-ss 0` seeks back by the B-frame
/// heuristic to before the earliest stream there and stays at the row only if the key frame's
/// decode time is not before that (the earliest stream is at most the first video or sound
/// there). None when the clock of either stream goes back or jumps (`STEADY`): such a file is
/// read from its start, where FFmpeg makes it run on as it does for every reader.
///
/// A stream is read from a row only where the first PES of it there has a time of its own
/// (`timed`): FFmpeg gives the packets of one without the time the seek found, and where the PES's
/// own time comes more than 0.1 s earlier it moves the stream, or every stream read, by the
/// difference (sound up to 171 ms late, measured; a PES needs a time only every 0.7 s). A row
/// whose sound begins so is kept for the picture alone (`Row::audio` `None`).
fn rows(
    packets: &[Packet],
    (video, audio): (Option<&StreamLine>, Option<&StreamLine>),
    heuristic: i64,
    timed: Option<&Timed>,
) -> Vec<Row> {
    let of = |s: &StreamLine| {
        packets
            .iter()
            .filter(|p| p.stream == s.index)
            .filter_map(|p| Some((p.pos?, rescale(p.pts?, s.tb), p)))
            .collect::<Vec<_>>()
    };
    let runs_on = |s: &StreamLine| steady(packets, s);
    if !video.is_none_or(runs_on) || !audio.is_none_or(runs_on) {
        return Vec::new();
    }
    // Whether the first PES of stream `s` at or after byte `pos` has a time of its own.
    let begins_timed = |s: &StreamLine, pos: u64| match timed {
        None => true,
        Some(t) => (t.get(&s.index))
            .and_then(|v| v.get(v.partition_point(|x| x.0 < pos)))
            .is_some_and(|x| x.1),
    };
    let sound_timed = |pos: u64| audio.is_some_and(|a| begins_timed(a, pos));
    let sound: Vec<(u64, i64)> = audio
        .map(|a| of(a).into_iter().map(|(pos, t, _)| (pos, t)).collect())
        .unwrap_or_default();
    let first_sound = |pos: u64| {
        let i = sound.partition_point(|s| s.0 < pos);
        sound.get(i).map(|s| s.1)
    };
    let mut out: Vec<Row> = Vec::new();
    let mut last = i64::MIN;
    match video {
        Some(v) => {
            let keys: Vec<(u64, i64, i64)> = of(v)
                .into_iter()
                .filter(|(_, _, p)| p.key)
                .filter_map(|(pos, t, p)| Some((pos, t, rescale(p.dts?, v.tb))))
                .collect();
            for (pos, t, dts) in keys {
                let a = first_sound(pos);
                let earliest = a.map_or(t, |a| a.min(t));
                if dts < earliest - heuristic + 12
                    || t < last.saturating_add(ROW_SPACING)
                    || !begins_timed(v, pos)
                {
                    continue;
                }
                last = t;
                out.push(Row {
                    pos,
                    video: Some(t),
                    audio: a.filter(|_| sound_timed(pos)),
                });
            }
        }
        None => {
            for &(pos, t) in &sound {
                if t < last.saturating_add(ROW_SPACING) || !sound_timed(pos) {
                    continue;
                }
                last = t;
                out.push(Row {
                    pos,
                    video: None,
                    audio: Some(t),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    const TS: &str = "\
packet|stream_index=0|pts=133200|dts=126000|pos=564|flags=K__
packet|stream_index=0|pts=140400|dts=129600|pos=1504|flags=___
packet|stream_index=1|pts=131280|dts=131280|pos=3384|flags=K__
packet|stream_index=1|pts=133200|dts=133200|pos=N/A|flags=K__
packet|stream_index=1|pts=150480|dts=150480|pos=7708|flags=K__
packet|stream_index=0|pts=144000|dts=136800|pos=9000|flags=K__
packet|stream_index=1|pts=165840|dts=165840|pos=12220|flags=K__
packet|stream_index=0|pts=248400|dts=241200|pos=32524|flags=K__
packet|stream_index=1|pts=240720|dts=240720|pos=33000|flags=K__
stream|index=0|codec_type=video|time_base=1/90000|start_pts=133200|has_b_frames=2
stream|index=1|codec_type=audio|time_base=1/90000|start_pts=131280|has_b_frames=0
format|start_time=1.458667
";

    #[test]
    fn learns_where_streams_start_and_key_frames_begin() {
        let e = parse(TS, None, "mpegts").unwrap();
        assert_eq!(e.start, 1_458_667);
        assert!(e.discont);
        assert_eq!((e.video, e.audio), (Some(1_480_000), Some(1_458_667)));
        assert_eq!((e.tb, e.lead), (Some((1, 90_000)), None));
        // The key frame at 9000 is less than a quarter second after the one before.
        assert_eq!(
            e.rows,
            vec![
                Row {
                    pos: 564,
                    video: Some(1_480_000),
                    audio: Some(1_458_667),
                },
                Row {
                    pos: 32524,
                    video: Some(2_760_000),
                    audio: Some(2_674_667),
                },
            ]
        );
    }

    #[test]
    fn ogg_is_sought_only_when_its_only_stream_is_opus_whose_clock_runs_on() {
        let opus = "\
packet|stream_index=0|pts=-312|dts=-312
packet|stream_index=0|pts=648|dts=648
packet|stream_index=0|pts=1608|dts=1608
stream|index=0|codec_name=opus|codec_type=audio|time_base=1/48000|start_pts=-312
format|start_time=-0.006500
";
        let ogg = parse(opus, None, "ogg").unwrap();
        assert_eq!(
            (ogg.start, ogg.audio, ogg.discont, ogg.rows.len()),
            (-6_500, Some(-6_500), true, 0)
        );
        assert_eq!(ogg.lead, Some(1_000_000));
        // Only such a source has its packets listed (`scan`).
        let (_, streams, _) = lines(opus);
        assert!(ogg_may_be_sought(&streams));
        // Another codec, another stream beside it, a chain of streams (one file after another,
        // whose clock starts again), or no packets that show the clock: read from the start.
        let theora =
            "stream|index=1|codec_name=theora|codec_type=video|time_base=1/25|start_pts=0\n";
        let streams_only: String = opus.lines().skip(3).map(|l| l.to_string() + "\n").collect();
        for text in [
            opus.replace("codec_name=opus", "codec_name=vorbis"),
            opus.replace("codec_name=opus", "codec_name=speex"),
            opus.replace("codec_name=opus", "codec_name=flac"),
            opus.to_string() + theora,
            opus.replace("pts=1608|dts=1608", "pts=0|dts=0"),
            streams_only,
        ] {
            assert_eq!(parse(&text, None, "ogg").unwrap().lead, None, "{text}");
            let (_, streams, _) = lines(&text);
            assert_eq!(
                ogg_may_be_sought(&streams),
                text.contains("opus") && !text.contains("theora"),
                "{text}"
            );
        }
    }

    #[test]
    fn reading_is_new_only_where_it_changed() {
        assert_eq!(reading("mov,mp4,m4a,3gp,3g2,mj2"), 0);
        assert_eq!((reading("dv"), reading("caf")), (0, 0));
        assert_eq!(reading("matroska,webm"), 0);
        assert_eq!(reading("mpegts"), 3);
        assert_eq!(reading("mpeg"), 1);
        assert_eq!(reading("ogg"), 2);
    }

    #[test]
    fn streams_are_read_from_rows_only_where_their_first_pes_has_a_time_of_its_own() {
        // The packets of `TS` with no timestamp filled in: the sound PES after the second key
        // frame has no time of its own.
        let own = "\
packet|stream_index=0|pts=133200|pos=564
packet|stream_index=0|pts=140400|pos=1504
packet|stream_index=1|pts=131280|pos=3384
packet|stream_index=1|pts=N/A|pos=N/A
packet|stream_index=1|pts=150480|pos=7708
packet|stream_index=0|pts=144000|pos=9000
packet|stream_index=1|pts=165840|pos=12220
packet|stream_index=0|pts=248400|pos=32524
packet|stream_index=1|pts=N/A|pos=33000
";
        let e = parse(TS, Some(own), "mpegts").unwrap();
        let second = Row {
            pos: 32524,
            video: Some(2_760_000),
            audio: None,
        };
        assert_eq!(e.rows[1], second);
        // From 1.4 s (2.858667 s of the file's clock): the picture from the second row, the
        // sound, alone or with the picture, from the first.
        let t = Time((1_400_000 * 7056 + 9) / 10);
        let from = |streams: &[Stream]| s(&seek(Some(&e), streams, t, t).args)[1].clone();
        assert_eq!(from(&[Stream::Video]), "32524");
        assert_eq!(from(&[Stream::Audio]), "564");
        assert_eq!(from(&[Stream::Video, Stream::Audio]), "564");
        // Every PES with a time of its own: the rows of the listing alone.
        let all = own.replace("pts=N/A|pos=33000", "pts=240720|pos=33000");
        let alone = parse(TS, None, "mpegts").unwrap().rows;
        assert_eq!(parse(TS, Some(&all), "mpegts").unwrap().rows, alone);
        // A key frame without a time of its own: no row there.
        let key = all.replace("pts=248400|pos=32524", "pts=N/A|pos=32524");
        let rows = parse(TS, Some(&key), "mpegts").unwrap().rows;
        assert_eq!(rows.iter().map(|r| r.pos).collect::<Vec<_>>(), [564]);
        // Sound alone: rows only at PES with a time of their own.
        let sound = "\
packet|stream_index=0|pts=90000|dts=90000|pos=0|flags=K__
packet|stream_index=0|pts=135000|dts=135000|pos=4000|flags=K__
packet|stream_index=0|pts=180000|dts=180000|pos=8000|flags=K__
stream|index=0|codec_type=audio|time_base=1/90000|start_pts=90000
format|start_time=1.000000
";
        let own = "packet|stream_index=0|pts=90000|pos=0\npacket|stream_index=0|pts=N/A|pos=4000\npacket|stream_index=0|pts=180000|pos=8000\n";
        let rows = parse(sound, Some(own), "mpegts").unwrap().rows;
        assert_eq!(rows.iter().map(|r| r.pos).collect::<Vec<_>>(), [0, 8000]);
        assert_eq!(parse(sound, None, "mpegts").unwrap().rows.len(), 3);
    }

    #[test]
    fn rows_are_only_where_reading_stays_and_the_clock_runs_on() {
        // A key frame decoded 0.2 s before it shows, and sound that starts with the picture:
        // FFmpeg's seek to the start of what follows lands after it.
        let late = "\
packet|stream_index=0|pts=90000|dts=72000|pos=0|flags=K__
packet|stream_index=1|pts=90000|dts=90000|pos=188|flags=K__
packet|stream_index=0|pts=180000|dts=171000|pos=9000|flags=K__
packet|stream_index=1|pts=171000|dts=171000|pos=9200|flags=K__
stream|index=0|codec_type=video|time_base=1/90000|start_pts=90000|has_b_frames=2
stream|index=1|codec_type=audio|time_base=1/90000|start_pts=90000
format|start_time=1.000000
";
        let e = parse(late, None, "mpegts").unwrap();
        assert_eq!(e.rows.iter().map(|r| r.pos).collect::<Vec<_>>(), [9000]);
        let back = TS.replace("pts=248400|dts=241200", "pts=100000|dts=93000");
        assert!(parse(&back, None, "mpegts").unwrap().rows.is_empty());
        // Sound whose clock jumps 6 s: FFmpeg would move it back after the jump.
        let jump = TS.replace("pts=240720|dts=240720", "pts=780720|dts=780720");
        assert!(parse(&jump, None, "mpegts").unwrap().rows.is_empty());
        let gap = TS.replace("pts=240720|dts=240720", "pts=600720|dts=600720");
        assert_eq!(parse(&gap, None, "mpegts").unwrap().rows.len(), 2);
    }

    #[test]
    fn reads_from_rows_from_earlier_or_from_the_start() {
        let e = parse(TS, None, "mpegts").unwrap();
        // Microseconds as flicks, rounded up so that FFmpeg reads them back the same.
        let t = |us: i64| Time((us * 7056 + 9) / 10);
        let read = |e: &Entries, stream, zero, from| {
            let r = seek(Some(e), &[stream], t(zero), t(from));
            let shift = match stream {
                Stream::Video => r.video,
                Stream::Audio => r.audio,
            };
            (s(&r.args), shift.filters(), micros(r.head))
        };
        // Picture from 1.3 s (a key frame at 1.301333 s of source time): the first row, 0.778667 s
        // before the seek point, which is 70080 units of 1/90000 s after where FFmpeg counts from
        // (the first video there) and 203280 after the container's start.
        assert_eq!(
            read(&e, Stream::Video, 800_000, 1_300_000),
            (
                ["-skip_initial_bytes", "564", "-ss", "0"]
                    .map(String::from)
                    .to_vec(),
                "trim=start_pts=70080,setpts=PTS-70080,".to_string(),
                778_667
            )
        );
        // Read from later than the seek point: timestamps moved on.
        assert_eq!(
            read(&e, Stream::Video, 1_000_000, 1_301_333),
            (
                ["-skip_initial_bytes", "32524", "-ss", "0"]
                    .map(String::from)
                    .to_vec(),
                "setpts=PTS+27120,".to_string(),
                0
            )
        );
        // Sound settles for 0.1 s before the first sample kept, and is cut by microseconds.
        assert_eq!(
            read(&e, Stream::Audio, 1_300_000, 1_300_000),
            (
                ["-skip_initial_bytes", "564", "-ss", "0"]
                    .map(String::from)
                    .to_vec(),
                "atrim=start=1.300000,asetpts=PTS-round(1.300000*SR),".to_string(),
                1_300_000
            )
        );
        // Picture and sound from one input: FFmpeg counts from the earlier of them.
        let both = seek(
            Some(&e),
            &[Stream::Video, Stream::Audio],
            t(1_300_000),
            t(1_300_000),
        );
        assert_eq!(
            (s(&both.args)[1].as_str(), both.video.filters(), both.audio),
            (
                "564",
                "trim=start_pts=117000,setpts=PTS-117000,".to_string(),
                Shift::Micros(1_300_000)
            )
        );
        // Before the first row: from the start, counted from where the picture starts.
        assert_eq!(
            read(&e, Stream::Video, 0, 0),
            (
                ["-ss", "0"].map(String::from).to_vec(),
                "setpts=PTS+1920,".to_string(),
                0
            )
        );
        // Far into a file without rows: from the start all the same, the graph moves it all.
        let far = Entries {
            rows: Vec::new(),
            ..e.clone()
        };
        assert_eq!(
            read(&far, Stream::Video, 1_500_000_000, 1_500_000_000),
            (
                ["-ss", "0"].map(String::from).to_vec(),
                "trim=start_pts=134998080,setpts=PTS-134998080,".to_string(),
                1_499_978_667
            )
        );
        let ogg = Entries {
            start: 0,
            discont: true,
            video: Some(0),
            audio: Some(0),
            tb: Some((1, 1000)),
            lead: Some(OGG_LEAD),
            rows: Vec::new(),
        };
        assert_eq!(
            read(&ogg, Stream::Audio, 2_500_000, 2_500_000),
            (
                ["-ss", "1.500000"].map(String::from).to_vec(),
                "atrim=start=1.000000,asetpts=PTS-round(1.000000*SR),".to_string(),
                1_000_000
            )
        );
        // An Ogg stream that starts after the container: FFmpeg would move a seek.
        let late = Entries {
            video: Some(40_000),
            ..ogg
        };
        assert_eq!(
            read(&late, Stream::Video, 2_500_000, 2_500_000),
            (
                ["-ss", "0"].map(String::from).to_vec(),
                "trim=start_pts=2460,setpts=PTS-2460,".to_string(),
                2_460_000
            )
        );
        let raw = Entries {
            discont: false,
            lead: None,
            ..late.clone()
        };
        assert_eq!(
            read(&raw, Stream::Video, 2_500_000, 2_500_000).1,
            "trim=start_pts=2500,setpts=PTS-2500,"
        );
        // Read whole: counted from the container's start.
        let w = whole(Some(&e), &[Stream::Video]);
        assert!(w.args.is_empty());
        assert_eq!(w.video.filters(), "setpts=PTS+1920,");
        assert_eq!(
            whole(Some(&late), &[Stream::Video]).video.filters(),
            "setpts=PTS+40,"
        );
        let sound = Entries {
            audio: Some(21_333),
            ..late
        };
        assert_eq!(
            whole(Some(&sound), &[Stream::Audio]).audio.filters(),
            "asetpts=PTS+round(0.021333*SR),"
        );
        let both = whole(Some(&e), &[Stream::Video, Stream::Audio]);
        assert_eq!(
            (both.video, both.audio),
            (Shift::Ticks(0), Shift::Micros(0))
        );
        assert_eq!(both.video.filters() + &both.audio.filters(), "");
        assert_eq!(whole(Some(&raw), &[Stream::Video]).video, Shift::None);
        // Without entries: the seek as before, from earlier with the timestamps put back.
        let before = seek(None, &[Stream::Video], t(1_250_000), t(750_000));
        assert_eq!(
            s(&before.args),
            ["-ss", "0.750000000", "-itsoffset", "-0.500000000"]
        );
        assert_eq!(
            (before.video, before.audio, before.head),
            (Shift::None, Shift::None, Time::ZERO)
        );
        assert_eq!(
            s(&seek(None, &[Stream::Video], t(1_000_000), t(1_250_000)).args),
            ["-ss", "1.250000000", "-itsoffset", "0.250000000"]
        );
        assert!(needed("mpegts") && needed("mpeg") && needed("ogg") && needed("mpegvideo"));
        assert!(!needed("mov,mp4,m4a,3gp,3g2,mj2") && !needed("matroska,webm"));
    }

    #[test]
    fn clocks_put_frames_at_their_source_times() {
        let avi = Clock {
            tb: (1, 25),
            start: 0,
        };
        let s = |secs: i64, ms: i64| Time(secs * FLICKS + ms * FLICKS / 1000);
        // Read from 5.512 s for an in point at 6.012 s: FFmpeg moves the timestamps by -137.8
        // frames, rounded to -138; the graph takes the rest in flicks, so that frame j lies at
        // j/25 s - 6.012 s exactly.
        let o = offset(None, &avi, s(5, 512), s(5, 512));
        assert_eq!(o, -138);
        let n = exact(&avi, o, s(6, 12));
        assert_eq!(n, s(6, 12).0 - 138 * 28_224_000);
        for j in [150i64, 151, 160] {
            assert_eq!((j + o) * 28_224_000 - n, j * 28_224_000 - s(6, 12).0);
        }
        // Read later with the timestamps put back (`Seek::Kept`): the same.
        assert_eq!(offset(None, &avi, s(5, 512), s(7, 512)), o);
        // From the file's start.
        assert_eq!(offset(None, &avi, Time::ZERO, Time::ZERO), 0);
        assert_eq!(exact(&avi, 0, s(0, 412)), s(0, 412).0);
        // A source read as its entries say: its shift counts from the start of the streams
        // read, as `-ss` at zero would.
        let ogg = Entries {
            start: 0,
            discont: true,
            video: Some(0),
            audio: Some(0),
            tb: Some((1, 25)),
            lead: Some(OGG_LEAD),
            rows: Vec::new(),
        };
        assert_eq!(offset(Some(&ogg), &avi, s(5, 512), s(4, 512)), -138);
        // 29.97 fps in MXF whose clock starts at 21.333 ms: units are not whole microseconds.
        let mxf = Clock {
            tb: (1001, 30000),
            start: 21_333,
        };
        let o = offset(None, &mxf, s(1, 0), s(1, 0));
        // -(1 s + 21.333 ms) is -30.6342 units.
        assert_eq!(o, -31);
        // -31 units are -729849120 flicks; the start 15052564.8 flicks, rounded.
        assert_eq!(
            exact(&mxf, o, s(1, 500)),
            -729_849_120 + 15_052_565 + s(1, 500).0
        );
        // A proxy's units of 1/12288 s are 57421.875 flicks: halves of a flick round up.
        let mov = Clock {
            tb: (1, 12288),
            start: 0,
        };
        assert_eq!(exact(&mov, -4, Time::ZERO), -229_687);
        assert_eq!(exact(&mov, 4, Time::ZERO), 229_688);
        // Where the first frame at or after a time may lie.
        assert_eq!(unit_at_or_after(&avi, s(1, 0)), 25);
        assert_eq!(unit_at_or_after(&avi, Time(s(1, 0).0 + 1)), 26);
        assert_eq!(time_of_unit(&avi, 26), s(1, 40));
        assert_eq!(unit_at_or_after(&mxf, s(1, 0)), 31);
        assert_eq!(time_of_unit(&mxf, 31).0, 31 * 23_543_520 - 15_052_565);
    }

    #[test]
    fn clocks_are_read_from_ffprobe_or_fail() {
        let c = |tb, start| Ok(Some(Clock { tb, start }));
        assert_eq!(
            parse_clock("stream|time_base=1/25\nformat|start_time=0.000000\n"),
            c((1, 25), 0)
        );
        // FFmpeg 6 lists side data after the fields asked for.
        assert_eq!(
            parse_clock(
                "stream|time_base=1001/30000|side_datum|side_data_type=CPB properties\nformat|start_time=1.400000\n"
            ),
            c((1001, 30000), 1_400_000)
        );
        // Of the first video stream only; no start: FFmpeg counts from 0.
        assert_eq!(
            parse_clock("stream|time_base=1/24\nstream|time_base=1/90000\nformat|start_time=N/A\n"),
            c((1, 24), 0)
        );
        // No video: no clock.
        assert_eq!(parse_clock("format|start_time=0.000000\n"), Ok(None));
        // A time base that cannot be read fails, so that no frame is timed by a guess.
        for bad in [
            "stream|time_base=0/1\n",
            "stream|time_base=N/A\n",
            "stream|codec_name=h264\n",
        ] {
            assert!(parse_clock(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sound_start_counts_from_the_container() {
        // An MPEG-TS whose sound starts 0.578667 s after its picture.
        assert_eq!(
            parse_sound_start("stream|start_time=1.978667\nformat|start_time=1.400000\n"),
            Some(578_667)
        );
        assert_eq!(
            parse_sound_start("stream|start_time=0.000000\nformat|start_time=0.000000\n"),
            Some(0)
        );
        // WAV: no starts at all.
        assert_eq!(
            parse_sound_start("stream|start_time=N/A\nformat|start_time=N/A\n"),
            Some(0)
        );
        // No sound.
        assert_eq!(parse_sound_start("format|start_time=0.000000\n"), None);
    }

    #[test]
    fn microseconds_are_those_ffmpeg_reads() {
        // 1001/30000 s: 33366.666… µs, printed 0.033366667, read 0.033366.
        let t = Time(FLICKS * 1001 / 30000);
        assert_eq!(t.decimal_secs(), "0.033366667");
        assert_eq!(micros(t), 33_366);
        assert_eq!(parse_micros("1.458667"), Some(1_458_667));
        assert_eq!(parse_micros("-0.021"), Some(-21_000));
        assert_eq!(rescale(133_201, (1, 90_000)), 1_480_011);
        assert_eq!(rescale(-1, (1, 90_000)), -11);
    }
}
