//! The sound of clips with speed keys or freezes. FFmpeg decodes the clip's sound from its in
//! point to PCM on a pipe; `cinecut_perception::stretch` maps it along the clip's time map, its
//! pitch kept; the result is written as a WAV file, which the sound graph reads instead of the
//! source. Clips at a constant speed keep `atempo`.

use crate::backend::Backend;
use crate::entry::{self, Stream};
use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use crate::render::{PartCache, lead_trim, seek_point};
use cinecut_model::entry::Entries;
use cinecut_model::pace::Pace;
use cinecut_model::plan::{RenderPlan, SegmentSource};
use cinecut_model::time::Time;
use cinecut_perception::stretch::Stretch;
use serde_json::json;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Which sound of a plan a stretched file stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Of {
    Segment(usize),
    Layer(usize),
}

/// The stretched sounds of a plan, by what they stand for.
pub type StretchedFiles = BTreeMap<Of, PathBuf>;

/// One stretched sound: samples `[from, from + count)` of the clip's sound from its first sample.
pub(crate) struct Job<'a> {
    pub of: Of,
    path: &'a str,
    /// Where to start reading the source, when FFmpeg does not seek it exactly.
    entries: Option<&'a Entries>,
    src_in: Time,
    pace: &'a Pace,
    from: i64,
    count: i64,
}

/// The stretched sounds `plan` reads: its segments and audio layers that have a time map and
/// sound.
pub(crate) fn jobs(plan: &RenderPlan) -> Vec<Job<'_>> {
    let segments = plan.segments.iter().enumerate().filter_map(|(i, s)| {
        let (
            SegmentSource::Media {
                path,
                src_in,
                has_audio: true,
                ..
            },
            Some(pace),
        ) = (&s.source, s.pace.as_deref())
        else {
            return None;
        };
        Some(Job {
            of: Of::Segment(i),
            path,
            entries: plan.entries.get(path).map(|e| e.as_ref()),
            src_in: *src_in,
            pace,
            from: s.skip_samples,
            count: s.samples,
        })
    });
    let layers = plan.audio_layers.iter().enumerate().filter_map(|(j, l)| {
        Some(Job {
            of: Of::Layer(j),
            path: &l.path,
            entries: plan.entries.get(&l.path).map(|e| e.as_ref()),
            src_in: l.src_in,
            pace: l.pace.as_deref()?,
            from: 0,
            count: l.head + l.samples,
        })
    });
    segments.chain(layers).collect()
}

/// FFmpeg arguments that write the clip's sound from its in point (seeked as a segment's is, the
/// seek lead dropped sample-exactly) as interleaved stereo f32 PCM at `sr` to stdout, as far as
/// the job's last sample reaches, and half a second more.
fn decode_args(job: &Job, sr: u32) -> Vec<OsString> {
    let (seek, off) = seek_point(job.src_in);
    let end = Time::from_samples(job.from + job.count, sr);
    let reach = job.pace.src(end).saturating_sub(job.src_in);
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let read = entry::seek(job.entries, &[Stream::Audio], seek, seek);
    args.extend(read.args);
    args.push("-t".into());
    args.push(
        (reach.saturating_add(off))
            .saturating_add(Time::from_millis(500))
            .saturating_add(read.head)
            .decimal_secs()
            .into(),
    );
    args.push("-i".into());
    args.push(Backend::input(Path::new(job.path)));
    args.extend(["-map", "0:a:0", "-af"].iter().map(OsString::from));
    args.push(
        format!(
            "{}asetpts=PTS-STARTPTS,aresample={sr},aformat=sample_fmts=flt:channel_layouts=stereo{}",
            read.audio.filters(),
            lead_trim(off, sr)
        )
        .into(),
    );
    args.extend(
        ["-c:a", "pcm_f32le", "-f", "f32le", "-ac", "2", "-ar"]
            .iter()
            .map(OsString::from),
    );
    args.push(sr.to_string().into());
    args.push("pipe:1".into());
    args
}

