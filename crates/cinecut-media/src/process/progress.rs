//! Progress of a call (D64): one number from 0 to 1 for the whole call that never goes back, and
//! the name of the stage at work.
//!
//! A call cuts its span into steps by their estimated cost, each step its own, and so on down to
//! a run, which says how much of itself is done: FFmpeg by its `-progress` report (frames or
//! time written), a pipe of painted frames by the frames the encoder got. A listener hears the
//! whole call's number at most every `GAP` (a new stage at once); 1 only from [`Progress::finish`],
//! when the call's result is verified. Without a listener every report returns at once, and
//! FFmpeg gets no `-progress` at all, so its arguments are the same as without progress.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Hears `(done, stage)`: `done` from 0 to 1, never smaller than the last.
pub type Listener = dyn Fn(f64, &str) + Send + Sync;

/// Reports of one listener are this far apart at least, but for a new stage and the end.
const GAP: Duration = Duration::from_millis(100);
/// The most a call shows before it is finished.
const BEFORE_END: f64 = 0.999;

struct Shared {
    listener: Box<Listener>,
    gap: Duration,
    state: Mutex<State>,
}

struct State {
    shown: f64,
    stage: String,
    at: Option<Instant>,
    finished: bool,
}

/// A span of a call's progress, `[lo, hi]` of the whole, under a stage's name; none without a
/// listener. Cloning shares the listener.
#[derive(Clone, Default)]
pub struct Progress(Option<Span>);

#[derive(Clone)]
struct Span {
    shared: Arc<Shared>,
    lo: f64,
    hi: f64,
    stage: Arc<str>,
}

impl std::fmt::Debug for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            None => f.write_str("Progress(none)"),
            Some(s) => write!(f, "Progress({:.3}..{:.3} {})", s.lo, s.hi, s.stage),
        }
    }
}

impl Progress {
    /// The whole call, heard by `listener`.
    pub fn new(listener: impl Fn(f64, &str) + Send + Sync + 'static) -> Progress {
        Progress::spaced(listener, GAP)
    }

    /// `new`, heard at most every `gap`.
    fn spaced(listener: impl Fn(f64, &str) + Send + Sync + 'static, gap: Duration) -> Progress {
        Progress(Some(Span {
            shared: Arc::new(Shared {
                listener: Box::new(listener),
                gap,
                state: Mutex::new(State {
                    shown: 0.0,
                    stage: String::new(),
                    at: None,
                    finished: false,
                }),
            }),
            lo: 0.0,
            hi: 1.0,
            stage: Arc::from(""),
        }))
    }

    /// Someone listens.
    pub fn is_on(&self) -> bool {
        self.0.is_some()
    }

    /// The same span under the name `stage`.
    pub fn named(&self, stage: &str) -> Progress {
        Progress(self.0.as_ref().map(|s| Span {
            stage: Arc::from(stage),
            ..s.clone()
        }))
    }

    /// The part `[a, b]` of this span (fractions of it), under its name.
    pub fn part(&self, a: f64, b: f64) -> Progress {
        Progress(self.0.as_ref().map(|s| {
            let (a, b) = (unit(a), unit(b).max(unit(a)));
            let w = s.hi - s.lo;
            Span {
                lo: s.lo + a * w,
                hi: s.lo + b * w,
                ..s.clone()
            }
        }))
    }

    /// This span cut into consecutive steps by their costs (any unit; negative and NaN count as
    /// 0), each named. Costs that are all 0 share the span evenly.
    pub fn steps(&self, steps: &[(&str, f64)]) -> Vec<Progress> {
        let cost = |c: f64| if c.is_finite() { c.max(0.0) } else { 0.0 };
        let total: f64 = steps.iter().map(|(_, c)| cost(*c)).sum();
        let n = steps.len().max(1) as f64;
        let mut at = 0.0;
        steps
            .iter()
            .enumerate()
            .map(|(i, (name, c))| {
                let w = if total > 0.0 {
                    cost(*c) / total
                } else {
                    1.0 / n
                };
                let (a, b) = (at, if i + 1 == steps.len() { 1.0 } else { at + w });
                at = b;
                self.part(a, b).named(name)
            })
            .collect()
    }

    /// What is left of this span: from what was shown (when that lies inside it) to its end. For
    /// work found on the way, which has no room planned.
    pub fn rest(&self) -> Progress {
        Progress(self.0.as_ref().map(|s| {
            let shown = s.shared.state.lock().map_or(s.lo, |st| st.shown);
            Span {
                lo: shown.clamp(s.lo, s.hi),
                ..s.clone()
            }
        }))
    }

    /// `f` of this span is done (0 to 1; NaN counts as 0).
    pub fn at(&self, f: f64) {
        if let Some(s) = &self.0 {
            s.shared
                .report(s.lo + unit(f) * (s.hi - s.lo), &s.stage, false);
        }
    }

    /// The start of this span: says that its stage begins.
    pub fn start(&self) {
        self.at(0.0);
    }

    /// The whole call is done: 1, heard at once.
    pub fn finish(&self) {
        if let Some(s) = &self.0 {
            s.shared.report(1.0, &s.stage, true);
        }
    }
}

fn unit(f: f64) -> f64 {
    if f.is_nan() { 0.0 } else { f.clamp(0.0, 1.0) }
}

impl Shared {
    fn report(&self, value: f64, stage: &str, end: bool) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        if st.finished {
            return;
        }
        let value = if end { 1.0 } else { value.min(BEFORE_END) };
        let new_stage = st.stage != stage;
        if value <= st.shown && !new_stage && !end {
            return;
        }
        let now = Instant::now();
        let due = st.at.is_none_or(|t| now.duration_since(t) >= self.gap);
        st.shown = st.shown.max(value);
        if new_stage {
            st.stage = stage.to_string();
        }
        if end || new_stage || due {
            st.at = Some(now);
            st.finished = end;
            // Under the lock, so that the listener hears the reports in order.
            (self.listener)(st.shown, &st.stage);
        }
    }
}

