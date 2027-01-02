//! Frame extraction and streaming analysis decodes.

use crate::backend::Backend;
use crate::entry::{self, Stream};
use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use cinecut_model::entry::{Clock, Entries};
use cinecut_model::plan::SourcePicture;
use cinecut_model::project::fnv1a64;
use cinecut_model::time::{Rate, Time};
use cinecut_perception::audio::{AudioAnalysis, AudioAnalyzer, AudioParams};
use cinecut_perception::image::Image;
use cinecut_perception::video::{VideoAnalysis, VideoAnalyzer, VideoParams};
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// Analysis frame size: tiny luma frames are enough for cut, black and freeze detection.
pub const ANALYSIS_W: usize = 64;
pub const ANALYSIS_H: usize = 36;

fn os(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// Where to start reading a source for frames from `t` on: `render::SEEK_LEAD` earlier when it
/// is sought, as renders read it (a fragmented MP4 sought to `t` itself lands on a key frame shown
/// after a frame at `t` now and then, D57); where its entries say otherwise.
pub(crate) fn lead(entries: Option<&Entries>, t: Time) -> Time {
    match entries {
        None => t.saturating_sub(crate::render::SEEK_LEAD).max(Time::ZERO),
        Some(_) => t,
    }
}

/// Fit a display size into `max_w` x `max_h`, preserving aspect, with even dimensions.
pub fn fit_size(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (sw, sh) = (src_w.max(2) as f64, src_h.max(2) as f64);
    let scale = (max_w as f64 / sw).min(max_h as f64 / sh).min(1.0);
    let even = |v: f64| ((v.round() as u32) / 2 * 2).max(2);
    (even(sw * scale), even(sh * scale))
}

/// How decoded frames become RGB. The default follows the file's colour tags (FFmpeg's
/// defaults where it has none); [`Look::of`] shows a source as renders treat it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Look {
    /// Options of the fitting `scale` (matrix, range).
    scale: String,
    /// Filters between the fitting `scale` and the RGB conversion (tone mapping).
    then: String,
}

impl Look {
    /// The conversion renders apply to this source: the BT.601 or BT.709 matrix by the same
    /// rule (untagged standard definition is BT.601, everything else not tagged BT.601 is
    /// BT.709), full range read as such, HDR tone-mapped when this FFmpeg can (otherwise
    /// shown as its tags say, untone-mapped).
    pub fn of(backend: &Backend, p: &SourcePicture) -> Look {
        if p.hdr.is_some() {
            return Look {
                scale: String::new(),
                then: if backend.caps.tonemap {
                    crate::render::tonemap(p)
                } else {
                    String::new()
                },
            };
        }
        let mut scale = format!(
            ":in_color_matrix={}",
            if p.bt601 { "bt601" } else { "bt709" }
        );
        if p.full_range {
            scale.push_str(":in_range=pc");
        }
        Look {
            scale,
            then: String::new(),
        }
    }

    /// A key for caching frames decoded this way (0 for the default).
    pub fn key(&self) -> u64 {
        if *self == Look::default() {
            0
        } else {
            fnv1a64(format!("{}|{}", self.scale, self.then).as_bytes())
        }
    }

    /// Scale to exactly `w` x `h` and convert to packed RGB. Without the two flags the converter
    /// rounds down and halves the chroma: up to 3 levels of 255 too dark in greys, 8 in colours.
    fn filter(&self, w: u32, h: u32) -> String {
        format!(
            "scale={w}:{h}:flags=bicubic+accurate_rnd+full_chroma_int{},{}format=rgb24",
            self.scale, self.then
        )
    }
}

/// Decode the frame presented at source time `t` (the first frame at or after `t`), scaled
/// to exactly `w` x `h`.
pub fn extract_frame(
    backend: &Backend,
    path: &Path,
    t: Time,
    w: u32,
    h: u32,
    cancel: &CancelToken,
) -> Result<Image, MediaError> {
    frame_at(
        backend,
        path,
        (None, None),
        t,
        w,
        h,
        &Look::default(),
        cancel,
    )
}

/// The time a reader of a source with a coarse `clock` is told for the first frame at or after
/// `t`: the first unit of its time base at or after `t`, where FFmpeg's rounding to a unit
/// changes nothing (D58). Others are told `t`.
fn on_clock(clock: Option<&Clock>, t: Time) -> Time {
    clock.map_or(t, |c| entry::time_of_unit(c, entry::unit_at_or_after(c, t)))
}