/// The cache key of a stretched sound: what decides its samples (the decoding, with the source
/// identified by size and time as in the part cache; the map; which samples), never where it is
/// written.
pub(crate) fn key(cache: &PartCache, backend: &Backend, job: &Job, sr: u32) -> String {
    let decode = cache.key(
        backend,
        &decode_args(job, sr),
        Path::new("pipe:1"),
        &[],
        &[],
    );
    let p = job.pace;
    let map = json!({
        "in": p.src_in.0,
        "out": p.src_out.0,
        "fps": [p.fps.num, p.fps.den],
        "speed": p.speed().map(|s| [s.num, s.den]),
        "map": p.key(),
    });
    let data = format!(
        "cinecut-stretch-1\n{decode}\n{map}\n{} {} {sr}",
        job.from, job.count
    );
    let h = |salt: &str| cinecut_model::project::fnv1a64(format!("{salt}{data}").as_bytes());
    format!("{:016x}{:016x}", h(""), h("second half "))
}

/// Writes the job's samples to `out`, a WAV file of stereo f32 at `sr`. A file that is not
/// finished is removed.
pub(crate) fn make(
    backend: &Backend,
    job: &Job,
    sr: u32,
    out: &Path,
    cancel: &CancelToken,
) -> Result<(), MediaError> {
    let r = write(backend, job, sr, out, cancel);
    if r.is_err() {
        let _ = std::fs::remove_file(out);
    }
    r
}

fn write(
    backend: &Backend,
    job: &Job,
    sr: u32,
    out: &Path,
    cancel: &CancelToken,
) -> Result<(), MediaError> {
    let io = |e: std::io::Error| MediaError::Io(format!("cannot write '{}': {e}", out.display()));
    let data = u32::try_from(job.count.max(0) as u64 * 8)
        .ok()
        .filter(|d| *d <= u32::MAX - 36)
        .ok_or_else(|| {
            MediaError::Unsupported(
                "the sound of a clip with speed keys or freezes is limited to 3 hours per render"
                    .into(),
            )
        })?;
    let mut file = std::io::BufWriter::new(std::fs::File::create(out).map_err(io)?);
    file.write_all(&wav_header(sr, data)).map_err(io)?;
    let total = job.from + job.count;
    let mut stretch = Stretch::new(job.pace, sr, total);
    // Output samples seen so far (from the clip's first), and a write error.
    let mut seen = 0i64;
    let mut failed: Option<std::io::Error> = None;
    let mut bytes: Vec<u8> = Vec::new();
    let mut sink = |b: &[f32]| {
        let n = (b.len() / 2) as i64;
        let skip = (job.from - seen).clamp(0, n) as usize;
        seen += n;
        if failed.is_some() || skip as i64 == n {
            return;
        }
        bytes.clear();
        bytes.extend(b[2 * skip..].iter().flat_map(|s| s.to_le_bytes()));
        if let Err(e) = file.write_all(&bytes) {
            failed = Some(e);
        }
    };
    let reach = job
        .pace
        .src(Time::from_samples(total, sr))
        .saturating_sub(job.src_in);
    let limits = Limits {
        timeout: Duration::from_secs(120 + (reach.as_secs_f64() / 4.0) as u64),
        max_stdout: usize::MAX,
    };
    let mut samples: Vec<f32> = Vec::with_capacity(8192 * 2);
    let fin = process::run_stream(
        &backend.ffmpeg,
        &decode_args(job, sr),
        limits,
        cancel,
        8192 * 8,
        |_| None,
        &mut |buf| {
            samples.clear();
            samples.extend(
                (buf.as_chunks::<4>().0.iter())
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            );
            stretch.push(&samples, &mut sink)
        },
    )?;
    process::check(
        &fin,
        "decoding the sound of a clip with speed keys or freezes",
    )?;
    stretch.finish(&mut sink);
    if let Some(e) = failed {
        return Err(io(e));
    }
    file.flush().map_err(io)?;
    file.into_inner()
        .map_err(|e| io(e.into_error()))?
        .sync_all()
        .map_err(io)
}

