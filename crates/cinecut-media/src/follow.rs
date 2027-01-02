//! A source's frames as following an object reads them (D67): grey, small, every one with its
//! exact source time, in order.
//!
//! The times are those the renderer's rule picks frames by (D58): a frame's timestamp times its
//! time base, less the container's start, in flicks. The graph counts timestamps in flicks and
//! takes from them what the reader's seek moved them by (`entry::exact`), as renders of sources
//! with a coarse time base do, for every source.

use crate::backend::Backend;
use crate::entry::{self, Stream};
use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use cinecut_model::entry::{Clock, Entries};
use cinecut_model::time::{FLICKS, Rate, Speed, Time};
use std::ffi::OsString;
use std::path::Path;

/// A source as it is read.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub path: &'a Path,
    pub entries: Option<&'a Entries>,
    pub clock: Clock,
    /// Its frame rate: how far before a range reading starts depends on it.
    pub rate: Rate,
    /// The size of the grey frames: the display size scaled (upright, square pixels).
    pub size: (u32, u32),
    /// The hardware decoder, if any (`Capabilities::analysis_hwaccel`: the same frames, faster).
    pub hwaccel: Option<&'a str>,
}

/// How a read ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// Frames given.
    pub frames: usize,
    /// The first frame given is the source's first.
    pub starts: bool,
    /// The time of the first frame at or after the range's end; `None` when the source ends
    /// before one.
    pub next: Option<Time>,
    /// The caller stopped the read.
    pub stopped: bool,
}

/// Every frame shown in the source range `[from, to)`: the one shown at `from` (the last at or
/// before it, or the source's first), then each later one before `to`, in order. `frame` gets
/// each with its source time and returns `false` to stop.
pub fn frames(
    backend: &Backend,
    src: &Source,
    (from, to): (Time, Time),
    cancel: &CancelToken,
    frame: &mut dyn FnMut(Time, &[u8]) -> bool,
) -> Result<Ended, MediaError> {
    let (w, h) = src.size;
    let len = w as usize * h as usize;
    if len == 0 {
        return Err(MediaError::Unsupported("frames of no size".into()));
    }
    // Frames from `zero` on are decoded: enough before `from` to hold the frame shown there.
    let keep = Time(FLICKS / 2).max(src.rate.frames_to_time(3));
    let zero = from.saturating_sub(keep).max(Time::ZERO);
    let start = crate::decode::lead(src.entries, zero);
    let read = entry::seek(src.entries, &[Stream::Video], zero, start);
    let n = entry::exact(
        &src.clock,
        entry::offset(src.entries, &src.clock, zero, start),
        Time::ZERO,
    );
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "info"]
        .iter()
        .map(OsString::from)
        .collect();
    if let Some(hw) = src.hwaccel {
        args.extend(["-hwaccel".into(), hw.into()]);
    } else {
        args.extend(crate::decode::threads());
    }
    args.extend(["-protocol_whitelist".into(), "file".into()]);
    args.extend(read.args);
    args.push("-i".into());
    args.push(Backend::input(src.path));
    for a in [
        "-map",
        "0:v:0",
        "-an",
        "-sn",
        "-dn",
        "-fps_mode",
        "passthrough",
    ] {
        args.push(a.into());
    }
    args.push("-vf".into());
    args.push(
        format!(
            "{}settb=1/{FLICKS},{},scale={w}:{h}:flags=area,format=gray,showinfo",
            read.video.filters(),
            crate::render::exact_setpts(Speed::ONE, n)
        )
        .into(),
    );
    for a in ["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"] {
        args.push(a.into());
    }
    let mut out = Ended {
        frames: 0,
        starts: false,
        next: None,
        stopped: false,
    };
    let mut pending: Option<(Time, Vec<u8>)> = None;
    let (mut decoded, mut last, mut bad) = (0usize, None::<Time>, None::<String>);
    let mut give = |t: Time, px: &[u8], first: bool, out: &mut Ended| -> bool {
        if out.frames == 0 {
            out.starts = zero == Time::ZERO && first;
        }
        out.frames += 1;
        let more = frame(t, px);
        out.stopped = !more;
        more
    };
    let fin = process::run_frames(
        &backend.ffmpeg,
        &args,
        Limits {
            timeout: process::STALL,
            max_stdout: usize::MAX,
        },
        cancel,
        len,
        pts_flicks,
        &mut |px, line| {
            let t = match line.parse::<i64>() {
                Ok(t) if px.len() == len => Time(t),
                _ => {
                    bad = Some(format!("a frame of {} bytes at '{line}'", px.len()));
                    return false;
                }
            };
            if last.is_some_and(|l| t <= l) {
                bad = Some(format!("frame times that do not increase at {}", t.clock()));
                return false;
            }
            last = Some(t);
            decoded += 1;
            if t <= from {
                pending = Some((t, px.to_vec()));
                return true;
            }
            if let Some((pt, p)) = pending.take()
                && !give(pt, &p, decoded == 2, &mut out)
            {
                return false;
            }
            if t >= to {
                out.next = Some(t);
                return false;
            }
            give(t, px, decoded == 1, &mut out)
        },
    )?;
    if let Some(why) = bad {
        return Err(MediaError::Parse(format!("reading frames: {why}")));
    }
    if out.next.is_none() && !out.stopped {
        process::check(&fin, "reading frames")?;
        // Nothing after `from`: the frame shown there is the last.
        if let Some((pt, p)) = pending.take() {
            give(pt, &p, decoded == 1, &mut out);
        }
    }
    Ok(out)
}

/// The timestamp `showinfo` logs for a frame (flicks, after `settb`).
fn pts_flicks(line: &str) -> Option<String> {
    let i = line.find(" pts:")?;
    let rest = line[i + 5..].trim_start();
    Some(rest.split_whitespace().next().unwrap_or("").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn showinfo_gives_its_timestamp() {
        let line = "[Parsed_showinfo_3 @ 0x6000] n:   2 pts:  47040000 pts_time:0.0666667 duration:23520000";
        assert_eq!(pts_flicks(line).as_deref(), Some("47040000"));
        let first = "[Parsed_showinfo_3 @ 0x6000] n:   0 pts:      0 pts_time:0";
        assert_eq!(pts_flicks(first).as_deref(), Some("0"));
        assert_eq!(
            pts_flicks("[Parsed_showinfo_3 @ 0x6000]   side data - display matrix"),
            None
        );
        assert_eq!(
            pts_flicks("frame=   10 fps=0.0 q=-0.0 size=N/A time=00:00:00.33"),
            None
        );
    }
}