#[allow(clippy::too_many_arguments)]
fn frame_at(
    backend: &Backend,
    path: &Path,
    (entries, clock): (Option<&Entries>, Option<&Clock>),
    t: Time,
    w: u32,
    h: u32,
    look: &Look,
    cancel: &CancelToken,
) -> Result<Image, MediaError> {
    let mut args = os(&[
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file",
    ]);
    let t = on_clock(clock, t.max(Time::ZERO));
    let read = entry::seek(entries, &[Stream::Video], t, lead(entries, t));
    args.extend(read.args);
    args.push("-i".into());
    args.push(Backend::input(path));
    args.extend(os(&[
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-an",
        "-sn",
        "-dn",
        "-vf",
    ]));
    args.push(format!("{}{}", read.video.filters(), look.filter(w, h)).into());
    args.extend(os(&["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]));
    let expect = w as usize * h as usize * 3;
    let (out, fin) = process::run(
        &backend.ffmpeg,
        &args,
        Limits {
            timeout: Duration::from_secs(60),
            max_stdout: expect + 1,
        },
        cancel,
    )?;
    process::check(&fin, "frame extraction")?;
    if out.len() < expect {
        return Err(MediaError::Failed {
            what: format!("frame extraction at {}", t.clock()),
            code: None,
            stderr: "no frame at this time (past the end of the stream?)".into(),
        });
    }
    Image::from_rgb(w, h, out[..expect].to_vec())
        .ok_or_else(|| MediaError::Parse("frame size mismatch".into()))
}

/// More frames than this, closer together than `DENSE_SPACING` on average, are decoded in
/// one sequential pass instead of one seek each.
pub const DENSE_MIN_FRAMES: usize = 8;
pub const DENSE_SPACING: Time = Time(2 * cinecut_model::time::FLICKS);
/// Neighbouring picks at least this far apart (longer than a frame at 10 fps or more), so no
/// two fall on one source frame — a sequential pass would give the second one the next frame.
pub const DENSE_MIN_GAP: Time = Time(cinecut_model::time::FLICKS / 10);

/// A `select` expression that passes, in order, the first frame at or after each of the
/// sorted `offsets` (seconds from the seek point).
fn select_expr(offsets: &[f64]) -> String {
    let mut e = "0".to_string();
    for (k, t) in offsets.iter().enumerate().rev() {
        e = format!("if(eq(selected_n,{k}),gte(t,{t:.6}),{e})");
    }
    e
}

/// Decode the frames at the sorted `times` (at least `DENSE_MIN_GAP` apart) in one pass from the first: each is the
/// first frame at or after its time, exactly what `extract_frame` returns. `None` when the
/// pass yields a different number of frames (two times on one frame, past the end).
pub fn extract_sequential(
    backend: &Backend,
    path: &Path,
    times: &[Time],
    w: u32,
    h: u32,
    cancel: &CancelToken,
) -> Option<Vec<Image>> {
    sequential(
        backend,
        path,
        (None, None),
        times,
        w,
        h,
        &Look::default(),
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn sequential(
    backend: &Backend,
    path: &Path,
    (entries, clock): (Option<&Entries>, Option<&Clock>),
    times: &[Time],
    w: u32,
    h: u32,
    look: &Look,
    cancel: &CancelToken,
) -> Option<Vec<Image>> {
    let (first, last) = (*times.first()?, *times.last()?);
    let (start, offsets): (Time, Vec<f64>) = match clock {
        None => {
            let start = first.max(Time::ZERO);
            let offsets = times
                .iter()
                .map(|t| t.saturating_sub(start).as_secs_f64())
                .collect();
            (start, offsets)
        }
        // On a coarse clock: the first unit at or after each time, compared half a unit early,
        // so that no rounding of a time that lies on a frame passes it by (D58). Two times on
        // one unit would need one frame twice: one seek each then.
        Some(c) => {
            let units: Vec<i64> = (times.iter())
                .map(|&t| entry::unit_at_or_after(c, t.max(Time::ZERO)))
                .collect();
            if units.windows(2).any(|u| u[1] <= u[0]) {
                return None;
            }
            let (num, den) = (c.tb.0 as f64, c.tb.1 as f64);
            let offsets = (units.iter())
                .map(|u| (2 * (u - units[0]) - 1) as f64 * num / (2.0 * den))
                .collect();
            (entry::time_of_unit(c, units[0]), offsets)
        }
    };
    let mut args = os(&[
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file",
    ]);
    let read = entry::seek(entries, &[Stream::Video], start, lead(entries, start));
    args.extend(read.args);
    args.push("-i".into());
    args.push(Backend::input(path));
    args.extend(os(&["-map", "0:v:0", "-an", "-sn", "-dn", "-vf"]));
    args.push(
        format!(
            "{}select='{}',{}",
            read.video.filters(),
            select_expr(&offsets),
            look.filter(w, h)
        )
        .into(),
    );
    args.extend(os(&["-fps_mode", "passthrough", "-frames:v"]));
    args.push(times.len().to_string().into());
    args.extend(os(&["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]));
    let frame = w as usize * h as usize * 3;
    let span = last.saturating_sub(first).as_secs_f64();
    let (out, fin) = process::run(
        &backend.ffmpeg,
        &args,
        Limits {
            timeout: Duration::from_secs(60 + (span * 2.0) as u64),
            max_stdout: frame * times.len() + 1,
        },
        cancel,
    )
    .ok()?;
    process::check(&fin, "frame extraction").ok()?;
    if out.len() != frame * times.len() {
        return None;
    }
    out.chunks_exact(frame)
        .map(|c| Image::from_rgb(w, h, c.to_vec()))
        .collect()
}

/// Extract several frames; results keep the order of `times`. Dense picks (more than
/// `DENSE_MIN_FRAMES`, `DENSE_SPACING` apart on average or closer) are decoded in one
/// sequential pass, which reads each group of pictures once; otherwise (or when that pass does
/// not yield every frame) each frame is a seek, with bounded parallelism.
pub fn extract_frames(
    backend: &Backend,
    path: &Path,
    times: &[Time],
    w: u32,
    h: u32,
    cancel: &CancelToken,
) -> Vec<Result<Image, MediaError>> {
    extract_source_frames(
        backend,
        path,
        (None, None),
        times,
        w,
        h,
        &Look::default(),
        cancel,
    )
}

/// [`extract_frames`] of a source, read as its `entries` say (`entry::seek`) and found on its
/// `clock` when it has a coarse time base (D58), converted to RGB the way `look` says.
#[allow(clippy::too_many_arguments)]
pub fn extract_source_frames(
    backend: &Backend,
    path: &Path,
    (entries, clock): (Option<&Entries>, Option<&Clock>),
    times: &[Time],
    w: u32,
    h: u32,
    look: &Look,
    cancel: &CancelToken,
) -> Vec<Result<Image, MediaError>> {
    if times.len() > DENSE_MIN_FRAMES {
        let mut order: Vec<usize> = (0..times.len()).collect();
        order.sort_by_key(|&i| times[i]);
        let sorted: Vec<Time> = order.iter().map(|&i| times[i]).collect();
        let distinct = sorted
            .windows(2)
            .all(|p| p[1].saturating_sub(p[0]) >= DENSE_MIN_GAP);
        let span = sorted[sorted.len() - 1].saturating_sub(sorted[0]);
        if distinct
            && span.0 / (sorted.len() as i64) <= DENSE_SPACING.0
            && let Some(images) =
                sequential(backend, path, (entries, clock), &sorted, w, h, look, cancel)
        {
            let mut out: Vec<Option<Image>> = (0..times.len()).map(|_| None).collect();
            for (img, &i) in images.into_iter().zip(&order) {
                out[i] = Some(img);
            }
            return out
                .into_iter()
                .map(|i| i.ok_or_else(|| MediaError::Parse("frame missing".into())))
                .collect();
        }
    }
    extract_each(backend, path, (entries, clock), times, w, h, look, cancel)
}

/// One seek per frame, with bounded parallelism.
#[allow(clippy::too_many_arguments)]
fn extract_each(
    backend: &Backend,
    path: &Path,
    read: (Option<&Entries>, Option<&Clock>),
    times: &[Time],
    w: u32,
    h: u32,
    look: &Look,
    cancel: &CancelToken,
) -> Vec<Result<Image, MediaError>> {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 6);
    let mut results: Vec<Option<Result<Image, MediaError>>> =
        (0..times.len()).map(|_| None).collect();
    for (chunk_idx, chunk) in times.chunks(workers).enumerate() {
        let out: Vec<Result<Image, MediaError>> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|&t| s.spawn(move || frame_at(backend, path, read, t, w, h, look, cancel)))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(MediaError::Io("extraction thread panicked".into()))
                    })
                })
                .collect()
        });
        for (k, r) in out.into_iter().enumerate() {
            results[chunk_idx * workers + k] = Some(r);
        }
    }
    results
        .into_iter()
        .map(|r| r.unwrap_or(Err(MediaError::Cancelled)))
        .collect()
}