/// The header of a WAV file of stereo 32-bit float samples at `sr` with `data` bytes of them.
fn wav_header(sr: u32, data: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + data).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&sr.to_le_bytes());
    h.extend_from_slice(&(sr * 8).to_le_bytes());
    h.extend_from_slice(&8u16.to_le_bytes());
    h.extend_from_slice(&32u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&data.to_le_bytes());
    h
}

/// Makes every stretched sound of `plan` in `dir`.
pub(crate) fn make_all(
    backend: &Backend,
    plan: &RenderPlan,
    dir: &Path,
    cancel: &CancelToken,
) -> Result<StretchedFiles, MediaError> {
    let mut files = StretchedFiles::new();
    for (n, job) in jobs(plan).iter().enumerate() {
        let file = dir.join(format!("sound{n}.wav"));
        make(backend, job, plan.sample_rate, &file, cancel)?;
        files.insert(job.of, file);
    }
    Ok(files)
}

/// The input that reads a stretched sound.
pub(crate) fn input(file: &Path) -> Vec<OsString> {
    vec![
        "-protocol_whitelist".into(),
        "file".into(),
        "-i".into(),
        Backend::input(file),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinecut_model::pace::SpeedKey;
    use cinecut_model::time::{Rate, Speed};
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

    fn samples(file: &Path) -> Vec<f32> {
        let bytes = std::fs::read(file).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        (bytes[44..].as_chunks::<4>().0.iter())
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    }

    #[test]
    fn a_range_of_the_stretch_is_written_exactly_and_failures_leave_nothing() {
        let Some(b) = backend() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("cinecut-stretched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tone = dir.join("tone.wav");
        let st = Command::new(&b.ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg("sine=f=440:sample_rate=44100:d=3")
            .args(["-ac", "2", "-c:a", "pcm_s16le"])
            .arg(&tone)
            .status()
            .unwrap();
        assert!(st.success());
        let key = |s: i64, v: u64| SpeedKey {
            at: Time::from_millis(s),
            speed: Speed::new(v, 1000).unwrap(),
        };
        let pace = Pace::new(
            Speed::ONE,
            &[key(1000, 1000), key(2000, 500)],
            &[],
            (Time::from_millis(500), Time::from_millis(3000)),
            Rate::fps(30),
        );
        let path = tone.to_string_lossy().into_owned();
        let job = |from: i64, count: i64| Job {
            of: Of::Segment(0),
            path: &path,
            entries: None,
            src_in: Time::from_millis(500),
            pace: &pace,
            from,
            count,
        };
        // The source is resampled to the plan's rate; a range is the whole's samples there.
        let (whole, part) = (dir.join("whole.wav"), dir.join("part.wav"));
        make(&b, &job(0, 96_000), 48_000, &whole, &CancelToken::new()).unwrap();
        make(&b, &job(30_000, 50_000), 48_000, &part, &CancelToken::new()).unwrap();
        let (w, p) = (samples(&whole), samples(&part));
        assert_eq!((w.len(), p.len()), (2 * 96_000, 2 * 50_000));
        assert!(p[..] == w[2 * 30_000..2 * 80_000]);
        let peak = w.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        // The sine (1/8) upmixed to stereo at -3 dB keeps its level through the stretch.
        assert!((0.085..0.092).contains(&peak), "{peak}");

        // A cancelled or failed decoding leaves no file.
        let cancelled = CancelToken::new();
        cancelled.cancel();
        let out = dir.join("cancelled.wav");
        let r = make(&b, &job(0, 96_000), 48_000, &out, &cancelled);
        assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
        assert!(!out.exists());
        let missing = dir.join("missing.wav").to_string_lossy().into_owned();
        let out = dir.join("failed.wav");
        let r = make(
            &b,
            &Job {
                path: &missing,
                ..job(0, 96_000)
            },
            48_000,
            &out,
            &CancelToken::new(),
        );
        assert!(r.is_err() && !out.exists(), "{r:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
