//! Flicker of artificial light taken out of footage (D79): the whole source is read small and
//! measured (`cinecut_perception::flicker`), and the gains that undo what was found are kept as a
//! video of a few pixels, one frame for each of the source's (`Light`). Renders multiply every
//! decoded frame by its gains before anything else is done to it, so speed, effects, ranges and
//! parts see even footage.

use crate::backend::Backend;
use crate::entry::{self, Stream};
use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use cinecut_model::entry::Entries;
use cinecut_model::plan::{Light, SourcePicture};
use cinecut_model::time::{FLICKS, Rate, Time};
use cinecut_perception::flicker::{Analyzer, Axis, Flicker, GAINS, PARTS, SIDE, STRETCH};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// What was found in a source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Found {
    pub lift: f64,
    /// The strongest wave: how often a second the picture pulses, how deep (its mean relative
    /// amplitude), and how many bands of it are in the frame at once.
    pub hz: f64,
    pub depth: f64,
    pub bands: f64,
    /// The bands stand upright.
    pub across: bool,
}

/// A stored value of 1 is this gain.
const MOST: f32 = 8.0;
/// A gain is shown from at most this long (µs) before its frame.
const EARLY: i64 = 500_000;

/// The matrix and range of a source's values, as `scale` names them.
fn values(p: &SourcePicture) -> (&'static str, &'static str) {
    let matrix = match (&p.hdr, p.bt601) {
        (Some(_), _) => "bt2020",
        (None, true) => "bt601",
        (None, false) => "bt709",
    };
    (matrix, if p.full_range { "pc" } else { "tv" })
}

/// The filters that even out the light of input `k`, whose timestamps are 0 at source time
/// `from`, each followed by a comma; the source's matrix, range and size stay, in 4:4:4 of 10
/// bits. `multiply128` is a gain about the middle of the range: the values are first moved there
/// (and made small enough that what becomes brighter is not cut before white). The frames end
/// with the input's (`shortest`; the gains go on, `Gains::end`), or its last one would be repeated
/// for all the gains that follow.
pub(crate) fn evened(l: &Light, k: usize, from: Time) -> String {
    let (matrix, range) = values(&l.picture);
    let space = match matrix {
        "bt2020" => "bt2020nc",
        "bt601" => "smpte170m",
        m => m,
    };
    let s = 0.46 / (1.0 + l.lift);
    let up = l.lift * 65535.0;
    let each = |e: String| format!("lutrgb=r='{e}':g='{e}':b='{e}'");
    let (into, out) = (
        each(format!("32768+(val+{up:.3})*{s:.9}")),
        each(format!("(val-32768)/{s:.9}-{up:.3}")),
    );
    let (rgb, yuv) = match l.alpha {
        true => ("gbrap16le", "yuva444p10le"),
        false => ("gbrp16le", "yuv444p10le"),
    };
    let (w, h) = l.size;
    let shift = Time(Light::LATE.0 + from.0);
    // The gains of the first frame may be shown from half a second before it.
    let start = shift.saturating_sub(Time(FLICKS)).max(Time::ZERO);
    format!(
        "scale=flags=bicubic+accurate_rnd+full_chroma_int:in_color_matrix={matrix}:in_range={range},format={rgb},{into}[lit{k}];\
         movie=filename={}:f=matroska,trim=start={},setpts=PTS-{}/TB,scale={w}:{h}:flags=bilinear+accurate_rnd,format={rgb}[gain{k}];\
         [lit{k}][gain{k}]blend=c0_mode=multiply128:c1_mode=multiply128:c2_mode=multiply128:shortest=1,{out},\
         scale=flags=bicubic+accurate_rnd+full_chroma_int:out_color_matrix={matrix}:out_range={range},format={yuv},setparams=colorspace={space}:range={range},",
        quoted(&l.file),
        start.decimal_secs(),
        shift.decimal_secs(),
    )
}