fn pts_time(line: &str) -> Option<String> {
    let i = line.find(" pts_time:")?;
    let rest = &line[i + 10..];
    Some(rest.split_whitespace().next().unwrap_or("").to_string())
}

fn analysis_timeout(duration: Time) -> Limits {
    let secs = 120 + (duration.as_secs_f64().max(0.0) * 3.0) as u64;
    Limits {
        timeout: Duration::from_secs(secs),
        max_stdout: usize::MAX,
    }
}

/// Measure the sharpness of every shot's representative frame (decoded fitted into 320x320
/// for a source of display size `display`).
pub fn measure_sharpness(
    backend: &Backend,
    path: &Path,
    entries: Option<&Entries>,
    shots: &mut [cinecut_perception::video::Shot],
    display: (u32, u32),
    cancel: &CancelToken,
) {
    let (w, h) = fit_size(display.0, display.1, 320, 320);
    let times: Vec<Time> = shots.iter().map(|s| s.rep).collect();
    for (shot, img) in shots.iter_mut().zip(extract_source_frames(
        backend,
        path,
        (entries, None),
        &times,
        w,
        h,
        &Look::default(),
        cancel,
    )) {
        shot.sharpness = img
            .ok()
            .and_then(|i| cinecut_perception::video::sharpness(&i));
    }
}