/// What a run of FFmpeg counts its progress in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Count {
    /// Frames written (`frame=`), of this many.
    Frames(i64),
    /// Time written (`out_time_us=`), of this many microseconds.
    Micros(i64),
}

/// Reads FFmpeg's `-progress` lines from pieces of its output and reports to `progress`.
pub(crate) struct Reader<'p> {
    progress: &'p Progress,
    count: Count,
    line: Vec<u8>,
}

impl<'p> Reader<'p> {
    pub(crate) fn new(progress: &'p Progress, count: Count) -> Reader<'p> {
        Reader {
            progress,
            count,
            line: Vec::new(),
        }
    }

    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b != b'\n' {
                // A line longer than any FFmpeg writes is not one of its reports.
                if self.line.len() < 256 {
                    self.line.push(b);
                }
                continue;
            }
            let line = std::mem::take(&mut self.line);
            let Ok(line) = std::str::from_utf8(&line) else {
                continue;
            };
            let Some((key, value)) = line.trim().split_once('=') else {
                continue;
            };
            let (want, total) = match self.count {
                Count::Frames(n) => ("frame", n),
                Count::Micros(n) => ("out_time_us", n),
            };
            if key == want
                && total > 0
                && let Ok(v) = value.trim().parse::<i64>()
            {
                self.progress.at(v as f64 / total as f64);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    type Log = Arc<Mutex<Vec<(f64, String)>>>;

    /// Every report heard.
    fn heard() -> (Progress, Log) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        let p = Progress::spaced(
            move |v, s| l.lock().unwrap().push((v, s.to_string())),
            Duration::ZERO,
        );
        (p, log)
    }

    #[test]
    fn steps_never_go_back_and_only_the_end_is_one() {
        let (p, log) = heard();
        let steps = p.steps(&[("a", 1.0), ("b", 3.0), ("c", f64::NAN), ("d", -2.0)]);
        steps[1].at(0.5); // 0.25 + 0.375
        steps[0].at(1.0); // behind: the number stays
        steps[1].at(2.0);
        steps[3].at(1.0);
        steps[3].at(0.0);
        let all = log;
        let log = all.lock().unwrap().clone();
        let values: Vec<f64> = log.iter().map(|(v, _)| *v).collect();
        assert!(values.windows(2).all(|w| w[0] <= w[1]), "{log:?}");
        assert!((values[0] - 0.625).abs() < 1e-9, "{log:?}");
        assert!(values.iter().all(|v| *v < 1.0), "{log:?}");
        assert_eq!(log[0].1, "b");
        p.finish();
        p.at(0.5);
        p.finish();
        let log2 = log2_of(&all);
        assert_eq!(log2.len(), log.len() + 1, "only one end: {log2:?}");
        assert_eq!(log2.last().unwrap().0, 1.0);
    }

    fn log2_of(log: &Log) -> Vec<(f64, String)> {
        log.lock().unwrap().clone()
    }

    #[test]
    fn reports_are_spaced_but_stages_and_the_end_are_heard_at_once() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        let p = Progress::new(move |v, s| l.lock().unwrap().push((v, s.to_string())));
        let s = p.steps(&[("x", 1.0), ("y", 1.0)]);
        for k in 0..=1000 {
            s[0].at(k as f64 / 1000.0);
        }
        s[1].start();
        p.finish();
        let log = log.lock().unwrap().clone();
        assert!(log.len() <= 12, "{log:?}");
        assert_eq!(log[log.len() - 2], (0.5, "y".to_string()));
        assert_eq!(log[log.len() - 1].0, 1.0);
    }

    #[test]
    fn rest_takes_over_from_what_was_shown() {
        let (p, log) = heard();
        let s = p.steps(&[("a", 1.0), ("b", 1.0)]);
        s[1].at(0.5); // 0.75
        let more = s[1].rest().named("again");
        more.at(0.0);
        more.at(1.0);
        let log = log.lock().unwrap().clone();
        assert_eq!(log[1], (0.75, "again".to_string()));
        assert!(log.last().unwrap().0 > 0.99);
    }

    #[test]
    fn ffmpeg_reports_are_read_in_any_pieces() {
        let (p, log) = heard();
        let text = b"frame=0\nout_time_us=N/A\nprogress=continue\nframe=25\nfps=50.0\nout_time_us=1000000\nprogress=continue\nframe=100\nprogress=end\n";
        let mut r = Reader::new(&p, Count::Frames(100));
        for piece in text.chunks(3) {
            r.feed(piece);
        }
        let (q, log2) = heard();
        let mut r = Reader::new(&q, Count::Micros(4_000_000));
        r.feed(text);
        r.feed(&[b'x'; 10_000]);
        r.feed(b"\nframe=\nout_time_us=-5\n");
        let log = log.lock().unwrap().clone();
        assert_eq!(log.first().unwrap().0, 0.25);
        assert_eq!(log.last().unwrap().0, BEFORE_END);
        assert_eq!(log2.lock().unwrap().clone(), [(0.25, String::new())]);
    }

    #[test]
    fn without_a_listener_nothing_happens() {
        let p = Progress::default();
        assert!(!p.is_on());
        p.steps(&[("a", 1.0)])[0].at(0.5);
        p.rest().part(0.1, 0.2).at(1.0);
        p.finish();
    }
}