/// A path as the value of a filter's option: escaped for the options, then quoted for the graph.
fn quoted(path: &Path) -> String {
    let mut s = String::new();
    for c in path.to_string_lossy().chars() {
        if matches!(c, '\\' | '\'' | ':') {
            s.push('\\');
        }
        s.push(c);
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Read the source whole and measure its flicker; the gains go to `out` (written whole or not at
/// all). `None`, and no file, when there is none.
#[allow(clippy::too_many_arguments)]
pub fn measure(
    backend: &Backend,
    path: &Path,
    entries: Option<&Entries>,
    picture: &SourcePicture,
    (duration, rate): (Time, Rate),
    hwaccel: Option<&str>,
    out: &Path,
    cancel: &CancelToken,
) -> Result<Option<Found>, MediaError> {
    if hwaccel.is_some() {
        // A hardware decoder that fails falls back to software; a cancellation does not.
        match measure_once(
            backend,
            path,
            entries,
            picture,
            (duration, rate),
            hwaccel,
            out,
            cancel,
        ) {
            Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
            Ok(f) => return Ok(f),
            Err(_) => {}
        }
    }
    measure_once(
        backend,
        path,
        entries,
        picture,
        (duration, rate),
        None,
        out,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn measure_once(
    backend: &Backend,
    path: &Path,
    entries: Option<&Entries>,
    picture: &SourcePicture,
    (duration, rate): (Time, Rate),
    hwaccel: Option<&str>,
    out: &Path,
    cancel: &CancelToken,
) -> Result<Option<Found>, MediaError> {
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "info"]
        .iter()
        .map(OsString::from)
        .collect();
    match hwaccel {
        Some(hw) => args.extend(["-hwaccel".into(), hw.into()]),
        None => args.extend(crate::decode::threads()),
    }
    let read = entry::whole(entries, &[Stream::Video]);
    args.extend(read.args);
    args.extend(["-protocol_whitelist", "file", "-i"].map(OsString::from));
    args.push(Backend::input(path));
    args.extend(
        [
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-dn",
            "-fps_mode",
            "passthrough",
            "-vf",
        ]
        .map(OsString::from),
    );
    let (matrix, range) = values(picture);
    args.push(
        format!(
            "{}settb=1/1000000,scale={SIDE}:{SIDE}:flags=area+accurate_rnd:in_color_matrix={matrix}:in_range={range},format=rgb48le,showinfo",
            read.video.filters()
        )
        .into(),
    );
    args.extend(["-f", "rawvideo", "-pix_fmt", "rgb48le", "pipe:1"].map(OsString::from));
    let frame = SIDE * SIDE * 6;
    let secs = duration.as_secs_f64().max(0.0);
    let expected = (secs * rate.as_f64()).max(1.0);
    // Stretches of about the same length.
    let stretch = (expected / (expected / STRETCH as f64).ceil()).ceil() as usize + 2;
    let (progress, mut seen) = (cancel.progress(), 0.0);
    let mut gains = Gains::new(out);
    let mut px: Vec<u16> = Vec::with_capacity(frame / 2);
    let mut an = Analyzer::new();
    let mut times: Vec<i64> = Vec::new();
    let mut failed = None;
    let fin = process::run_frames(
        &backend.ffmpeg,
        &args,
        Limits {
            timeout: Duration::from_secs(120 + (secs * 3.0) as u64),
            max_stdout: usize::MAX,
        },
        cancel,
        frame,
        pts,
        &mut |buf, line| {
            let Some(t) = line.parse::<i64>().ok().filter(|_| buf.len() == frame) else {
                return true;
            };
            if an.frames() >= stretch {
                let whole = std::mem::take(&mut an);
                if let Err(e) = gains.add(whole, &times) {
                    failed = Some(e);
                    return false;
                }
                times.clear();
            }
            px.clear();
            px.extend((buf.as_chunks::<2>().0.iter()).map(|b| u16::from_le_bytes(*b)));
            an.push(t as f64 / 1e6, &px);
            times.push(t);
            seen += 1.0;
            progress.at(seen / expected);
            true
        },
    )?;
    if let Some(e) = failed {
        return Err(e);
    }
    process::check(&fin, "measuring flicker")?;
    gains.add(an, &times)?;
    gains.end()
}

/// The timestamp of a frame as `showinfo` logs it, in units of the time base.
fn pts(line: &str) -> Option<String> {
    let i = line.find(" pts:")?;
    line[i + 5..].split_whitespace().next().map(String::from)
}

/// The file of gains as it is written, one stretch of the source after the other.
struct Gains<'a> {
    out: &'a Path,
    /// Where it is written before it is whole: a name of this run's own.
    part: PathBuf,
    file: Option<std::io::BufWriter<std::fs::File>>,
    /// Frames before the first stretch with flicker.
    even: Vec<i64>,
    last: Option<i64>,
    shown: Option<i64>,
    known: Option<(Axis, f64)>,
    found: Option<Found>,
}

impl<'a> Gains<'a> {
    fn new(out: &'a Path) -> Gains<'a> {
        static RUNS: AtomicU64 = AtomicU64::new(0);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        Gains {
            out,
            part: out.with_extension(format!("{}-{run}.part", std::process::id())),
            file: None,
            even: Vec::new(),
            last: None,
            shown: None,
            known: None,
            found: None,
        }
    }

    fn failed(&self, e: impl std::fmt::Display) -> MediaError {
        MediaError::Io(format!("cannot write '{}': {e}", self.out.display()))
    }

    fn add(&mut self, an: Analyzer, times: &[i64]) -> Result<(), MediaError> {
        let mut rows: Vec<f32> = Vec::new();
        let found = an.finish(self.known, &mut |_, g| rows.extend_from_slice(g));
        match &found {
            Some(f) => {
                self.known = Some((f.axis, f.lift));
                let new = summary(f);
                if self.found.as_ref().is_none_or(|old| old.depth < new.depth) {
                    self.found = Some(new);
                }
            }
            None if self.known.is_none() => {
                self.even.extend(times);
                return Ok(());
            }
            None => {}
        }
        if self.file.is_none() {
            if let Some(dir) = self.part.parent() {
                std::fs::create_dir_all(dir).map_err(|e| self.failed(e))?;
            }
            let f = std::fs::File::create(&self.part).map_err(|e| self.failed(e))?;
            self.file = Some(std::io::BufWriter::new(f));
            let head = mkv::head(self.size());
            self.write(&head)?;
            for t in std::mem::take(&mut self.even) {
                self.frame(t, None)?;
            }
        }
        for (i, t) in times.iter().enumerate() {
            self.frame(*t, rows.get(i * GAINS..(i + 1) * GAINS))?;
        }
        Ok(())
    }

    fn size(&self) -> (usize, usize) {
        match self.known {
            Some((Axis::Across, _)) => (SIDE, PARTS),
            _ => (PARTS, SIDE),
        }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), MediaError> {
        let r = self.file.as_mut().map_or(Ok(()), |f| f.write_all(bytes));
        r.map_err(|e| self.failed(e))
    }

    /// The gains of the frame shown from `t` (µs), shown from half way after the frame before.
    fn frame(&mut self, t: i64, gains: Option<&[f32]>) -> Result<(), MediaError> {
        let gap = self.last.map_or(EARLY, |l| ((t - l) / 2).clamp(0, EARLY));
        self.last = Some(t);
        let late = Light::LATE.0 / (FLICKS / 1_000_000);
        let at = (t - gap + late).max(0);
        // Two frames at one time: the first is the one shown.
        if self.shown.is_some_and(|s| at <= s) {
            return Ok(());
        }
        self.shown = Some(at);
        let (w, h) = self.size();
        let mut px = Vec::with_capacity(w * h * 6);
        for y in 0..h {
            for x in 0..w {
                let (line, part) = if w == PARTS { (y, x) } else { (x, y) };
                for c in 0..3 {
                    let g = gains.map_or(1.0, |g| g[(line * PARTS + part) * 3 + c]);
                    let v = (g / MOST * 65536.0).round().clamp(0.0, 65535.0) as u16;
                    px.extend(v.to_le_bytes());
                }
            }
        }
        self.write(&mkv::frame(at, &px))
    }

    /// One more frame long after the last: the gains never end before the source's frames do.
    fn end(mut self) -> Result<Option<Found>, MediaError> {
        if self.file.is_some() {
            let last = self.last.unwrap_or(0);
            self.frame(last + 3_600_000_000, None)?;
        }
        let Some(f) = self.file.take() else {
            return Ok(None);
        };
        f.into_inner().map_err(|e| self.failed(e.error()))?;
        std::fs::rename(&self.part, self.out).map_err(|e| self.failed(e))?;
        Ok(self.found.take())
    }
}

impl Drop for Gains<'_> {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

fn summary(f: &Flicker) -> Found {
    let w = f.waves.first();
    Found {
        lift: f.lift,
        hz: w.map_or(0.0, |w| w.hz),
        depth: w.map_or(0.0, |w| w.depth),
        bands: w.map_or(0.0, |w| w.periods.abs()),
        across: f.axis == Axis::Across,
    }
}

/// Matroska with one track of raw `rgb48le` pictures, each frame in a cluster with its time in
/// microseconds: the least that FFmpeg reads with the timestamps it was given.
mod mkv {
    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend((body.len() as u64 | 1 << 56).to_be_bytes());
        out.extend(body);
        out
    }

    fn int(id: &[u8], n: u64) -> Vec<u8> {
        el(id, &n.to_be_bytes())
    }

    pub fn head((w, h): (usize, usize)) -> Vec<u8> {
        let mut out = el(
            &[0x1A, 0x45, 0xDF, 0xA3],
            &[
                int(&[0x42, 0x86], 1),
                int(&[0x42, 0xF7], 1),
                int(&[0x42, 0xF2], 4),
                int(&[0x42, 0xF3], 8),
                el(&[0x42, 0x82], b"matroska"),
                int(&[0x42, 0x87], 4),
                int(&[0x42, 0x85], 2),
            ]
            .concat(),
        );
        // A segment of unknown length: it ends with the file.
        out.extend([0x18, 0x53, 0x80, 0x67, 0x01]);
        out.extend([0xFF; 7]);
        // Timestamps count microseconds.
        out.extend(el(
            &[0x15, 0x49, 0xA9, 0x66],
            &[
                int(&[0x2A, 0xD7, 0xB1], 1000),
                el(&[0x4D, 0x80], b"cinecut"),
                el(&[0x57, 0x41], b"cinecut"),
            ]
            .concat(),
        ));
        let picture = [
            int(&[0xB0], w as u64),
            int(&[0xBA], h as u64),
            el(&[0x2E, 0xB5, 0x24], b"RGB0"),
        ]
        .concat();
        let track = [
            int(&[0xD7], 1),
            int(&[0x73, 0xC5], 1),
            int(&[0x83], 1),
            int(&[0x9C], 0),
            el(&[0x86], b"V_UNCOMPRESSED"),
            el(&[0xE0], &picture),
        ]
        .concat();
        out.extend(el(&[0x16, 0x54, 0xAE, 0x6B], &el(&[0xAE], &track)));
        out
    }

    pub fn frame(at: i64, px: &[u8]) -> Vec<u8> {
        let block = [&[0x81, 0, 0, 0x80], px].concat();
        el(
            &[0x1F, 0x43, 0xB6, 0x75],
            &[int(&[0xE7], at as u64), el(&[0xA3], &block)].concat(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_survives_the_graph() {
        assert_eq!(quoted(Path::new("/a b/c.mkv")), "'/a b/c.mkv'");
        assert_eq!(quoted(Path::new("/a:b/c'd")), r"'/a\:b/c\'\''d'");
    }

    #[test]
    fn a_frame_is_read_from_its_line() {
        let line = "[Parsed_showinfo_3 @ 0x6000] n:   1 pts:  33367 pts_time:0.033367 duration:";
        assert_eq!(pts(line).as_deref(), Some("33367"));
        assert_eq!(pts("[out#0/rawvideo @ 0x1] video:1KiB"), None);
    }
}