/// Decode every frame at 64x36 luma and run structural analysis. Frame times come from the
/// decoder (`showinfo`) and count from the container's start, Cinecut's source time 0: FFmpeg
/// counts them from there, or from where the picture starts in containers whose start it
/// corrects, which `entries` puts back (D57).
pub fn analyze_video(
    backend: &Backend,
    path: &Path,
    entries: Option<&Entries>,
    duration: Time,
    fallback_rate: Rate,
    hwaccel: Option<&str>,
    cancel: &CancelToken,
) -> Result<VideoAnalysis, MediaError> {
    if let Some(hw) = hwaccel {
        // A hardware decoder that fails (no device, unsupported profile) falls back to
        // software; a cancellation does not.
        match analyze_video_once(
            backend,
            path,
            entries,
            duration,
            fallback_rate,
            Some(hw),
            cancel,
        ) {
            Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
            Ok(a) => return Ok(a),
            Err(_) => {}
        }
    }
    analyze_video_once(
        backend,
        path,
        entries,
        duration,
        fallback_rate,
        None,
        cancel,
    )
}

/// Input options that decode one source from end to end in software with fewer threads than FFmpeg
/// takes by itself (one a core and one more): half the cores, at least six. Every thread holds
/// frames of its own; measured with 4K60 H.264 and 10-bit HEVC on ten cores (D77), six are as fast
/// within about 6 % and need 20 to 30 % less memory. The frames are the same for any number.
pub(crate) fn threads() -> [OsString; 2] {
    let cores = std::thread::available_parallelism().map_or(6, usize::from);
    ["-threads".into(), threads_of(cores).to_string().into()]
}

fn threads_of(cores: usize) -> usize {
    (cores / 2).max(6).min(cores.max(1))
}

fn analyze_video_once(
    backend: &Backend,
    path: &Path,
    entries: Option<&Entries>,
    duration: Time,
    fallback_rate: Rate,
    hwaccel: Option<&str>,
    cancel: &CancelToken,
) -> Result<VideoAnalysis, MediaError> {
    let mut args = os(&["-nostdin", "-hide_banner", "-loglevel", "info"]);
    if let Some(hw) = hwaccel {
        args.push("-hwaccel".into());
        args.push(hw.into());
    } else {
        args.extend(threads());
    }
    let read = entry::whole(entries, &[Stream::Video]);
    args.extend(read.args);
    args.extend(os(&["-protocol_whitelist", "file", "-i"]));
    args.push(Backend::input(path));
    args.extend(os(&[
        "-map",
        "0:v:0",
        "-an",
        "-sn",
        "-dn",
        "-fps_mode",
        "passthrough",
        "-vf",
    ]));
    args.push(
        format!(
            "{}scale={ANALYSIS_W}:{ANALYSIS_H}:flags=area,format=gray,showinfo",
            read.video.filters()
        )
        .into(),
    );
    args.extend(os(&["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"]));
    let mut an = VideoAnalyzer::new(ANALYSIS_W, ANALYSIS_H);
    let frame = ANALYSIS_W * ANALYSIS_H;
    // Progress: frames read of those the length and rate promise.
    let (progress, mut seen) = (cancel.progress(), 0.0);
    let expected = (duration.as_secs_f64() * fallback_rate.as_f64()).max(1.0);
    let fin = process::run_stream(
        &backend.ffmpeg,
        &args,
        analysis_timeout(duration),
        cancel,
        frame,
        pts_time,
        &mut |buf| {
            if buf.len() == frame {
                an.push(Time::ZERO, buf);
            }
            seen += 1.0;
            progress.at(seen / expected);
            true
        },
    )?;
    process::check(&fin, "video analysis")?;
    let pts: Vec<Time> = fin
        .kept
        .iter()
        .filter_map(|s| Time::parse_secs(s).ok())
        .map(|t| t.max(Time::ZERO))
        .collect();
    if !an.retime(&pts) {
        an.retime_uniform(fallback_rate);
    }
    Ok(an.finish(duration, &VideoParams::default()))
}

/// Decode the first audio stream as interleaved f32 at its native rate and channel count, from
/// the container's start, Cinecut's source time 0: placed by its timestamps as renders place it
/// (`render::placed`), with silence before sound that starts later than its container and in a
/// hole of 0.1 s or more (`entries` as `entry::whole` reads them).
pub fn analyze_audio(
    backend: &Backend,
    path: &Path,
    entries: Option<&Entries>,
    sample_rate: u32,
    channels: u32,
    duration: Time,
    cancel: &CancelToken,
) -> Result<AudioAnalysis, MediaError> {
    let sr = sample_rate.clamp(8_000, 384_000);
    let ch = channels.clamp(1, 32);
    let read = entry::whole(entries, &[Stream::Audio]);
    let mut args = os(&["-nostdin", "-hide_banner", "-loglevel", "error"]);
    args.extend(read.args);
    args.extend(os(&["-protocol_whitelist", "file", "-i"]));
    args.push(Backend::input(path));
    args.extend(os(&["-map", "0:a:0", "-vn", "-sn", "-dn", "-af"]));
    args.push(format!("{}{}", read.audio.filters(), crate::render::placed(sr)).into());
    args.extend(os(&["-acodec", "pcm_f32le", "-f", "f32le", "-ar"]));
    args.push(sr.to_string().into());
    args.push("-ac".into());
    args.push(ch.to_string().into());
    args.push("pipe:1".into());
    let mut an = AudioAnalyzer::new(sr, ch, AudioParams::default());
    let frame_bytes = 4 * ch as usize;
    let mut samples: Vec<f32> = Vec::with_capacity(4096 * ch as usize);
    // Progress: samples read of those the length promises.
    let (progress, mut seen) = (cancel.progress(), 0.0);
    let expected = (duration.as_secs_f64() * f64::from(sr)).max(1.0);
    let fin = process::run_stream(
        &backend.ffmpeg,
        &args,
        analysis_timeout(duration),
        cancel,
        4096 * frame_bytes,
        |_| None,
        &mut |buf| {
            samples.clear();
            samples.extend(
                buf.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            );
            an.push(&samples);
            seen += (buf.len() / frame_bytes) as f64;
            progress.at(seen / expected);
            true
        },
    )?;
    process::check(&fin, "audio analysis")?;
    Ok(an.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_source_is_decoded_by_half_the_cores_but_six_at_least() {
        let of: Vec<usize> = [0, 1, 4, 6, 8, 10, 16, 24].map(threads_of).to_vec();
        assert_eq!(of, [1, 1, 4, 6, 6, 6, 8, 12]);
    }

    #[test]
    fn dense_picks_select_in_order() {
        assert_eq!(
            select_expr(&[0.0, 1.25]),
            "if(eq(selected_n,0),gte(t,0.000000),if(eq(selected_n,1),gte(t,1.250000),0))"
        );
    }

    #[test]
    fn fit_size_keeps_aspect_and_even() {
        assert_eq!(fit_size(1920, 1080, 320, 320), (320, 180));
        assert_eq!(fit_size(1080, 1920, 320, 320), (180, 320));
        assert_eq!(fit_size(640, 480, 1280, 1280), (640, 480), "never upscale");
        assert_eq!(fit_size(1919, 1081, 333, 1000), (332, 188));
    }

    #[test]
    fn parses_showinfo_pts_time() {
        let l =
            "[Parsed_showinfo_2 @ 0x7f] n:  12 pts:   6144 pts_time:0.4     duration:512 fmt:gray";
        assert_eq!(pts_time(l).as_deref(), Some("0.4"));
        assert_eq!(pts_time("frame=  10 fps=0.0"), None);
    }
}
