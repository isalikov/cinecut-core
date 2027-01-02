# Cinecut Core — work plan (resume from here)

This file is the single source of truth for what remains to be built. It is written so that an
agent with **no prior context** can pick up the next unchecked item and finish it.

Status keys: `[ ]` todo · `[~]` in progress · `[x]` done. Update the box (and `docs/STATUS.md`)
when an item lands.

---

## 0. How to resume

1. Read, in order: `AGENTS.md` (rules, crate boundaries), `docs/STATUS.md` (snapshot),
   this file, `docs/ARCHITECTURE.md`, `docs/DECISIONS.md`. Skim `docs/LANGUAGE.md` and `docs/MCP.md`.
2. Verify the baseline before changing anything:
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   CINECUT_REQUIRE_FFMPEG=1 cargo test --workspace
   scripts/ci_linux.sh            # same suite inside Ubuntu 24.04 (Docker), matches CI
   ```
3. Take the first unchecked item in section 2, in order (later items build on earlier ones).

### Conventions every item must follow
- **Time** is integer flicks (`cinecut_model::Time`); ranges are half-open; never store float seconds.
- **Layering**: model (no I/O) ← lang / perception (no I/O) ← media (only crate that spawns
  FFmpeg) ← engine (the one API) ← mcp / cli (translation only). No business logic in mcp/cli.
- **Language surface**: every new function/operation goes into `cinecut-lang/src/eval.rs`
  (`FUNCTIONS`/`PIPE_OPS`, `Ev::call`/`Ev::pipe`), the GBNF if syntax changes
  (`grammar/cine_pipe.gbnf`), `docs/LANGUAGE.md`, and either `SPEC` or a topic in
  `cinecut-lang/src/lib.rs`. Keep `SPEC` under ~1.7 KB (test `spec_is_compact`); put detail in topics.
- **MCP schema budget**: `tools/list` was 1,042 o200k tokens at v0.1, 1,115 after P1, 1,198 after P2 1,243 after P3.2, 1,252 after P3, 1,293 after P4.1, 1,289 after P4.2, 1,296 after P4 and P5.1, 1,307 after P5.2, 1,303 after P5.3, 1,310 after P5, 1,324 after P7.1, 1,345 after P7.2 and P7.3 (`SPEC` 1,688 bytes), 1,472 at 0.10.0, 1,488 after P14.9 (`SPEC` 1,694 of its 1,700 bytes after `bar()`; consolidate before adding more lines)
  (measure with `benchmarks/schema_tokens.py`); do not grow it by more than ~150 tokens per
  milestone. Prefer new `watch` modes / `inspect` queries / language functions over new tools.
- **Verification is mandatory**: renders are probed against the plan (`media/render.rs::verify`).
  New render features need FFmpeg-backed integration tests that read back real output
  (golden frames via the frame-code fixtures in `crates/cinecut-engine/tests/common/mod.rs`,
  audio via zero-crossing frequency / levels), not just exit codes.
- **No fake perception**: semantic information comes from the agent (`annotate`) or a named,
  optional model whose identity is recorded; never invented.
- **Docs only describe what exists**; move items in `ROADMAP.md` when they land.
- **Git**: branch `master`. Commit messages in the repo's style (`feat: ...`, `fix: ...`), no
  `Co-Authored-By` or any AI attribution. In this repository Claude commits and pushes itself.

---

## 1. Snapshot (v0.1, 2026-12-15)

Working end to end: import (ffprobe + fingerprint), structural analysis (cuts, black, freeze,
motion, exposure), audio analysis (peak, RMS, silence, clipping, BS.1770 LUFS), contact sheets /
storyboards / large frames / waveforms (`watch`), agent annotations, Cine-Pipe (trim, shot(n),
gap, fades, volume, mute, timeline/append/insert/remove/del, named values, clocks), one magnetic
video track with linked source audio, strict transactional eval, undo/redo/checkpoints, JSON
project with autosave, preview + final MP4 render with post-render verification, media-aware
lint, MCP server (eval/inspect/watch/tx/export, images, cancellation, journal), CLI with exit
codes, 83 tests, benchmarks, recorded agent demo (`docs/DEMO.md`).

---

## 2. Work items (in order)

### P0 — CI and robustness

- [x] **P0.1 Process runner kills the whole process tree and never blocks on inherited pipes.**
  Problem: on Linux `/bin/sh -c` forks its last command, so killing the direct child left a
  grandchild holding stdout; timeouts/cancel waited for it (CI failure
  `process::tests::times_out_and_cancels`). Same risk with shell wrappers/shims around `ffmpeg`.
  Fix in `crates/cinecut-media/src/process.rs`: spawn in a new process group (Unix
  `CommandExt::process_group(0)`), kill the group on timeout/cancel/early stop, read stdout on a
  thread through a bounded channel so the caller returns at the deadline even if a pipe stays
  open, and wait for stderr with a bounded grace period.
  Accept: unit tests with a forking shell script (`sh -c 'sleep 30; :'`) return within 2 s on
  timeout and on cancel; no orphan `sleep` remains (`pgrep -f` check); CI green on Linux and macOS.
- [x] **P0.2 Local Linux CI parity.** `scripts/ci_linux.sh` runs fmt/clippy/tests in
  `ubuntu:24.04` with apt FFmpeg (6.1). The minimum supported FFmpeg (6.0) is documented in
  README; `cinecut-core doctor` (and `inspect q=doctor`) prints `WARN` below it and a note for
  development builds whose version is not a release number (`media/backend.rs::parse_version`,
  `Capabilities::version_check`; JSON `ffmpeg_version_ok`). Tested with a wrapper script that
  reports 5.1.4 (`cli.rs::doctor_warns_below_minimum_ffmpeg`).
- [x] **P0.3 Cargo test robustness.** CI uses `cargo test --workspace --no-fail-fast` so one
  failing crate does not hide the others.

### P1 — Audio: music bed, crossfades, loudness

- [x] **P1.1 Second audio track (music/ambience bed).** Done: `TrackKind::Audio`,
  `Item::Placed { clip, at }`, track `A2` (exists only while it has items; `audio_layout()`);
  validation `NO_AUDIO_STREAM`, `AUDIO_OVERLAP`, `BAD_PLACEMENT`, `BAD_ITEM`, `BAD_TRACK`
  (errors), `AUDIO_PAST_END` (info); `music()` / `remove_music()`; plan `audio_layers` with
  exact sample offsets; render decodes each layer from its item start, fades on the full item,
  cuts the head, `adelay`, `amix=normalize=0:duration=longest` + `atrim` to the plan length
  (`duration=first` truncated the mix on FFmpeg 6.1). Tests read the mix with a
  Goertzel helper (`tests/common::tone_db`, `tests/music.rs`). Topic `audio`, decision D11.
  Schema 1,042 → 1,089 tokens. Original design notes:
  - Model (`core/project.rs`): `TrackKind::Audio`; audio-track items are *positioned*, not
    magnetic: `Item::Placed { clip, at: Time }` (or a dedicated `AudioItem`). Track id `A2`
    (V1 keeps its linked source audio as A1). Validation: items must not overlap on one audio
    track; clips must come from assets with audio (`NO_AUDIO_STREAM` error); items past the
    timeline end are trimmed at render (INFO `AUDIO_PAST_END`).
  - Language: `music(source, at=0s, volume=-18db, fade_in=, fade_out=)` (source = asset or clip;
    an asset means the whole file), `remove_music(name)`. Re-assigning a named music clip
    updates it in place like V1 clips.
  - Plan (`core/plan.rs`): add `audio_layers: Vec<AudioLayer>` with exact sample offsets
    (`Time::to_samples`) and lengths clipped to the plan range.
  - Render (`media/render.rs::compile`): per layer `atrim/asetpts/adelay` (or `apad` +
    `atrim` with sample-accurate offsets), fades, volume, then `amix=inputs=N:normalize=0:duration=first`
    after the V1 concat audio. `REQUIRED_FILTERS` += `amix`, `adelay`.
  - Observation/inspect: timeline line shows `A2: bed[00:00+13s -18dB]`.
  - Tests: fixture tone at 660 Hz as music under red/blue clips; read back that both 440/880 and
    660 Hz components are present (Goertzel instead of zero crossings — add a helper in
    `tests/common`); music fades measured by RMS at start/end; range renders offset music correctly.
- [x] **P1.2 Crossfades between V1 clips.** Done with the *overlap* model the acceptance test
  describes (frame count = sum − overlap): `Item::Transition { kind: Dissolve, duration }`,
  `PlacedKind::Transition`, layout moves the next clip back by d. Because the dissolve uses
  only frames inside the trims, no handles are needed: instead of `NO_HANDLE` the rules are
  `BAD_TRANSITION` (not between two clips, < 1 frame) and `TRANSITION_TOO_LONG` (a clip
  shorter than its dissolves); see D12. Render: hard-cut runs `concat` + `settb`, runs joined
  by `xfade=transition=fade` / `acrossfade=ns=…:c1=tri:c2=tri`; no dissolve keeps the single
  `concat`. Range boundaries inside a dissolve render the whole dissolve and trim
  (`pre_roll`/`post_roll`). `remove(clip)`/`del` drop adjacent dissolves. Tests:
  `tests/transitions.rs` (golden frames, midpoint blend, audio −6 dB at the midpoint, ranges).
  Topic `transitions`. Schema 1,089 → 1,110 tokens. Original design notes:
  - Model: `Item::Transition { kind: Dissolve, duration }` between two clips; layout overlaps the
    neighbours (timeline shortens by the duration); validation: both neighbours must be clips and
    each needs ≥ duration of handle (source media beyond the cut) → error `NO_HANDLE` otherwise.
  - Language: `timeline(a, dissolve(0.5s), b)`; also usable in `insert`/`append`.
  - Render: per transition `xfade=transition=fade:duration=D:offset=O` for video and
    `acrossfade=d=D` for audio; segment compilation must switch from one `concat` to a chain of
    `xfade` where transitions exist (keep `concat` when none, for speed).
  - Tests: red→blue dissolve; frame at the midpoint is a blend (R and B both ≈ half); total frame
    count = sum − overlap; audio continuous.
- [x] **P1.3 Loudness target.** Done: `Settings.loudness` (omitted when unset), `project(loudness=…|false)`,
  `BAD_LOUDNESS` (−50..−5). `media::render::measure_mix` builds the plan's graph without video
  and analyses the PCM in Rust; the engine caches it per mix (`Cache::loudness("mix", …)`, key
  ignores the target), sets `RenderPlan.master` (gain + `alimiter=limit=…:level=0:latency=1`,
  then exact length) for every render incl. ranges, measures the output and reports it
  (`RenderReport.loudness/peak_db/gain_db`). Beyond the original design: a full final export
  that misses by > 0.5 LU without hitting the limiter is re-rendered once with the corrected
  gain (AAC's lowpass makes noise-like mixes measure ~1 LU lower after encoding).
  `LOUDNESS_OFF_TARGET` (WARN) from the last full render of the current state. Tests:
  `tests/loudness.rs` (FFmpeg `ebur128` within ±0.5 LU, same gain for ranges, −1 dBFS peaks,
  unreachable target warned). Decision D13. Original design: `project(loudness=-14)` (LUFS). Final render measures the
  planned mix (render preview audio → `AudioAnalyzer`) and applies a single gain so the export
  lands within ±0.5 LU; peaks limited to −1 dBFS (`alimiter`). Lint `LOUDNESS_OFF_TARGET` (WARN)
  when the last measured mix differs by > 1 LU. Test: export measured by FFmpeg `ebur128` within ±0.5 LU.

### P2 — Speech

- [x] **P2.1 Optional transcription backend.** Done: `cinecut_model::transcript` (`Transcript`,
  `Word`, `speech_regions`, `map_back`), `cinecut_media::transcribe` (`Transcriber`, `WhisperCpp`
  with `from_env`/`new`, `parse_whisper_json`), engine `transcript()` + `set_transcriber()`,
  cache `media/<fp>/transcript-<key>.json`, `doctor` line, and — moved here from P2.2 as the
  first entry point — `inspect q=transcript id= from= to=`. Measured with whisper.cpp 1.9.6 /
  `ggml-tiny.en`: after 2 s of silence whisper put the first word at 0.00 s, so measured silence
  ≥ 1 s (0.2 s padding) is removed before transcription (first word then at 2.01 s); DTW
  timestamps lagged up to 0.5 s and are not used (D14). Tests: stub `whisper-cli` (CI) +
  real model gated on `CINECUT_WHISPER_MODEL` and macOS `say`. Schema 1,115 → 1,153. Original: Trait `Transcriber` in `cinecut-media`
  (`transcribe(path, range, cancel) -> Transcript { words: [{start,end,text,conf}], language, model }`).
  First implementation: whisper.cpp CLI subprocess (`whisper-cli` / `CINECUT_WHISPER` binary,
  model file via `CINECUT_WHISPER_MODEL`), audio extracted to 16 kHz mono WAV in a temp dir.
  Cache by fingerprint + model hash (`engine/cache.rs`). Absent backend → clear message, never a
  fake transcript. `cinecut-core doctor` reports it.
- [x] **P2.2 Use transcripts.** Done: `core::transcript::{tokens, find_phrase, word_cut_at}`;
  `Host::transcript` (cached only); `x | phrase("text", n=, pad=)` (asset or clip, errors for no
  transcript / no match / ambiguous); engine `watch_transcript` (asset in source time, timeline
  from V1 clips in timeline time, ≤ 12 lines), `inspect q=search` (speech with `on V1:` places +
  annotation texts, unsearched assets listed), lint `CUT_IN_SPEECH` (≥ 50 ms inside a word,
  unmuted clips). Nothing transcribes implicitly (D15). Tests: `tests/speech.rs` (mock
  `Transcriber`), lang `phrase_selects_spoken_words`, real-model `phrase("lazy dog")` in
  `tests/transcripts.rs`. Topic `speech`. Schema 1,153 → 1,198. Original: `watch mode=audio` adds transcript lines (timestamps, ≤ budget);
  (`inspect q=transcript id=asset from/to` is done in P2.1); text search `inspect q=search text="..."` across
  transcripts and annotations; language `a | phrase("text")` → clip covering the matched words
  (error if not transcribed or ambiguous; `n=` picks the occurrence); lint `CUT_IN_SPEECH` (WARN)
  when a cut lands inside a word.
  Tests: engine tests with a mock `Transcriber` returning fixed words (no model needed);
  an optional integration test gated on `CINECUT_WHISPER_MODEL`.

### P3 — Text: titles and subtitles

- [x] **P3.1 Real text rasterizer.** Done: `cinecut-perception::text` (`render`, `measure`,
  `layout_lines`, `missing_glyphs`, `TextStyle` with size = font height in px, color, outline,
  box + padding, alignment, wrapping) → straight-alpha `RgbaImage`; `encode::png_rgba`. Font:
  Inter 4.1 Bold, `assets/fonts/` with OFL text and README. `ab_glyph` ignores GPOS kerning, so
  pair kerning is read from GPOS with `ttf-parser`; `rustybuzz` measured at +590 KB and not
  used (D16). Verified by unit tests and by compositing a rendered PNG with FFmpeg `overlay`.
  Not yet used by the binary (titles come in P3.2). Original: The 5x7 bitmap font is for diagnostics only. Add a
  pure-Rust glyph rasterizer (`ab_glyph` or `fontdue`) with one bundled OFL font (e.g. Inter or
  Noto Sans, license file in `assets/fonts/`); render text to RGBA PNG (needs an RGBA path in
  `perception/encode.rs`). Record the decision in `docs/DECISIONS.md`.
- [x] **P3.2 Titles.** Done: `Project.titles` + track `T1` (`TrackKind::Text`, `Item::Title`),
  `title(text, at=, dur=, pos=, size=, color=, bg=, fade=, fade_in=, fade_out=)`, `remove_title()`,
  validation (`BAD_TITLE`, `UNKNOWN_TITLE`, `TITLE_PAST_END`), plan `titles` (head/offset,
  fades on full length), `media::render::title_images` (RGBA PNG at the render size via
  `perception::text::title_layout`) + looped `-loop 1` inputs and an `overlay` chain after the
  join (frame-exact, identical on FFmpeg 6.1 and 9.0), lint `TEXT_OUTSIDE_SAFE_AREA`,
  `TEXT_TOO_SMALL` (< 3.5 %), plus `TEXT_MISSING_GLYPHS`. Tests: `tests/titles.rs` (golden pixels
  per frame, fade alpha, range inside the fade, lint, persistence). Decision D17. Original: `title("text", at=, dur=, pos=center|top|bottom|(x,y), size=, color=, bg=)`
  on an overlay track; render as PNG inputs + `overlay=enable='between(t,a,b)'` (with fades).
  Lint `TEXT_OUTSIDE_SAFE_AREA` (WARN, 90 % title-safe), `TEXT_TOO_SMALL`.
- [x] **P3.3 Subtitles.** Done: `core::subtitle` (`Cue`, `Subtitles`, `SubtitleSource`, SRT/VTT
  `parse`/`to_srt`/`to_vtt`, `timeline_words`, `cues_from_words`, `overflow`); `Project.subtitles`;
  `subtitles("file", offset=)` / `subtitles(from=asset|"timeline")` with `burn`, `size`, `pos`,
  `color`, `bg`; `remove_subtitles()`; transcript cues rebuilt after every eval; burn-in planned as
  titles (D18); `export kind=subtitles` (.srt/.vtt, ranges shift); `Host::read_subtitles`
  (policy, .srt/.vtt, ≤ 2 MB); lint `SUBTITLE_OVERFLOW`, `BAD_SUBTITLES`. Tests:
  `tests/subtitles.rs`, lang `subtitles_from_files_and_transcripts`, core parser tests. Original: `subtitles("file.srt")` / from transcript (`subtitles(from=asset)`),
  burn-in via the same overlay path; export `.srt`/`.vtt` sidecar from `export kind=subtitles`.
  Lint `SUBTITLE_OVERFLOW` (line length / reading speed).

### P4 — Multitrack video and transforms

- [x] **P4.1 Overlay video tracks.** Done: tracks `V2`..`V9` (`TrackKind::Video`, `Item::Placed`,
  created in number order by `overlay_track_mut`, pruned when empty), `overlay_layout()`
  (frame-quantized like V1, drawing order by track number); `Clip.transform: Option<Transform>`
  (`scale` relative to the fitted source, centre `x`/`y` fractions, `opacity`, `crop` fractions)
  with `Transform::rect` (even pixels per render size; shared by render and lint);
  `place(source, at=, track=)` (moves an already placed clip), `| transform(...)` (keeps
  unspecified values, `transform()` removes), `remove(c)` also takes clips off overlay tracks;
  plan `overlays` (head/offset, alpha fades on the full length) plus the clip's sound as an
  `AudioLayer` at its frames' cumulative sample positions; render: decode from the item start
  (or the first shown frame when no fade reaches it), `crop`, `scale`, `yuva420p`, `fade
  alpha=1`, `lut=a=val*opacity`, `trim`, `setpts` offset, `overlay` chain before titles
  (identical pixels on FFmpeg 6.1 and 9.0). Validation `BAD_TRACK` (not V2..V9, duplicates),
  `BAD_TRANSFORM` (values, or on a V1 clip), `VIDEO_OVERLAP`, `NO_VIDEO`, WARN
  `OVERLAY_OUTSIDE_FRAME`, INFO `VIDEO_PAST_END`. Observations `V2: pip[...]`, `inspect
  q=timeline` lists overlays, `watch` timeline labels `+pip`. Tests: `tests/overlays.rs` (frame
  codes of a cutaway, its tone in the mix and muted, PiP pixels through the alpha fade and in a
  range, V3 over V2, crop, lint, persistence), core/lang/media unit tests. Topic `overlays`,
  decision D19. Schema 1,252 → 1,293 tokens. Original: overlay video tracks `V2+` with
  positioned items (`place(clip, track="V2", at=)`), picture-in-picture via
  `| transform(scale=, pos=, opacity=, crop=)`. Render: per-track composition, then `overlay`
  chain in track order. Validation: positions inside frame or WARN.
- [x] **P4.2 Speed.** Done: `cinecut_model::time::Speed` (reduced `num/den`, exact from the
  decimal literal: `1.25` = 5/4; `50%` = 1/2), `Clip.speed` (omitted at 1), `Clip::frames` =
  `round(src_len · den/num · fps)` in integers, `PlacedKind::Clip.speed`, source↔timeline
  mapping scaled everywhere (`locate`, lint, transcript words, search, subtitles); A2 items
  last `src_len / speed`; `| speed(f)`; `BAD_SPEED` (outside 0.1..10). Render: `setpts=(PTS-
  STARTPTS)*den/num` before `fps`, `atempo` chain in 0.5..2 steps (FFmpeg: one stage above 2
  skips samples), apad/atrim pin samples; V1, overlays and A2. Ranges starting inside a sped
  or rate-converted clip decode it from its start and drop `skip` frames/samples after
  resampling (`Segment.skip`, `PlannedOverlay.seekable`) — this also fixed ranges inside a
  25 fps clip in a 30 fps timeline, which started one source frame late since v0.1. On
  FFmpeg 6.1 `amix` cut the mix short (1.32 of 2 s) when a music layer met time-stretched V1
  sound; every mix input is now padded to the plan length (found by render verification in
  `scripts/ci_linux.sh`). Tests:
  `tests/speed.rs` (frame codes at 2x/0.5x, pitch and level, ranges vs full render incl. a
  25 fps fixture `red25.mp4`, music and overlay at speed, `BAD_SPEED`), unit tests. Rounding
  rules in topic `time` and PROJECT_FORMAT.md; decision D20. Schema 1,293 → 1,289 tokens.
  Original: `| speed(2)` / `| speed(0.5)` (setpts/atempo chain, atempo in 0.5–2 steps);
  timeline length = source length / speed; frame-accurate rounding rules documented.
- [x] **P4.3 Keyframes.** Done: `Key`/`PosKey`/`Keys` in `Clip.keys` (boxed; volume, scale,
  pos, opacity at clip-local times), `interpolate` (linear, held outside), `Clip::transform_at`;
  `volume(keys=[(t, db)...])` (replaces the gain; `volume(db)` drops keys), `transform(scale=,
  pos=, opacity=)` accept `[(t, v)...]` (a plain value drops that property's keys;
  `transform()` drops all); `BAD_KEYS`; `OVERLAY_OUTSIDE_FRAME` at every key time. Render:
  piecewise-linear expressions of item-local time — `asetnsamples=256` + `volume eval=frame`,
  `scale`/`overlay` with `eval=frame` (even rounding as `Transform::rect`), opacity via `geq`
  on alpha (before an animated `scale`: `geq` froze the size). Identical on FFmpeg 6.1/9.0.
  Tests: `tests/keys.rs` (ramp levels, box/blend at keys and half way, range inside keys,
  `BAD_KEYS`), unit tests. Decision D21. Schema 1,289 → 1,296 tokens. Original: keyframes for
  transform/volume (`volume(keys=[(0s,-20db),(2s,0db)])`), linear only first.

### P5 — Editing operations

- [x] **P5.1 Split.** Done: `Clip::split` (source cut at `speed.src(frames)`, fade-in to `_a`,
  fade-out to `_b`, `Keys::split` with the value at the cut on both sides), `split(c, at=)`
  (clip-local timeline time, rounded to a frame; replaces `c` on V1, overlay tracks — `_b` at
  `_a`'s end frame — and A2, deletes `c`; errors for a point outside, taken names, unnamed or
  modified clips). The render must not change: sped/rate-converted second halves start between
  source frames and were sampled one frame off, so inputs now seek 0.5 s early and are timed
  from the in point (`setpts=PTS-off/TB`, `fps=…:start_time=0`; checked identical on FFmpeg
  6.1/9.0). Tests: `tests/split.rs` (whole vs split render: frame codes, pixels, levels; the
  time-stretched sound meets with a phase jump within 1 dB at the cut), core/lang tests. Topic
  `editing`, decision D22. Original: `split(clip, at=)` (creates two clips with stable ids
  `name_a`/`name_b`).
- [x] **P5.2 Trim edits relative to the cut.** Done: unary `+` (parser, GBNF), `| trim_in(d)` /
  `| trim_out(d)` (timeline time scaled by speed; `trim_in` keeps keyframes on the material via
  `Keys::shifted`), `roll(a, b, d)` (adjacent on V1, a dissolve between allowed; length stays),
  `slip(c, d)`; errors when less than a frame is left. Ripple comes from the magnetic V1.
  Tests: `tests/trims.rs` (frame codes on both sides of the cut after each edit), lang/core
  tests. Topic `editing`. Original: `| trim_in(+0.5s)`, `| trim_out(-1s)`; ripple is the
  default on V1 (magnetic), roll/slip as explicit ops `roll(a, b, +5f)`, `slip(c, +10f)`.
- [x] **P5.3 Markers.** Done: `Project.markers` (sorted `{at, label}`, omitted when empty),
  `marker(t, "label")` (returns the time; duplicates stored once), `marker("label", n=)` (a
  marker's time anywhere a time goes), `remove_markers(label?)`; `BAD_MARKER`,
  `MARKER_PAST_END`; observations (`; N markers`, a `markers:` line on change), `inspect
  q=timeline`, `diff` `~markers`. OTIO export of markers is part of P7.1. Tests: lang
  `markers_label_times_and_resolve_them`, engine `markers_are_shown_listed_and_saved`.
  Original: markers `marker(at, "label")` on the timeline, listed in `inspect q=timeline`,
  exported to OTIO.
- [x] **P5.4 Nested sequences.** Done: `Project.sequences`, `Item::Sequence`, `v1_flat()`
  (expansion in place with top-level indices, depth 8, cycles expand to nothing),
  `layout()` and V1 validation on the flat list, `BAD_SEQUENCE`/`UNKNOWN_SEQUENCE`;
  `s = sequence(...)` (bound, updates in place), use in `timeline`/`append`/`insert`,
  `remove(s)`, `del("s")`, `dur(s)`, `split()` inside sequences; observations `s/clip`.
  Tests: core `sequence_rules`, lang `sequences_nest_and_follow_their_definition`, engine
  `sequences_render_in_place_and_follow_their_definition` (frame codes, redefinition).
  Decision D23. Original: nested sequences `s = sequence(a, b)` usable as a clip on V1.

### P6 — Perception extras and performance

- [x] **P6.1 Faster frame extraction.** Done: `decode::extract_frames` decodes dense picks
  (more than 8, ≤ 2 s apart on average, neighbours ≥ 0.1 s apart so no two share a frame) in
  one sequential pass (`-ss first`, `select` on `selected_n`/`t`, `-fps_mode passthrough`),
  falling back to one seek each when the pass yields a different frame count. Measured first:
  batching seeks into fewer processes gave nothing (3.46 vs 3.45 s; decoding from keyframes
  dominates), the sequential pass 0.75 s, byte-identical. `benchmarks/run.py` gained a 48-frame
  sheet of a 60 s 1080p file with 250-frame GOPs: 3.1–3.75 s before, 0.85–0.9 s after (cold).
  Tests: engine `dense_sheets_decode_in_one_pass_with_the_same_frames`, unit `select_expr`.
  Original: one FFmpeg process per sheet (`select` filter on a sorted frame list, or segment
  seeks) when n > 8; benchmark before/after in `benchmarks/run.py`.
- [x] **P6.2 Dissolve/fade detection.** Done: `FrameStat.thumb` (16x9), `detect_gradual`
  (6 frames to 3 s, MAD ≥ 0.5 per frame, monotonic thumbnail drift ≥ 8, collinear at a
  quarter/half/three quarters, slow ends trimmed; fade by a black end, dissolve by a contrast
  dip and blend luma), `VideoAnalysis.gradual` (analysis version 2), shots split at the middle,
  hard cuts inside dropped, `inspect q=asset` line. Histogram drift (the original design) was
  measured non-monotonic on test patterns, hence the thumbnail. Tests: unit
  `finds_dissolves_and_fades_but_not_motion` (dissolve, fade, pan, exposure ramp), engine
  `tests/gradual.rs` (FFmpeg `xfade`/`fade` at their frames; the hard-cut fixture gives none).
  Original: gradual change over ≥ 6 frames with monotonic histogram drift.
- [x] **P6.3 Sharpness.** Done: `video::sharpness` (Laplacian variance of luma, `None` for
  flat frames), `Shot.sharpness` (analysis version 3) measured by `decode::measure_sharpness`
  on representative frames fitted into 320x320, `BLURRY_LIMIT` = 30 from measurements (sharp
  1080p test images 235–1618, sigma 8 blur 15–33), lint `BLURRY_SHOT` (WARN), `inspect`
  and `watch` metadata. Tests: unit `sharpness_ranks_detail_and_skips_flat_frames`, engine
  `blurry_shots_are_measured_and_flagged`. Original: sharpness metric (Laplacian variance at
  320 px on representative frames) → lint `BLURRY_SHOT`.
- [x] **P6.4 Annotation library.** Done: `Cache::notes`/`put_notes`
  (`<cache>/v1/media/<fp>/notes.json`, `LibraryNote` with the project key = project file
  path or `(unsaved) name`); `Engine::sync_library` after every eval and state-changing `tx`
  mirrors the project's notes of each asset whose notes changed (deletions remove them);
  `inspect q=annotations` appends other projects' notes for the project's assets (filtered by
  id/tag/text, identical notes not repeated) as `source=library (file #id)`. Test:
  `tests/library.rs`. Original: cross-project annotation library keyed by fingerprint,
  merged into `inspect q=annotations` with `source=library`.
- [x] **P6.5 Hardware decode for analysis.** Done: `Capabilities.hwaccels` (`ffmpeg -hwaccels`),
  `analysis_hwaccel(codec, pix_fmt)` = VideoToolbox for HEVC with > 8 bits per sample only,
  `analyze_video(..., hwaccel)` retries in software when the hardware run fails (not on
  cancel), `CINECUT_HWACCEL=off`, `doctor` line. Measured first (M3 Pro, FFmpeg 9.0.2): faster
  only for 10-bit HEVC (1080p 1.9 vs 3.35 s, 4K 2.85 vs 3.7 s); 8-bit H.264/HEVC 1.5–6.5x
  slower in hardware; frames identical. VAAPI detected but unused (not measured). Tests: unit
  `hardware_decode_only_for_deep_hevc`, engine `hardware_decode_gives_the_same_analysis_or_falls_back`
  (10-bit HEVC: hardware = software = fallback from an unknown decoder). Decision D24.
  Original: hardware-accelerated decode for analysis where available
  (`-hwaccel videotoolbox|vaapi`) behind capability detection, with a fallback.

### P7 — Interop, platform, distribution

- [x] **P7.1 OpenTimelineIO export.** Done: `cinecut_model::otio::to_otio` (`Timeline.1` JSON:
  V1 clips/gaps at the project rate, dissolves as centred `SMPTE_Dissolve` transitions with
  `floor(d/2)`/`d − floor(d/2)` offsets, V2..V9 and A2 tracks with gaps, markers as `Marker.2`,
  speed as `LinearTimeWarp`, losses in `metadata.cinecut`), `export kind=otio` (`.otio` only),
  CLI by extension (`.otio`, also `.srt`/`.vtt`). Checked by loading with `opentimelineio`
  (same duration). Tests: core `v1_maps_clips_gaps_and_centred_dissolves`, engine
  `otio_export_matches_the_timeline`. Decision D25. Schema 1,310 → 1,324 tokens. Original:
  clips with source ranges in rational time, gaps, transitions, markers; document losses
  (fades → metadata).
- [x] **P7.2 EDL and FCPXML.** Done: `cinecut_model::edl::to_edl` (CMX3600: `C` events,
  dissolves as a held outgoing line + `D` event, A2 events, `M2` for speed, NDF timecode at
  the rounded rate from 01:00:00:00) and `cinecut_model::fcpxml::to_fcpxml` (1.10: storyline
  asset-clips/gaps, centred `Cross Dissolve`, overlays on lanes 1..8, A2 on lane −1, markers,
  `timeMap` for speed, exact rational seconds); `export kind=edl|fcpxml`, CLI by extension;
  limitations listed in MCP.md. Read back with OTIO's `cmx_3600` and `fcpx_xml` adapters.
  Tests: core `cuts_gaps_and_dissolves`, `rational_seconds_are_exact`, engine
  `edl_and_fcpxml_exports_hold_the_cut`. Schema 1,324 → 1,345 tokens. Original: EDL (CMX3600)
  and FCPXML export; document limitations per format.
- [x] **P7.3 Colour.** Done: `plan::SourcePicture`/`source_picture` (stretch to the display size
  for non-square pixels, `hdr` for PQ/HLG, `bt601` for tagged BT.601 or untagged standard
  definition — narrower than 1280 and at most 576 lines, the players' rule — and `full_range`);
  probe `display_width` includes the sample aspect ratio (probe cache entries versioned, so old
  ones are probed again); render stretches before fitting, converts with `scale`
  `in/out_color_matrix` and `in/out_range`, tone-maps HDR after `pad` (`zscale` to linear 100
  nits, BT.709 primaries, `tonemap=hable:desat=0`, BT.709 transfer), labels every V1 segment,
  gap, overlay and title `setparams` SDR BT.709/tv and the output again (+ `-color_*`); titles are
  converted to `yuva420p` with BT.709 before `overlay`, which otherwise blended the whole frame in
  RGB with a matrix chosen by the FFmpeg version. `Capabilities.tonemap`, `doctor` line, render
  refuses HDR without it; lint `HDR_UNSUPPORTED` (ERROR) / `HDR_TONEMAPPED` (INFO). `watch`
  extracts source frames through the same conversion (`decode::Look`, frame cache keyed by it).
  Measured (FFmpeg 6.1): PQ red 100 nits → (152, 0, 0) (untouched (118, 71, 46)), PQ 203-nit
  white → 201 (148), HLG red → (157, 0, 0) ((138, 56, 33)); BT.601 green (0, 192, 0) → 190–192
  converted, 160–162 passed through; untagged HD read by FFmpeg as BT.601 → (11, 224, 2).
  Tests: `tests/color.rs` (anamorphic, BT.601 + title, full range, untagged HD, render and
  `watch`; PQ/HLG on V1 and as an overlay where `zscale` exists — required in Linux CI via
  `CINECUT_EXPECT_TONEMAP=1` — else `HDR_UNSUPPORTED`), unit tests for `source_picture` and the
  probe cache version. Decision D26. Schema unchanged (1,345 tokens). Original: tag outputs
  BT.709; detect HDR (PQ/HLG) and tone-map via `zscale` when available, else ERROR
  `HDR_UNSUPPORTED`; honour SAR for anamorphic sources.
- [x] **P7.4 MCP 2026-07-28 and reads during renders.** Done: the server picks the era per
  request — `params._meta` with `io.modelcontextprotocol/protocolVersion` (`2026-07-28`) and
  `clientCapabilities` is served statelessly (`server/discover` with `supportedVersions`,
  capabilities, instructions, `ttlMs`/`cacheScope`; `tools/list` caching hints; `resultType` and
  `_meta` serverInfo on every result; `-32022` + `data.supported` for other versions, `-32602`
  for missing capabilities, `-32601` for the removed `ping`/`resources/list`/`prompts/list`),
  `initialize` keeps the older versions. The main loop owns the engine and an event channel; a
  call runs on a worker thread with the engine; while it keeps the project unchanged (`export`,
  `watch`, `inspect`), later read-only calls (`inspect`, `watch` of sources, `WatchReq::renders`)
  run on copies of `Engine::snapshot` (sessions cloneable, transcriber `Arc<dyn Transcriber +
  Sync>`), provided nothing earlier waits; others queue in order. Cancelled requests get no
  response (running: token, waiting: dropped); invalid arguments are `isError` results. Tests:
  `mcp_stdio.rs` `stateless_protocol_needs_no_handshake`, `reads_are_answered_while_a_render_runs`
  (inspect + a source frame during a 4K export in 0.2 s, an eval waits until the cancelled
  render stops, no response for it), the cancel test now uses a queued `tx` as the barrier;
  unit tests for `era_of` and the read-only rule. Spec read from modelcontextprotocol.io
  (2026-07-28: changelog, basic, versioning, discover, caching, stdio, cancellation, tools).
  Decision D27. Schema unchanged (1,345 tokens). Original: support the 2026-07-28 protocol
  (`server/discover`, per-request metadata); allow read-only requests (`inspect`, `watch` of
  sources) while a render runs.
- [x] **P7.5 History sidecar.** Done: core `HistoryIndex` (format `cinecut-history` v1: current
  content id, undo/redo entries, checkpoints with seq), `Session::history` (index + distinct
  states), `Session::restore` (undo/redo only when `current` matches the project, checkpoints
  always, missing states skipped, revisions clamped), `Session::forget_oldest` (undo, then redo,
  then the oldest checkpoint); snapshots carry their content id, computed once. Engine
  `history.rs`: `<file>.history/index.json` + `states/<id>.json`, written after every committed
  eval and every `tx` action but status/open (states first, index last, atomically; unreferenced
  states deleted), `HISTORY_MAX_BYTES` = 64 MiB (`set_history_cap` for tests), loaded by
  `Engine::new` and `tx open` (reply line), ids validated as 16 hex digits; `tx status` names
  the sidecar. Tests: engine `tests/history.rs` (restart keeps undo/redo/checkpoints and each
  state once; cap keeps the newest three states and no leftovers; a file changed outside keeps
  only checkpoints), core `history_round_trips_and_needs_the_same_current_state`. Decision D28.
  Original: persist undo history and checkpoints in a sidecar (`<project>.history/`) with a
  size cap.
- [x] **P7.6 Release workflow and install script.** Done: `.github/workflows/release.yml` — on a
  `v*` tag it builds `cinecut-core` for aarch64/x86_64-apple-darwin (one macOS runner for both:
  several macOS jobs at once were repeatedly left without a runner and cancelled after 15 min),
  x86_64/aarch64-unknown-linux-musl (static; the aarch64 one on `ubuntu-24.04-arm`) and
  x86_64-pc-windows-msvc, smoke-tests each native binary (`--version`, `spec time`), packages
  `cinecut-core-<target>.tar.gz`/`.zip` (binary, LICENSE, README), writes SHA256SUMS and publishes the
  release with the tag's annotation as its text (`--verify-tag`, generated change list after
  it); a push to master that changes only the workflow builds without publishing (CI skips
  such pushes). `install.sh` (POSIX sh, runs from `main()` so piped stdin is safe): FFmpeg
  (Homebrew/apt), then the latest release asset for the platform checked against SHA256SUMS
  (a mismatch stops it; `--version` must run) into `~/.local/bin` (or `~/.cargo/bin` after a
  source install), else a source build (C linker, Rust via rustup, `cargo install --git`);
  `doctor`; `claude mcp add --scope user` / `codex mcp add` + the skill;
  `CINECUT_FROM_SOURCE`, `CINECUT_SRC`, `CINECUT_RELEASE_URL`, `CINECUT_NO_AGENT`. Tested in clean
  `ubuntu:24.04` containers: source build (125 s from nothing), release download from a local
  server (1 s, no Rust), a corrupted checksum (stops, nothing installed), no release (falls back
  to the source build); shellcheck in CI; the x86_64 macOS cross build was run under Rosetta.
  README cut to the one-line start (details in docs/INSTALL.md, docs/VERIFICATION.md).
  v0.1.0 tagged and released. Original: release workflow: macOS (arm64/x86_64), Linux
  (x86_64/aarch64 musl), Windows binaries on tag; install script; README install section.
  FFmpeg stays external.

### P8 — Evaluation

- [ ] **P8.1** Agent benchmark vs. raw FFmpeg (protocol in `benchmarks/README.md`) on properly
  licensed real footage with reference annotations; publish transcripts (`cinecut-core mcp --log`) and
  measured results only.

### P9 — From real-footage feedback (2026-12-15)

The first session on real footage hit these; order agreed with the user.

- [x] **P9.1 Long timelines render without ranges.** Done as designed: `RenderPlan::inputs`, `plan::MAX_RENDER_INPUTS`, `plan::parts`, media `render_parts`/`compile_part`/multi-plan `measure_mix`, parts in a hidden directory beside the destination, `RenderReport.parts` and "in N parts, joined and verified" in the reply, `Engine::set_render_input_limit` for tests. Checked first on FFmpeg 6.1 and 9.0 that libx264 parts with B-frames join by concat copy with every frame in place at 30 and 30000/1001 fps. Beyond the design: picture and sound render in separate FFmpeg runs for every render (also one part) — in one run, FFmpeg 6.1 ended the sound early after a dissolve, in parts and in whole-timeline renders alike (found by this test in `scripts/ci_linux.sh`). Tests: `tests/parts.rs` (incl. the last clip heard to the end), core `long_ranges_split_into_parts_that_fit`. Decision D29. Original design: A render needs one FFmpeg input per segment,
  audio layer, overlay and title, capped at 300; longer timelines had to be exported in ranges
  and joined outside Cinecut, without verification. Design: core counts a plan's inputs
  (`RenderPlan::inputs`) and splits a range into consecutive parts that each fit
  (`plan::parts`: boundaries at hard cuts between V1 segments when possible, otherwise any
  frame; monotonic input counts, binary search). Media renders each part with the same graph
  as a range render — picture encoded with the final settings into an MP4 without sound, the
  mix (master stage included) as f32 PCM — then joins the pictures with the concat demuxer
  without re-encoding and encodes the joined PCM to AAC once (no codec priming at the joins),
  and verifies the joined file against the whole plan before moving it into place. The mix
  measurement for a loudness target streams the parts' PCM into one analyzer. Previews and
  range exports use the same path. Accept: with the input limit lowered in a test, a timeline
  with cuts, a dissolve, a title and a music bed across part boundaries renders in several
  parts with the same frame codes at every boundary and the same decoded sound as the
  one-part render (both FFmpeg 6.1 and 9.0); frame count, duration and audio verified; the
  reply says how many parts were rendered.
- [x] **P9.2 Colour grading and LUTs.** Done: `core::look` (`Look`, `Grade`, `Lut` with fingerprint and mix; on `Clip.look` and `Settings.look`, omitted when neutral), `BAD_GRADE`; `perception::look` (`grade_rgb`, `.cube` 1D/3D parsing with domains, trilinear sampling, `look_rgb`, `bake` to 33³); language `| grade(...)`, `| lut(...)` and the same without a clip for the whole frame, `Host::read_lut` (policy, `.cube`, ≤ 32 MB, parsed, fingerprinted); lint `MISSING_LUT`, `LUT_CHANGED`; render bakes each look (`bake_looks`) and applies `lut3d` (tetrahedral, `gbrp16le`/`gbrap16le` with explicit BT.709) in the V1 and overlay chains and on the joined frame before titles; OTIO metadata; topic `color`. FFmpeg filters were not used one by one (D30). Tests: `tests/grade.rs` (pixels vs. `look_rgb` within 4 levels; overlay; whole frame; lint), perception/core/lang unit tests. Schema 1,345 → 1,351. Original: `| grade(exposure=, contrast=, saturation=, temp=,
  tint=)` and `| lut("look.cube", mix=)` on clips (V1 and overlays) and the same on
  `project(...)` for the whole picture; applied in the SDR BT.709 stage after the conversions of
  P7.3 (FFmpeg `eq`/`colortemperature`/`lut3d`); `.cube` files go through `FsPolicy`, missing or
  unreadable LUTs are lint errors. Accept: pixels of known test colours after each control and
  after a known LUT (identity and a channel swap) on FFmpeg 6.1 and 9.0; `watch` of the
  timeline shows the grade; OTIO/FCPXML keep it in metadata.
- [x] **P9.3 More audio tracks.** Done: `audio_track_number`, `MAX_AUDIO_TRACK`, `Project::audio_track_id_mut` (tracks after the video tracks in number order), `BAD_TRACK` for other audio ids; `music(..., track=)` moving beds, `remove_music` on every track; observation per track; OTIO audio track per An, FCPXML lane −(n−1), EDL A2 only. Crossfades need no new rule (fades on two tracks). Tests: `tests/audio_tracks.rs` (levels alone and at the crossfade midpoint, a range continuing both fades, OTIO/FCPXML tracks), lang `music_goes_on_audio_tracks_a2_to_a9`. Original: Positioned audio tracks A2..A9 (`music(..., track="A3")`),
  overlapping beds on different tracks, crossfades between beds on one track; mix and lint
  per track. Accept: tones of overlapping beds measured in the mix at their levels, a crossfade
  measured at its midpoint, ranges continue both; exports map the tracks.
- [x] **P9.4 Proxies.** Done: `media::proxy` (`make_proxy`: the render's source conversions, fit into 1280x720, H.264 `-g 12 -bf 0`, passthrough timestamps, AAC; temp file then rename), engine `proxy.rs` (`inspect q=proxy id=`, cached at `<cache>/v1/media/<fp>/proxy-v1.mp4`, `use_proxies` on preview plans, `is_heavy`), analysis and watch source frames read the proxy, `RenderReport.proxies`, lint `HEAVY_SOURCE` + watch hint, CLI/MCP `proxy` query. Built on request, not automatically (D31). Tests: `tests/proxy.rs`, unit `proxies_fit_into_720p`; measured on 4K 10-bit HEVC (VERIFICATION.md). Schema 1,354 → 1,369. Original: Cinecut makes light proxies (e.g. 1280 px H.264 all-intra, cached by
  fingerprint) for heavy sources (4K, 10-bit HEVC) on demand, uses them for analysis, `watch`
  and previews, and the originals for final renders. Accept: the same shots/frames from proxy
  and original within measured tolerances; preview and analysis faster on 4K HEVC (measured);
  final renders unchanged.

### P10 — Editing depth (2026-12-15)

Open ROADMAP items, ordered by their use in editing real footage. P8.1 still waits for licensed
footage.

- [x] **P10.1 Ducking.** `music(..., duck=-12db, duck_fade=0.25s)`: `core::duck` (`Duck`,
  `merge`, `duck_keys`: own level plus an envelope with linear ramps, close regions merged),
  `Clip.duck`, `BAD_DUCK`; engine `duck.rs` (`heard`: transcript words, else sound outside
  measured silences, mapped through V1 placements and speed; `apply_ducking` on every plan and
  part), observation flag, OTIO metadata. Tests: `tests/duck.rs` (levels under V1, in a pause,
  half way up a ramp, in a range; words only with a transcript), core unit test. Decision D32.
- [x] **P10.2 Beats.** Done: `perception::beats` (three-band onset envelope at 100/s,
  autocorrelation tempo 60..200 BPM with a 120 BPM prior, phase, beats snapped to onsets; none
  without a clear pulse), `AudioAnalysis.tempo/beats` (analysis version 2), `inspect q=asset`
  line, `Host::beats`, `beat(x, n)` (asset: source time; placed clip: timeline time). Tests:
  unit click tracks at 90/120/150 BPM and a steady tone, lang `beats_are_times_in_the_source_or_on_the_timeline`,
  engine `tests/beats.rs` (AAC click track: 120 BPM, third beat of a bed at 1 s at 2.0 s).
  Downbeats and real-music accuracy not done/measured. Decision D33. Original: beat and
  downbeat detection for music (onset strength, tempo), shown in `inspect q=asset`/`watch
  mode=audio` and usable as times (`beat(bed, n)` or markers), so cuts land on the beat.
- [x] **P10.3 More transitions.** Done: `dip(d, color=)`, `wipe(d, dir=)`, `slide(d, dir=)` next
  to `dissolve`; `TransitionKind` (11 kinds, `xfade`, `dip`), `Segment.transition`; wipes and
  slides via `xfade`, dips as symmetric linear fades (trim + fade + concat); OTIO
  `Custom_Transition` with the kind, EDL/FCPXML as named dissolves. Tests:
  `dips_wipes_and_slides_draw_their_frames` (frame colours at a quarter and the middle of each
  kind, frame counts), lang `dips_wipes_and_slides_are_transitions`. Decision D34.
- [x] **P10.4 Easing.** Done: `Ease` (linear, ease, ease_in, ease_out, hold) and `Curve` (ease and
  the `span` a split leaves) on every key; `key_value`, exact `Keys::split`; eased FFmpeg
  expressions; per-key `(t, v, "ease")` and call-level `ease=`; `BAD_KEYS` for bad spans;
  ducking over eased beds. Tests: core `eased_keys_follow_their_curves_and_split_exactly`, lang
  `keys_take_an_ease_each_or_for_the_call`, engine `tests/easing.rs` (levels at 0.5/1/1.5 s of an
  eased ramp, hold, the same after a split; an `ease_in` overlay at a quarter of the way at half
  the time). Decision D35.
- [x] **P10.5 Segment render cache.** Done: previews are cut into content-defined parts
  (`plan::cache_parts`: a boundary at a V1 hard cut when the starting segment's hash is 0 mod 4,
  at most 30 s apart) and `media::render::PartCache` keeps each part's picture and sound under
  `<cache>/parts`, keyed by the FFmpeg arguments (temporary title/look files by content, inputs
  by size and mtime, the FFmpeg version), LRU-trimmed at 2 GiB; the report says how many came
  from the cache. Finals do not use it. Test: `tests/part_cache.rs` (unchanged preview: all parts
  reused; after shortening one clip all but the parts around it reused, frames checked). Measured
  on 72 s of 1080p in 48 clips: 3.96–4.48 s before, 4.7 s with an empty cache, 0.82 s unchanged,
  1.49 s after a local edit (12 of 14 parts reused). Decision D36.

### P11 — Text that fits the film (2026-12-25)

- [x] **P11.1 Look of titles and subtitles.** Done: `core::text` (`TextStyle`, `Preset`, `Weight`,
  `FontFile`, `Shadow`; shared by `Title`, `Subtitles`, `PlannedTitle`), `style=`, `weight=`,
  `font=`/`face=`, `outline=`, `outline_color=`, `shadow=`, `radius=`, `padding=`,
  `line_height=`, `margin=` in `title()` and `subtitles()`; `perception::text::Font` (bundled
  weights, faces of files), Gaussian shadow, rounded box; `media::fonts`; lint `MISSING_FONT`,
  `FONT_CHANGED`, glyph checks for burned-in subtitles, `TEXT_TOO_SMALL` by the shorter side.
  Tests: golden hashes of 0.4.1 titles, JSON byte for byte, weights, collections, shadow, box
  geometry, engine `tests/text_style.rs` (pixels of rendered files, reopened projects, preview
  caches after a style or font change). Decision D44.
- [x] **P11.2 Checked speech.** Done: `inspect(q="transcript", id=, from=, to=, verify=true)`;
  `core::hearing` (`agree`: alignment and votes), `Transcriber::hear` (six passes in one run),
  `media::lock` (one speech-model run at a time on the machine), engine `hearing.rs` (cache per
  range, reply, lint `SUBTITLE_UNCONFIRMED` and `SUBTITLE_UNCHECKED`), CLI `--verify`. Tests:
  core unit tests, engine `tests/hearing.rs` and `tests/transcripts.rs` (stub), CLI and MCP.
  Schema 1,421 → 1,446. Decision D45.

### P12 — Effects: an engine, not a collection (2026-12-25 to 2026-12-27)

**Goal.** An agent can make an effect Cinecut has never heard of, in Cine-Pipe, look at it,
correct it and use it in the edit: graphics over footage, full-frame cards between shots, inserts
with a treated picture, animated text. Cinecut ships the engine; collections are separate files.

**Done** (P12.1 to P12.9b, decisions D46 to D55): drawings in SVG over time, effects with parameters
on clips and as clips of their own, operations on layers, freeze frames and speed ramps, clips as
parameters and transitions of one's own, packs, `watch` without a render, lint of what they show,
previews and exports; 0.6.0 was released after P12.5. What follows is the plan as it was carried out.

**Owner's decisions.**
- Extend Cine-Pipe and the API; no second language.
- Effects are a tool that is there when needed. No text, lint or hint may suggest adding one.
- No built-in collection now. The effects in the tests prove that the engine is sufficient; they
  are not a product. A collection must be possible later without touching Cinecut (`import()`).
- Release and tag only when the owner says so.

**What 0.5.0 can and cannot do.** A mock-up (grey insert with a viewfinder frame, blinking REC and a
running timecode) worked with `grade(saturation=0)` and `place(fx, at=start(c))`: assembly, anchors,
transparency and `watch` of the timeline are there. The frame itself had to be drawn by an outside
script, one SVG per frame, and joined into a transparent MOV. Missing: drawing, anything that
depends on time except keyframes, user-defined operations, picture operations other than grade/LUT
(V1 clips cannot even be scaled), freeze and speed ramps. `watch target=<clip>` shows untouched
source frames (`engine/src/watch.rs`, `subject`), and the cache has no size limit.

**Target syntax** (adjust where the parser demands it, keep the meaning):

```python
effect viewfinder(label="REC", color="white") {
  k = ease_out(t / 0.35s)                       # a local value; may depend on time
  picture | grade(saturation=0)                 # layer 1: the clip's own picture
  draw("""<svg viewBox="0 0 {w} {h}">… opacity="{k}" … {label} {timecode(t)} …</svg>""")   # layer 2
}
aside = talk | trim(29.4s, 32.6s) | viewfinder(label="REC")   # any clip on any video track
card  = draw("cards/chapter.svg", dur=3s, title="Day two")    # a silent clip for V1 or V2..V9
timeline(a, card, aside, b)
import("packs/news.cine")                                     # effect definitions only
```

**Model.**
1. An effect is an ordered stack of layers: `picture` (may appear several times), `draw(...)`,
   `fill(color)`. Layers take operations (P12.6). Every number in it may be an expression.
2. Time: `t` from the clip's start, `dur`, `p` (0..1), `frame`, `fps`; `w`, `h` are the project's
   frame, so previews draw the same composition smaller (D17).
3. Frame n depends only on the definition, the arguments, the input frame and the settings: no
   state between frames, no clock, `random(seed)` is a hash. Hence exact ranges and parts,
   frames in parallel, a cheap `watch`, a content-addressed cache.
4. Order on a clip: source, speed, grade/LUT, effects as written, transform, fades. Sound untouched.
5. `split()` stays render-identical: the halves keep the effect's clock (offset and full length).
   Trims restart it: an effect belongs to the clip, not to the material.
6. Re-defining an effect changes every use, like a sequence. Its text and the text of its drawings
   are stored in the project, so editing or losing a pack never changes an old film; images and
   fonts stay files with fingerprints (missing: error, changed: warning, as for fonts).
7. A project that uses drawings or effects is written as format version 2, so an older Cinecut
   refuses it (`Project::from_json` already does) instead of rendering without them. Every other
   project stays version 1, byte for byte.
8. Errors name the effect and line:col, inside drawings too. Nothing is dropped silently: an
   unsupported SVG element is an error that names it.
9. Inputs of an effect are a list from the start (one `picture` until P12.8).

**Rendering.**
- Drawings: SVG through `resvg` (pure Rust, MIT/Apache-2.0, no browser; its README promises the same
  pixels on every platform). Default features off: no system fonts, only the bundled Inter and font
  files through `FsPolicy`. References to files or URLs inside an SVG are refused; images come in
  as parameters. tiny-skia pixels are premultiplied, overlays expect straight alpha.
- Picture operations are Cinecut's own arithmetic on RGBA frames in encoded BT.709 (as D5, D16,
  D30; the pipes carry 4:2:0, D46), not FFmpeg filters: equal on every FFmpeg, any parameter can follow time, testable without
  FFmpeg. Filter strings from an agent are never accepted.
- Baking: FFmpeg decodes the clip (after speed, rate and look) into a pipe, frames are computed on
  several threads, a second FFmpeg writes an intra-only intermediate at the render's fitted size,
  and the existing graph reads it like any source. Picture and sound already run apart (D29), so
  the sound keeps reading the original. Without effects no code path changes. `process.rs` gives
  processes nothing on stdin today: the new two-pipe function needs the same timeouts and
  cancellation, and no deadlock when either side dies.
- New pure crate `cinecut-effects` (templates, layers, pixel operations) on core and lang; media
  moves the frames, engine joins them. A panic in a third-party renderer must end as an error.
- Limits: evaluation steps, SVG size and nodes per frame, canvas size, blur radius.

**Considered and rejected.** HTML in headless Chrome inside Cinecut (a browser to install, results
tied to its version); raw FFmpeg filter strings (unsafe, differ between versions); an embedded
script language (a second language; reconsider only if expressions and loops prove too weak); GPU
shaders (differ between machines).

- [x] **P12.1 Measure, then decide.** Done; numbers and choices in D46. Gates met: drawing 36 to 990
  fps on one thread, pipe → drawing → pipe 149 to 414 fps at 1080p (gate 30; with real 2.7K HEVC the
  decoder is the limit, 21 to 26 fps, as it is without effects), binary +3.0 MB (gate 4). resvg with `text` and `raster-images`; 4:2:0 frames in the pipes with our own conversion,
  untouched samples copied; FFV1 intermediates; minimum Rust stays 1.89.
- [x] **P12.2 Expressions over time.** Done in `cinecut_lang::fx`: `mod(a, b)` instead of `%` (`10%` is a
  number), definitions do not use other effects (they are combined on the clip). Comparisons,
  `and`/`or`/`not`, `if(c, a, b)`; `min max
  abs floor ceil round sqrt pow sin cos clamp lerp`; `ease ease_in ease_out` with the curves of
  keyframes, `keys([(t, v, ease)...])`, `blink`, `random(seed)`, `noise(x, seed)`; `mix` of colours;
  `timecode fixed upper len words chars text_width`. Triple-quoted strings. Templates: `{expr}`,
  `{for i, x in list}`, `{if}`/`{else}`, `{end}`, `{{`/`}}`; inserted values are XML-escaped. `t`
  exists only inside effects and drawings. `text_width` comes through a trait like `Host`, because
  lang depends on core only. Accept: table tests, limits, error positions, every existing script
  evaluates as before.
- [x] **P12.3 Drawings as clips.** Done; the drawn frames are the same on macOS (arm64) and Linux (x86-64). `draw(svg or file, dur=, name=value...)` makes a generated source:
  a clip without sound for V1 (over black) and V2..V9, with trim, transform, keys, fades, grade,
  anchors, split, sequences and dissolves. The plan leaves its path to the engine, which draws at
  the render's size. First golden tests of old projects: framemd5 of a render, bytes of the JSON.
  Accept: hashes of drawn frames equal on macOS and Linux in CI; pixels of the exported file; a
  range and split parts equal the full render; preview and export show one composition; Cyrillic;
  reopened project; cancelling leaves no files.
- [x] **P12.4 Effects on clips.** Done, with FFmpeg 9.1 and 6.1. Long renders are split so that the
  painted pictures of one part take at most about 2 GB. `effect name(params) { }`, `| name(args)`, `import()`, layers
  `picture` (with grade/LUT), `draw`, `fill`; `Clip.fx`; baking; `inspect q=effects` (parameters
  and uses; with `id=` the source, to copy and change). Accept: the viewfinder written only in
  Cine-Pipe; an effect that only passes `picture` through moves no pixel by more than the rounding
  measured in P12.1 and leaves the sound bit-identical; dissolves into and out of an effect clip;
  sped and rate-converted clips; `split` identical; clear errors for unknown, recursive and unused
  parameters or names.
- [x] **P12.5 Seeing and checking.** Done. Also `BAD_EFFECT` for a frame that cannot be
  drawn between those eval checks, and one finding for one definition on many clips. `watch target=<clip>` shows a clip with effects as it will look,
  computing only the frames shown, without a render; `watch target="effect:name"` shows a definition
  with its default parameters over a neutral picture. Lint on computed frames:
  `TEXT_OUTSIDE_SAFE_AREA` and `TEXT_TOO_SMALL` for text inside drawings, `EFFECT_EMPTY` (draws
  nothing), `FLASHING` (more than three opposing brightness swings in a second). Unchanging frames
  are drawn once. The cache gets a size limit, least recently used first.
- [x] **P12.5b Long clips.** Footage that cannot be seeked to a frame (another rate than the timeline,
  a changed speed) is decoded from the clip's start in every part, so an effect over one clip of n
  parts (a part is about 45 s at 1080p) decodes about n²/2 parts. Measured (M2 Pro, 60 s of 2.7K HEVC
  at 59.94 fps in a 30 fps film, 2 parts): 33 of 112 s go into frames that are dropped. Decode it once: `painted::jobs`
  marks a job that continues the one of the previous part (same graph, `skip` = previous skip +
  count); the decoder stays alive across parts and blocks on its full pipe between them. The frames
  come from the one graph of a whole render, cut at the same numbers. A part taken from the cache
  reads and drops its frames, or ends the decoder. Accept: frames equal to today's, bit by bit;
  cancel and failures leave no process; time of a 5-minute 59.94 fps clip under an effect.
  Done (D49): `painted::link` and `painted::Painting`, `process::Decoder`, `run_continued`,
  `skip_frames`. Frames of V1 segments and overlays are those of a decoder per part, bit for bit,
  for every split tested (1.5x, variable rate with a gap, 25 fps, fades, dissolves); a decoder
  that waits ends with the render on an error, a panic, a cancel or a killed FFmpeg, and when
  Cinecut is killed. At most 4 wait (about 180 MB each at 1080p); a cached part passes the frames
  on when they are at most twice those decoded, else ends the decoder. Measured (M2 Pro, release,
  5 minutes of 1080p H.264 at 59.94 fps under an effect in a 30 fps film, export in 7 parts,
  same output bytes): 107.7 s → 91.6 s, processor time 654 → 521 s. Decoding this light footage
  once takes 4.8 s (39 s of processor time), and 7 parts decoded it 4 times over; the gain grows
  with the number of parts and with what the footage costs to decode. Not changed: the sound of such
  clips, music, and such footage without effects across parts are still decoded from their start in
  every part (an overlay of 2 minutes of that clip over 4 parts of a preview: 8.4 s, against 5.1 s
  for the same overlay cut at the parts; music: under 0.1 s); see P13.1.
- [x] **P12.5c A seam that fails verification.** Found while testing P12.5b, older than it: a render
  in parts can end with "frame rate 30.01 != expected 30". The edit list of one part says 666 ms
  where its header says 667, so the joined picture is 0.65 ms short. Seen without effects: V1 25 fps
  footage 0-1000 ms, then a clip of a variable rate 300-1300 ms; V2 a clip at 1.5x with 200 ms fades,
  scale 0.5, from 300 ms; parts of 20 frames. Accept: that film renders in parts with the exact rate
  and frame count, on FFmpeg 6.1 and 9.1.
  Done (D50). The concat demuxer starts each part where the one before ended, by the length that
  part's file states. FFmpeg 9.1 writes a part encoded at 24, 30 or 60 fps with a movie time scale
  of milliseconds (at 23.976, 29.97 and 59.94 fps exact ones: 24000, 30000, 60000), and its edit
  list starts at the first decode time plus the smallest composition offset of the frames decoded
  before time 0, rounded down, with the length from there rounded up (`movenc.c`): for some orders
  of B-frames at a part's start it is a millisecond short, and its demuxer cuts the stream to it.
  Part 2 (20 frames, 666.67 ms) said 666 ms and lasted 10230 ticks of 1/15360 instead of 10240,
  part 3 started 0.65 ms early, and the joined file really had a short frame (502 ticks): the check
  was right. It was common: 17 of 37 three-part cuts of that film at 30 fps, 20 of 42 at 24 and
  60 fps. Where parts of a frame or two had evened out the decode times, the rate even verified
  while the frames after a seam were shown early. FFmpeg 6.1 (its source read, not run here) writes
  every edit list in milliseconds but starts it at the first frame and only rounds up, which its
  demuxer does not let lengthen a stream, so there the pictures joined right; its concat demuxer
  reads `duration` with the same code as 9.1's. The concat lists now give every part its
  planned length (`duration`, in microseconds rounded from the start of the whole), so each part
  starts on its exact frame and sample whatever its file says; the same lists fixed the sound of
  renders in more than about 30 parts (on 6.1 too), which slipped by a sample because a WAV's length
  reached the demuxer rounded to a microsecond. Part runs, their arguments and cache keys did not
  change: a part cache filled by the code before the change (a preview in 41 parts, the film in 3)
  was joined by the new code from the cache alone, exactly. Joins that were right give the same
  bytes (16 films at 24 to 60 fps compared); renders with an early seam or a slipped sound change.
  Tested on the frames and sound packets read back from the files: the film (also joined from the
  part cache), a sweep of six rates with parts of 1 to 50 frames (some films ending on a part of a
  frame), forty parts of a frame of silence; every frame on its time, the last lasting a frame, the
  picture its planned length, no slip in the sound; each test fails without the change. Each part's
  sound is still rounded to whole samples on its own: P13.2.
- [x] **P12.6 Treating the picture.** Done; decisions in D51. Operations on layers, all parameters
  over time, in the order written: `transform(scale, pos, rotate, opacity, crop)`,
  `mask(svg | round=)`, `blend(mode)`, `blur`, `sharpen`, `pixelate`, `vignette`, `grain`, `shift` of
  colour channels. Accept met: a picture in a rounded frame over its own blurred copy, a glitch from
  shifted copies and a push-in on V1 are rendered and compared with references computed from the
  plain frames (`cinecut-engine/tests/treated.rs`); each operation is tested on synthetic frames
  (`cinecut-effects/tests/treat.rs`). Speed at 1080p on one thread: blur 9 to 24 ms per frame at any
  radius (SVG's blur in P12.1: 27 ms, 36 fps; on a drawing redrawn every frame SVG's blur of σ 8
  adds 20 ms, ours 12), the other operations 4 to 34 ms; an export of 8 s of 1080p with one of the
  three effects takes 3.2 to 4.3 s, with an effect that only shows the picture 3.0 to 3.6 s.
- [x] **P12.7 Time.** Done; decisions in D52. `speed(keys=[(t, v), ...])` (source times, constant
  acceleration between keys) and `freeze(at=, dur=)` on clips, one map (`cinecut_model::pace::Pace`)
  for every time mapping, format version 3 only for projects that use them. Accept met: every frame
  of rendered ramps, freezes and both, on V1, overlays and clips with effects, in ranges, parts and
  after `split`, is the source frame the model says (frame codes read back,
  `cinecut-engine/tests/pace.rs`, also with 64 keys and 64 freezes); words and subtitles follow the
  map (`cinecut-lang` tests); the sound rule is documented (LANGUAGE, D52): stretched by Cinecut
  along the map with its pitch kept (`perception::stretch`), silent during a hold. Measured: 88 clicks
  through two ramps and a freeze within 1.56 ms of the map (1.50 ms after splits inside them), parts
  equal to the whole within 0.001, A2 beds and overlays on time, the hold silent (RMS below 0.001);
  `atempo` driven along a ramp was 2.8 s off and `rubberband` 11.7 ms. Plain projects keep their
  bytes, arguments and pixels (the goldens unchanged).
- [x] **P12.8 Two pictures.** Done; decisions in D53. Clips as effect parameters (split screen) and
  effects as transitions between V1 clips (`from`, `to`, `p`). Accept met: a split screen
  (`side_by_side(right=cam_take)`) and a custom transition (`reveal(dur=0.5s)`) written in Cine-Pipe,
  rendered and read back frame by frame (`cinecut-engine/tests/two_pictures.rs`): a shown clip's frame
  codes equal those of the clip alone (sped, rate-converted, frozen, with its own effect showing a
  clip, on V1 and an overlay), its last frame held, ranges, parts and splits equal to the whole; a
  drawn transition has the frame count of the dissolve of its length (105 for 0.5 s, 84 for 10
  frames between paced clips), the dissolve's frames outside the overlap, `from` and `to` the frames
  the dissolve mixes, the same sound sample for sample, and a range starting inside it equals the
  whole. Plain projects keep their bytes, arguments and pixels (the goldens unchanged).
- [x] **P12.9 Agents.** Done; decisions in D54. Documentation lands with every item; this is the final pass. First test on
  2026-12-25, before 0.6.0, with the public pages and the CLI only: a film leader, a colour change and a
  chat bubble with typed text were made without a failed eval, and the ordinary edit used no effect.
  Left from their reports: `inspect q=status` in a new process says `export: none` although the exported
  file is there; no maximum over a list; no name for the length of the film; no short list of reserved names;
  errors of the renderer point at the start of a `draw(` instead of the element; a pattern on a shape of
  1e-5 px ends in a panic of usvg, reported as an error. Topics `effects`
  and `drawing`, SPEC within its 1,700 bytes (2 left: consolidate first), MCP schema at most 1,490
  tokens, LANGUAGE, PROJECT_FORMAT, ARCHITECTURE, MCP, SKILL.md. Two fresh agents that know only the
  MCP texts: one is asked for an effect no document describes, and makes, watches, corrects and
  uses it; the other gets an ordinary edit without a word about effects, and uses none.
  Done: the status line checks the exported file on disk every time, and a note beside the project
  (`<project>.history/export.json`) carries it into a new process (fresh, stale, none: gone or
  replaced); `min`/`max` of a list in effects and in Cine-Pipe (two or more times or numbers, or a
  list; an empty list is an error that says so); `end()`, the end of V1, follows edits in `at=` and
  as `dur=` of drawings and effect clips (`drawing.follows`); one line of names no effect can have in
  topic `effects` and in the error; faults of the SVG renderer at their element (ids planted on a
  copy of the drawing) or "the whole drawing"; pattern tiles too small for their position refused at
  the shape before `usvg` would panic, and panics reported in our words. Texts read through MCP and
  corrected (misspelt effects suggested in errors, `inspect q=timeline` marks a length that follows,
  the error for watching a drawing that shows clips names the target). `SPEC` 1,681 bytes, MCP
  schema 1,463 o200k tokens. Accept met on
  2026-12-27 with two fresh agents that had only the server's own texts: one made a transition of six
  numbered running-track lanes and a pulse meter as long as the film (both compiled at the first try;
  shortening a clip kept the meter as long as the film), the other cut a 26 s recap with plain cuts
  and overlapping sound, read topic `effects` and used none. One eval of each failed, for the same
  reason: a clip named `place`.
- [x] **P12.9b What the two fresh agents found.** Done; decisions in D55. Wrong results, each
  reproduced first and tested with a test that fails without the fix: a frame watched alone (and a
  dense range) inside a clip's fade had the wrong level, and a range export restarted the fade of its
  sound, as did each part of an export in parts cut inside a fade (fades are planned whole and the
  range padded, faded and trimmed; 36 single frames against the export within 0.69 levels; tests
  `single_frames`, `painted_parts`); a growing overlay kept its first size over a dissolve, wipe or
  slide, or with a look or tone mapping (blended in 4:2:0, colours before the growing scale; tests
  `keys`, `color`), and with a fade or opacity failed to render; previews made by an older build
  could be shown (`RENDER_VERSION` in their key and in that of measured loudness); a printed time picked the frame before it (`Rate::frame_named` for `watch`
  times, the timeline's sound and an export's `from`; `trim`, `at=`, `split` unchanged); `inspect
  q=timeline` put the items of A3 under A2 (and the eval reply counted them as A2); `loudness()` was
  printed next to the gain it replaces; a take with a shoulder entering the frame was called a
  dissolve (detector unchanged: `inspect q=asset` says dissolves are estimates, PERCEPTION.md the
  numbers). Texts: the error for a built-in name offers a free name and lists them all (generated,
  also in topic `editing`); SPEC says topic `effects` covers draw and effect; topic `effects`: `mod`
  of negatives, `range` below zero, lists of lists, loops in loops, no names inside a loop, a
  parameter called `at`; topic `watch`: `size` per frame, where the label lies, the route; `watch`
  takes the faster route by itself (measured, 90 frames per frame shown; a cached preview of all of
  it serves; 40 frames of a 26 s film 2.1 s instead of 17.6 s); topic `lint`: the smallest text
  height, other texts of a finding named (three); `inspect q=lint` names the sound of V1 it could
  not check for cuts in speech; topic `audio`: overlapping sound at a hard cut and the dip of linear
  fades. ROADMAP: three ideas without a promise. `SPEC` 1,691 bytes, MCP schema 1,464 o200k tokens.
  The recorded runs of the 0.5.0 film changed in six lines (`format=yuv420` for its growing logo);
  the affected films are listed in docs/STATUS.md.

After P12.5 the engine is useful on its own: propose a release to the owner there.

**Not in P12:** a collection, tracking of moving objects, cutting people out of the background, 3D,
simulations with state, Lottie or After Effects import, sound effects. A finished video with
transparency from any tool still goes in through `place()`.

### P13 — After the effects (opened 2026-12-26)

- [x] **P13.1 Exact seeking of footage at a constant rate.** Done; decision D56. Footage at another
  constant rate than the timeline's (normal speed, no time map, 2 fps or more) in MP4/MOV or
  Matroska/WebM keeps the graph that decodes it from the in point, but its input is sought up to a
  second (and a key frame) before the frames needed, `-itsoffset` putting every timestamp back where
  that graph has it, and the frames before them are dropped right after `fps` (`plan::Seek::Kept`,
  `render::later`, `render::timed`): computing the frame shown from both rates was not enough, as
  `-ss` is truncated to microseconds and Matroska and 90 kHz MP4 put frames on the ties of `fps`.
  Every frame equal to today's, bit for bit, for 24, 25, 29.97, 50 and 59.94 fps footage in films of
  24, 25, 30 and 60 fps, as MP4 (its muxer's and a 90 kHz time base), MOV and Matroska, with
  B-frames, an open GOP and a single key frame, overlays with keys and fades, painted pictures,
  shown clips, ranges and parts (tests `cinecut-media/tests/seek.rs`, which fail when the frames are
  timed from the later point, and `cinecut-engine/tests/other_rates.rs`). Transport streams (no
  index: a seek landed after the frame, and at the in point too, as D57 below found), variable
  rates, speeds, speed keys and freezes stay decoded from the in point, and so does all sound (Opus and AC-3 were not exact when sought). Under an
  effect each part seeks instead of continuing a decoder: as fast for a whole render (19.54 s against
  19.57 s), faster for a range (0.90 s against 2.05 s); continued decoders stay for the rest. A 2 s
  range at the end of a 5 min 59.94 fps clip in a 30 fps film: 0.78 s instead of 3.93 s.
  `FRAMES_PER_SINGLE` re-measured with such footage and kept at 90.
  Then, decision D57 (a fix of every version since 0.1.0): footage in containers FFmpeg does not
  seek exactly started clips with a later frame held, whole exports included (MPEG-TS: 7 of 16
  clips of real footage, up to 14 frames). Measured per container which ones FFmpeg seeks exactly
  (MP4/MOV with long and open GOPs, Matroska with and without cues, AVI, MXF, FLV, ASF, NUT; WAV,
  FLAC, AIFF, MP3, AAC); fragmented MP4 lands a frame late without the half second of lead, which
  `watch` now reads too. The others are read as their entries say (`cinecut_model::entry`,
  `cinecut_media::entry`), learnt from their packets at import and cached: MPEG-TS from the byte of
  a key frame before the time (none where its clock jumps), Ogg a second earlier, MPEG-PS and the
  rest from their start; the first filters of each stream move the timestamps to count from the
  time asked for, so every frame gets the timestamp of an exact seek (FFmpeg 6.1 and 9.1 alike;
  `-itsoffset`, tried first, fails more than 10 s after where reading starts, as FFmpeg puts such a
  first timestamp back to 0), for every reader, each reading one stream: renders (V1, overlays,
  painted, shown clips, sound, stretched sound), `watch`, analysis, speech checks, transcription,
  proxies (which now keep the source's time base and read picture and sound apart). Shots found by
  analysis no longer lie early by the container's start. Tests `cinecut-engine/tests/entries.rs`
  (14 containers against the source decoded from its beginning: whole, range, parts, an overlay,
  effects, previews, watched frames, a proxy, sound at its sample, shots; and 42 s of MPEG-PS with
  B-frames, a TS with a single key frame, TS whose clock jumps or goes back, Ogg whose picture
  starts late, VP8 in IVF, sound-only TS and Wave64, with clips past 10 s, 20 s and to the end, on
  V1, on A2, held, previewed from a proxy and watched), and of the speech readers
  (`cinecut-media` `transcribe` tests), which fail without the change. `RENDER_VERSION` 3,
  `PROXY_VERSION` 2. A packet scan of a 30 min, 869 MB TS: 0.85 to 1.0 s.
  Then, decision D58 (a fix of every version since 0.1.0): footage whose time base is coarser
  than 1/600 s (AVI, MXF, Ogg Theora, MP4/MOV with the frame rate as their time scale) showed
  the source frame after (or before) the one it should in 4 to 31 of the 48 frames of the tests'
  films, because FFmpeg rounds a seek to that time base and `setpts` cuts times to it. The rule is now written down
  (PROJECT_FORMAT: the last source frame whose time from the in point, at the clip's speed, is
  less than k + 1/2 frames; a tie goes to the later frame). The engine learns each source's clock
  (time base and start, `cinecut_model::entry::Clock`, cached) and such sources' graphs time their
  frames in flicks (`settb=1/705600000,setpts=PTS-N`, `entry::exact`), with the same input
  arguments; `watch` finds their frames on the clock; their proxies are timed on their own.
  Finer time bases keep everything (their ties: STATUS, Known limitations; the exact graph for
  them too, (B'), waits for the owner). Tests `cinecut-engine/tests/time_bases.rs` (frames from
  the sources' timestamps: whole, ranges, parts with `-itsoffset`, speeds, keys, freezes, an
  overlay with keys and fades, effects, watched frames, a pass, proxies), D57's films with in
  points on frames, which fail without the change. `RENDER_VERSION` 4.
  Then, D57 amended (found by the coordinator): the second of lead was not safe in Ogg. After a
  seek the packets read first have no timestamps of their own unless the codec's parser works
  them out, and FFmpeg moves every stream by where their own times then lie: with FFmpeg 9.1,
  Theora with Vorbis whose key frames lie close showed a frame held for in points in its first
  three seconds and was heard up to 941 ms off, and Vorbis, FLAC and Speex whose pages begin with
  the rest of a packet up to 965 ms. Only Ogg whose only stream is Opus and whose clock runs on
  is now read a second early (its packets listed); every other Ogg from its start. Frames `watch`
  keeps, transcripts and speech checks of Ogg are made again (`entry::reading`). Theora with
  Opus, measured exact when sought, stays with the rule (DECISIONS, considered). In MPEG-TS a
  stream is read from a key frame only where its first packet there has a time of its own (a
  second listing with `-fflags +nofillin`): sound whose packets carry few times was up to 171 ms
  off. A chained Ogg is refused at load with a command that makes one stream of its sound
  (checked on Vorbis, Opus and FLAC chains), or to split it where its parts hold a picture. Lint
  now finds the speech checks of sources read through entries. Tests: `entries.rs` and
  `time_bases.rs` with Theora whose key frames lie 12 frames apart and in points through the first
  three seconds, sound-only Vorbis, FLAC and Opus whose pages begin with the rest of a packet and
  Opus as FFmpeg writes it (their pages checked, their arguments asserted), on V1 and A2; an
  MPEG-TS with a time on every fourth sound packet (A2, held, V1); chains refused and made whole;
  a check of an MPEG-TS in lint (`hearing.rs`); all fail without the change. Footage whose
  encoder the FFmpeg lacks is left out with a line (`CINECUT_EXPECT_ENCODERS=1` in CI on Linux
  makes it a failure). `ENTRIES_VERSION` 3, `RENDER_VERSION` 5. Not changed: Matroska's whole
  milliseconds (P13.2).
  Then, decision D59: the note of an export names the renderer, so one made before a fix is
  told as stale; previews in the cache are kept under 2 GiB.
- [x] **P13.2 Samples of parts from the whole's start.** Found in P12.5c: the sound of a render in
  parts can have a sample more or less than planned per seam, because each part plan rounds its own
  sample count (`frames_to_samples(to - from)`), and the roundings add up. Measured: parts (0,1),
  (1,2), (2,60) at 29.97 fps give 96097 samples for a planned 96096; (0,18), (18,36), (36,120) at
  59.94 fps give 96095. Inaudible, and no check fails. Proposed: a part's samples are
  F(to) - F(from), with F(k) the samples of the first k frames counted from the start of the whole,
  and its segments placed the same way. That changes the sound arguments, the cache keys and the
  bytes of parts at those rates only: where a frame is no whole number of samples (29.97 and
  59.94 fps at 48 kHz; also 24 fps at 44.1 kHz, 1837.5 samples), and not for a part from frame 0.
  Accept: the joined sound has exactly the planned samples at 23.976, 29.97 and 59.94 fps for any
  cuts, and films at integer rates keep their bytes (at 48 kHz).
  - [x] Step 1, samples of parts: done, decision D60. Ranges and parts count from the whole's
    start (a range of `[a, b)` has F(b) - F(a) samples); a part sought to a frame reads its sound
    from the whole's sample there (`render::heard`); fades a part cuts into are padded in samples.
    At 48 kHz 23.976 fps is 2,002 samples a frame and was right; at 44.1 kHz it was not. Whole
    renders keep their arguments at every rate, and films at 23.976, 24, 25, 30, 50 and 60 fps at
    48 kHz those of their ranges and parts too; `RENDER_VERSION` 6 (ranges at the other rates
    change). Tests: `cinecut-model/tests/samples.rs`, `cinecut-media/tests/samples.rs`.
  - [x] Step 2, sound sought in its container: done, decision D61. Every read of a source's sound
    starts half a second before it is needed (A2..A9 and overlays too), is placed by its own
    timestamps (`aresample=<rate>:first_pts=0`) and drops the half second by samples; sound read
    from a source's start is not sought. That fixes footage whose sound starts after its picture
    (heard early by that much since 0.1.0) and the reverse, Matroska sought between a key frame
    and the next block of sound, holes in sound, and the first 20 to 40 ms of AAC and MP3 beds.
    `RENDER_VERSION` 7. Test: `cinecut-engine/tests/late_sound.rs`. Left as they are, in D61:
    Matroska's milliseconds, decoder state after a seek, AVI with MP3, ASF with WMA, the first
    page of Vorbis and FLAC in Ogg that starts late, MPEG-TS whose picture starts late.
  - [x] Step 3, the analysis of sound counted from the container's start (as D57 did for shots),
    keeping the cached analyses of sources whose sound starts with the container: done, in D61.
    Analysis and transcription read the sound as renders do, from the container's start and
    placed by its timestamps; where a source's sound starts more than a millisecond after its
    container (learnt once from its entries or with one ffprobe call, kept in the cache), its
    analyses and transcripts have new keys (`-s1`), the others are kept (the same samples bit for
    bit, 17 kinds measured). The probe counts the sound's length from source time 0
    (`PROBE_VERSION` 3). Tests: `cinecut-engine/tests/late_sound.rs` (the third test),
    `cinecut-media` `transcribe.rs` (a region of sound that starts late).

### P14 — What an application needs, and the last roadmap items (opened 2026-12-28)

One item after another, each with its own commit. Every item keeps the goldens of films that do not use
the new thing, the MCP schema within 1,490 o200k tokens and `SPEC` within 1,700 bytes; no hint, lint or
text suggests grading or effects. 0.8.0 is P14.0, P14.0b and the progress of P14.1. HDR output is
dropped (the owner, 2026-12-28: not needed).

- [x] **P14.0 Pictures as media, HEIC included.** Why: photos of a phone go into films as clips do,
  and an iPhone writes HEIC. Today `load()` takes no picture at all; `draw(..., img=image())` takes
  PNG and JPEG only, refuses a photo stored turned (EXIF orientation, as phones store most of them)
  and one above 16.8 million pixels (phones make 24 and 48 MP), and asks for an SVG around it.
  - `photo = load("photo.heic")`: PNG, JPEG, HEIC/HEIF (WebP, TIFF, AVIF if FFmpeg reads them on
    6.1, 8.0 and 9.1 alike). An asset that is a picture: no length of its own, no sound; `photo |
    trim(0s, 4s)` or a default length gives it one (decide, say why); then it is a clip like any
    other on V1, V2..V9 and as an input of effects: transform, crop, grade, fades, transitions,
    split, `watch`, OTIO and FCPXML. No RATE_CONVERSION, HEAVY_SOURCE or similar for it.
  - Upright by EXIF/irot/imir (all 8 orientations); colours of the embedded profile (Display P3 on
    every iPhone) converted to the film's, not taken for sRGB; 10 bits and grey; alpha kept on
    overlays (a logo is `place(load("logo.png") | trim(..) | transform(..))`); the HDR gain map of
    iPhone photos is left out. Large pictures are scaled down once to what the film can show (a zoom
    included) and kept in the cache; never decoded again per frame.
  - `image()` in drawings takes the same files by the same path (turned, large, HEIC).
  - What FFmpeg does, measured 28 Dec on pictures `sips` made (tiles of 512, orientations 3, 5, 6,
    8) and on photos of an iPhone: 9.1 puts the tiles of a HEIC together, turns it and keeps the
    profile (`-vf` cannot be used in the same command as a tile grid); **8.0.1 lists the tiles and
    gives, without a word, the first 512x512 tile as the picture; 6.1.1 refuses the file ("moov atom
    not found")**. So FFmpeg's reading of HEIC is not used. Cinecut reads the container itself
    (ISO/IEC 23008-12: `meta` with `pitm`, `iinf`, `iloc`, `iref`, `iprp`: `hvcC`, `ispe`, `irot`,
    `imir`, `clap`, `colr`, `pixi`; the `grid` item; a single `hvc1` item without a grid; alpha by
    `auxl`), writes the primary picture's tiles as one Annex B stream (each is an IDR) and lets
    FFmpeg's HEVC decoder, which every version has, give the frames; Rust puts them together, crops
    to the grid's size and turns. The same bytes on 6.1, 8.0 and 9.1. Strict parsing with limits:
    sizes, counts and offsets come from an untrusted file (no allocation by a number read; fuzz-like
    tests of cut and changed files). `sips` and `heif-convert` are only for checking. JPEG (with
    orientation), PNG (8, 16 bit, alpha), TIFF, WebP and AVIF of one item read right on 6.1.1, 8.0.1
    and 9.1 alike (PSNR against the source over 40 dB; AVIF with a grid not tried: refuse it if
    FFmpeg shows one tile).
  - Tests: small synthetic pictures made by the tests; a HEIC with tiles and one with an orientation
    cannot be written by FFmpeg: make them once with `sips` from a synthetic picture and keep them
    in the repository (a few KB).
  - Accept: real photos of an iPhone (never in the repository) load, stand upright and are within a few
    levels of ColorSync's conversion; a film of 24 photos with slow zooms exports without decoding a
    photo more than once per part; films without pictures keep their arguments. SKILL.md, topics,
    LANGUAGE.md, EFFECTS.md (Ken Burns with a loaded photo), the message of `load()` of a picture
    (048a34f) replaced.
  - Done (2026-12-28, D62): pictures as clips, rendering from a prepared copy, effects and keyed
    overlays painted from the photo, `image()` of any picture (from a copy when its stored pixels
    are not the picture), `watch`/`inspect`/analysis, OTIO/FCPXML/EDL, project format 4, the
    reader (`cinecut_media::still`; `perception::{heif, exif, icc, photo}`: HEIC/AVIF of tiles
    and alpha, the orientations, profiles, HDR, chroma siting as ColorSync), copies prepared first
    as the progress stage `preparing pictures`, docs; tests `cinecut-engine/tests/stills.rs`
    (turned and HEIC pictures through the whole engine, profiles in `image()`),
    `cinecut-media/tests/still.rs` with the kept HEIC files, `cinecut-engine/tests/progress.rs`.
    Measured: 24 photos of 24 MP, 84.5 s of 1080p, export in 27.6 s cold and 19.8 s warm, 98.5 s
    cold with slow zooms (about 3 s preparing the copies). The whole suite runs on FFmpeg 6.1.1,
    8.0.1 and 9.1.
- [x] **P14.0b Ends with its client, more kinds of files.** Found by an application built on this engine
  (measured with 0.7.0): `notifications/cancelled` ends FFmpeg within 0.1 s, but when the client closes
  stdin a running export goes on to its end, and when the server is terminated or killed its FFmpeg goes
  on without it and the folder of parts beside the output stays.
  - When the client is gone, however it ended, everything it started ends within about a second, and
    nothing is left beside the output. Scripts that pipe requests into the server still get all answers.
  - No FFmpeg or whisper.cpp outlives the server, also when the server is killed.
  - Done (step 1, D63): the end of stdin lets the calls received run and be answered; a client
    that is gone (stdout without a reader, tried with a space every half second after stdin ended)
    cancels everything; the keeper, an `sh` beside the server, kills the process groups and
    removes the temporary files of a server that is terminated or killed (Unix; Windows leaves
    FFmpeg running then). `cinecut-cli/tests/ends.rs`.
  - `.dv`, `.qt`, `.caf`, `.oga`, `.wma`: refused today. Each is accepted once its picture and sound are
    measured to lie right on FFmpeg 6.1, 8.0 and 9.1, or stays refused with the reason written down.
  - Proxies: hardware decoding where it is measured faster than software and gives a picture as good, as
    analysis does for 10-bit HEVC (D24); otherwise the measurement is written down.
  - Done (step 3, D65): the five extensions, each measured (`cinecut-engine/tests/kinds.rs`; DV and
    CAF sought with `-ss`; WMA within a millisecond, as ASF times it), on FFmpeg 6.1.1, 8.0.1 and
    9.1. Proxies of H.264 and HEVC decoded with VideoToolbox:
    1.9 to 3.7x faster for 4K on an M2 Pro (1.1x for 1080p H.264), the same bytes.
- [x] **P14.1 Progress and a stable contract.** Why: applications are built on this engine.
  They cannot show how far an export is (nothing reports progress today) and no document says which
  parts of the interface will not change.
  - Progress. `cinecut-media` reads FFmpeg's `-progress` (a pipe, not stderr text) in the runs of a
    render; the engine turns it into one number for the whole call (frames of all parts done /
    planned frames of picture, painted, joined and sound runs weighted by measured cost, never going
    back, 1.0 only when the output is verified) with the name of the stage. Interfaces: a callback
    in the engine's API (`Send + Sync`, cheap when absent); MCP `notifications/progress` for a
    request with `_meta.progressToken`, in both protocol eras as each defines it (read the
    specification; at most a few a second); CLI: a line on stderr when it is a terminal, nothing
    otherwise. The same for analysis, transcription, proxies. Cancelling stays as it is. Arguments
    of FFmpeg change for everyone: part keys must not (leave `-progress` out of `PartCache::key`).
  - Contract. `docs/API.md`: what is stable (project files, MCP tools with their arguments and
    `structuredContent` fields, exit codes of the CLI, diagnostics' codes, the engine's public types
    an embedder uses) and what is not (text of replies, cache layout, crates below the engine); how
    a change is announced (versions of the project format, a changelog section). A JSON Schema of
    the project file (`docs/schema/project.schema.json`, all three versions) checked by a test
    against every example, against projects the tests write, and against broken ones. Tests that
    fail when a stable field disappears (a recorded list of tools, arguments, reply fields and
    diagnostic codes).
  - Accept: a client of MCP over stdio sees monotonic progress of an export in parts, of one with
    painted pictures and of a cancelled one; exports are byte-identical with and without a listener;
    overhead under 1 %.
  - Done (progress, D64): `Progress` carried by the cancel token; `-progress pipe:1` only with a
    listener (arguments and part keys unchanged without one); the steps of a render weighted in
    `render::cost`; MCP notifications in both eras, the CLI line; proxies, analysis, transcription.
    Within 0.04 to 0.08 of the time passed on three films; FFmpeg +0.4 % CPU.
  - Done (contract, D68, for 0.10.0): `docs/API.md`, `CHANGELOG.md` (0.7.0 on, 0.10.0 "Breaking");
    `docs/schema/project.schema.json` for versions 1 to 5, checked by a checker in the tests
    (`cinecut-model/tests/schema.rs`: a project with every field and variant written out, the files
    of the tests and of PROJECT_FORMAT.md, the version gates against `format_version()`, broken
    files; the project of the MCP session below); `docs/schema/contract.txt` checked by
    `cinecut-mcp/tests/contract.rs` (tools, arguments, `structuredContent` of a session with every
    query, mode, target and kind), `cinecut-model/tests/codes.rs` (`validate::CODES`) and the CLI's
    unit tests. Changed before promising: lint data `{diagnostics}`, seconds in every reply but the
    asset object, the analysis's own shape, `reused` an object, errors stopped by lint carry
    their diagnostics, `probe`/`scan` data `{assets}`. The engine's Rust types are not promised.
- [x] **P14.1b Following an object.** The first item after 0.8.0. Why: hiding a face or a number plate, a
  label that stays at a person, keeping a subject in the frame of a vertical film. Today the agent
  watches frames and writes keys by hand, which is slow and drifts between them.
  - The agent sees a frame and gives a box: where the object is and at what time. The engine follows it
    from there in both directions, through the source or a range, and gives place and size for every
    frame with how sure it is. No model is needed for that, and none is pretended: Cinecut does not say
    what the object is. Where it is lost (covered, out of the frame, a cut) the track says so and ends
    or waits; it never invents a place. A second box at another time corrects it.
  - Pure code in `cinecut-perception` (candidates to measure: normalized correlation over a pyramid,
    optical flow of points with a robust fit, correlation filters), frames decoded small in one pass,
    kept in the cache by fingerprint, box, time and version; the same numbers on every platform.
  - Used wherever a value over time is: in effects for `transform(pos, scale)`, `mask`, `blur`,
    `pixelate` and in drawings, and to move the crop of a clip. Smoothing for the crop, none for a
    mask. In source time, so that trims, speed, freezes and splits keep it on the object. `watch` draws
    the box on frames so that the agent can check it.
  - Accept: synthetic films whose place is known (moving, growing, turning, blurred by motion, noise,
    light that changes, covered for half a second): within a few percent of the object's size, and lost
    where it is lost; real footage against boxes set by hand; minutes of 4K in reasonable time
    (measured); a blurred face covered in every frame of the test film or reported as lost.
  - Left for a decision of its own: finding faces or people without a box, which needs a named, optional
    model, as speech has whisper.cpp.
  - Done (D67): `face = follow(src, box=, at=, from=, to=)`, read in effects as `obj.x .y .w .h
    .seen`, `smooth(d)`; correlation for the place and a flow of points for the size; the places
    kept in the project (format 5); `FOLLOW_LOST`, `FOLLOW_CHECK`, `BAD_FOLLOW`; `watch
    target=<follow>`; the ranges as data in eval and `inspect q=effects`. Different from the item:
    how sure a place is is not given (it is no probability), the frames where it falls are named
    to check instead; a lost object is taken back only where one place is clearly the best, never
    waited for. Not in drawings, and the clip's own crop does not move (an effect with `transform`
    makes the vertical film). Within 0.4 % of the object's size at p95 on 18 of 21 synthetic films
    (3.5 % at most, a turn), 7 to 9 % on real footage; a minute of 4K at 60 fps 16 to 37 s on a
    busy machine. A wrong place can pass as followed (one frame of a real clip): the documents say
    to watch a hidden face through. Two boxes that lead to different places are named in the
    reply, lint and `watch`; a project file is not trusted (places and follows out of range are
    refused on open, `smooth` costs time in proportion to the frames).
- [x] **P14.2 Colour wheels and curves.** Done (D69): `lift`, `gamma`, `gain` (exactly an ASC CDL),
  `curve`, `curve_r/_g/_b` (Fritsch-Carlson monotone cubic, ends implied); every look baked in stages
  (a 65,536-point table per channel, a 2³ cube for saturation, the LUT on its own grid, each left out
  where it changes nothing), within 1 level of the arithmetic in FFmpeg, the painter and layers, older
  grades and LUTs included (they were up to 3 levels off, more for strong ones); `RENDER_VERSION` 9,
  `cinecut_effects::LOOKS_VERSION` 2; format version 6 only for projects with wheels or curves. Not
  done here: exchanging grades as CDL (ROADMAP; done in 0.11.0, D73).
  - `grade()` gains `lift`, `gamma`, `gain` (one number or `(r, g, b)`; ASC CDL is the alternative:
    choose one, say why) and `curve` (points `[(x, y), ...]` of the BT.709 values, monotone cubic so
    that it never overshoots; `curve_r`, `curve_g`, `curve_b` likewise). On clips, overlays, the
    whole frame and in effects, where they may change over time (this is how grades are keyed today:
    ROADMAP's "keyframed grades" is done by effects; say so there).
  - The 33-point table of `bake`: measure its error against the exact arithmetic for steep curves;
    raise the size or bake one-dimensional curves apart if a pixel can be more than one 8-bit level
    off. Neutral values leave the table and the arguments of existing films unchanged. (Changed in
    the work: every look is baked exactly, so films with a grade or a LUT get new look filters and
    colours within 1 level; films without one keep their arguments.)
  - OTIO/FCPXML metadata, `Look::key`, `split`, lint `BAD_GRADE`, project format (version rises only
    for projects that use them).
- [x] **P14.3 Downbeats.** Done (D71): metre 3 or 4 and the downbeats from the beats, by low-band
  onsets, bass level and change of spectrum per bar; gates that give none when unclear; `confidence`
  in `inspect q=asset` (text and `audio_analysis.bars`); `bar(x, n)`; analysis version 4, version 3
  still read (beats, levels, loudness unchanged; `bar()` asks for `analyze=true`). Synthetic 4/4 at
  70 to 164 BPM with the snare louder than the kick and pick-ups, 3/4 at 84 to 150; at 180 BPM the
  tracker (D33) finds the beats at 90 and then there are no bars (tested, not fixed). Cost 1 % of the
  analysis. Real music not measured.
  - From the beats already found (D33): the metre (3 or 4 beats) and the phase of the bar, from
    low-band onsets, level and change of spectrum per beat; none when unclear, never invented, with
    how sure it is. `bar(x, n)` beside `beat(x, n)`, listed by `inspect q=asset`. Analysis version
    rises.
  - Accept: synthetic patterns in 4/4 and 3/4, pick-up bars, tempo 70 to 180, accents on 2 and 4
    (the usual trap: snare louder than the kick), noise and speech give none. Without licensed music
    the result on real music is not measured: say so.
- [x] **P14.4 Finals that reuse parts.** Done (D74): finals are rendered in the content-defined parts
  of previews and keep them in `<cache>/finals` (own limit 4 GiB; painted pictures not kept); keys
  gain `RENDER_VERSION` and the FFmpeg build (libraries, libx264, cores), every kept file a sum that
  is checked before use. Bytes the same from the cache or not (`part_cache.rs`); against one piece
  on 36 s of 4K: 0.2 % smaller, PSNR 0.01 dB lower; after a one-clip edit 135 s of CPU instead of
  211 (72 s of 4K: 88 s instead of about 420); a 10 min film extrapolated, not rendered.
  - A final export after a small edit renders everything again. Previews already reuse
    content-defined parts (`PartCache`). Measure on the demo film and on a 10 min film of 4K
    footage: time of a final from scratch, of one after a one-clip edit now, and with cached parts;
    size of the parts. Then either let finals use the cache (own limit, never the reason for a wrong
    frame: keys cover arguments, input files and FFmpeg; the joined file verified as now) or write
    down why not.
  - Accept: bytes of a final are the same whether its parts came from the cache or not.
- [x] **P14.5 Profiling and the decisions left open.** Done (D75): `benchmarks/profile.py`, the table
  in docs/VERIFICATION.md; Cinecut's own CPU is under 0.1 s in every call. Fixed: detection of the
  FFmpeg build side by side (0.20 s to 0.06 s per command of the CLI), the footage a script loads
  probed side by side before it runs (500 sources 25.7 s to 7.1 s). Native bindings (a start of
  about 50 ms per run) and SQLite (500 sources listed and searched in 0.06 s) not worth it: closed.
  - Where time goes in the usual calls (load, first watch, sheet, preview, final) on 1080p and 4K: a
    table in docs/VERIFICATION.md, made by a script in `benchmarks/`. Fix what is cheap. Decide with
    the numbers: native FFmpeg bindings (process start against decode time) and SQLite (time to list
    and search the caches of 1,000 sources); if not worth it, close both roadmap lines with the
    measurement.
- [x] **P14.6 Small things found by the check of the documents.**
  - [x] MCP tools ignore arguments they do not know (`watch {"target":"a","sampling":"shots"}` answers
    as if it were not there). An agent that mistypes an argument gets a wrong answer without a word:
    refuse, or say in the reply which argument was ignored and which exist. All five tools; clients
    that add keys of their own (`_meta` is outside `arguments`) checked first. Done (D68): refused
    with the nearest name when close, wrong types too, `null` is not given; the CLI refuses options
    a command does not use.
  - [x] INFO LETTERBOX says "with black bars" also when an effect on the clip fills the frame. Done:
    with effects, a transform or zoom keys it says "unless its effects or zoom fill the frame".
  - [x] Frames read for `watch` were 1 to 3 levels of 255 too dark on every FFmpeg version (films are
    exact). Done: `decode.rs` converts with `accurate_rnd+full_chroma_int`; measured on known colours,
    off by up to 8 levels before, by rounding only now, for some 10 to 40 % more CPU of the decode. New keys of kept frames.
- [x] **P14.7 FFmpeg's threads and the turn of 4K footage.** Done (D77): proxies, analysis and
  follows decode with half the cores, at least six threads; renders and the turn stay. Found while following objects (D67).
  It concerns every decode of 4K footage (proxies, analysis, renders, follows), so it is an item of
  its own.
  - Memory. FFmpeg decoding a minute of 4K at 60 fps for a follow (read at 640 px) took about
    880 MB at its automatic number of threads. With `-threads 4` it was as fast at about 495 MB;
    with `-threads 1`, 360 MB but slower. Measure each kind of decode (proxy,
    analysis, a part of a render, a follow) with automatic threads, 4 and the number of performance
    cores, at the machine's usual load, and choose the fewest that keep the speed. The frames must
    stay the same bytes: check it rather than assume it.
  - CPU of the turn. Footage a phone holds upright is turned by FFmpeg's autorotate before anything
    else, on the whole 4K frame. On 4K footage tagged as turned, read to 640 px, FFmpeg used 48 s of
    CPU, against 25 s with `-noautorotate` and the turn after the scale, in the same real time. But
    turning after the scale is not the same picture. On a clip tagged as turned, 25 % of the pixels of the grey frames
    came out different, by up to 7 levels (mean 0.27): the scaler filters the rows and the columns
    in separate passes, each with its own rounding, so they no longer meet the same pixels in the
    same order. Frames turned after the scale would differ from those `watch`, proxies and renders
    show. Decide with real footage: keep the turn first (as now), or turn after the scale everywhere
    at once (a new key of kept frames, proxies made again, the goldens of renders checked).
  - Accept: memory, CPU and time before and after on the same footage, at 640 px and at the
    proxy's 720p; no frame changes where no change is intended.
- [x] **P14.8 `transform` on V1.** Why: a punch-in, a slow push or a reframe of a clip on the main track
  needed an effect; an application's "scale" slider should work on any clip. Done (D70):
  `transform(scale=, pos=, crop=, opacity=)` on V1 as on V2 over black, static by FFmpeg from the source
  at no cost, keyed by the painter without rounding to pixels; `fill=true` covers the frame on every
  track; `OFF_FRAME`, `UPSCALED`, `LETTERBOX` by sides; format version 6 only for projects that use it.
  Found on the way: BT.601 footage was 1 to 2 levels too dark in films. Keyed footage on V2..V9: P14.10.
- [x] **P14.9 Numbers to judge colour by.** Done (D72) as `watch mode=colour` instead of an `inspect`
  query: watch's targets, picks and decoding, numbers and no images; the reply names the picture
  measured (the source before grades, the preview render of the film with them, a painted clip). 16
  o200k tokens of schema (1,488 of 1,490) after shortening other descriptions. Proposed in P14.2. `watch` shows exact frames, but a
  model reads small casts poorly from a picture: matching two cameras or "cooler shadows" wants
  numbers. `inspect q=colour target= times=` would give for each frame the mean R, G, B of the darkest
  tenth, the middle and the brightest tenth of luma, and the share clipped at either end, from the
  frames `watch` decodes anyway. Cost: about 20 o200k tokens of schema, of the 18 left (1,472 of 1,490):
  make room first or raise the budget with the owner. No text may suggest grading.
- [x] **P14.10 Exact moves of footage on V2..V9.** Done (D76), for drawings too. Agreed by the owner on 2 January 2027, the first item
  after 0.10.0. A clip of footage with keys on scale or position is rounded to even pixels on every
  frame there; on V1 and for photos it is placed exactly (D70). Use the painter's way (`Paint::placed`,
  with alpha) for it. Existing films with such moves change slightly and take longer where it moves:
  raise `RENDER_VERSION`, say so in the changelog. Accept: marks within 0.05 px of a smooth move; the same
  picture as on V1; ranges and parts give the whole's frames; clips without such keys keep their arguments.

### P15 — After the plan (opened 2027-01-02)

- [x] **P15.1 Flicker of artificial light.** Done (D79). Asked for by the owner: much footage pulses or has
  rolling bands from lamps on mains power. `c | deflicker()`; nothing suggests it. Accepted on made footage
  (the owner gives none): what is left is at least 6 to 8 times smaller in every test and 10 to 20 times as
  measured, at the usual rates, for bands either way and whole frames; still and moving scenes, strobes and
  lamps switched on unchanged; ranges, parts and proxies as the whole; FFmpeg 6.1 and 9.1.
  Left out: bands slower than 1.5 Hz, screens, conformed slow motion.
- [x] **P15.2 What agents are told.** Done. Agents given only the texts an MCP client or a reader of SKILL.md
  gets were asked 25 things a client may want: nothing wrong, but 5 to 6 answers were "the texts do not say"
  (all things Cinecut cannot do), and `deflicker` was found by luck. Now one topic says what it cannot do, one
  what an export holds, every function's name and plain words find a topic, and SKILL.md lists every function.
  Asked again (new agents, 30 questions): every one answered, with SKILL.md and without it.

---

## 3. Definition of done (every item)

1. Code in the right crate; no new `unsafe`; no unwraps outside tests.
2. Unit tests + FFmpeg-backed integration test that inspects real output where media is involved.
3. `cargo fmt --check`, `cargo clippy -D warnings`, `CINECUT_REQUIRE_FFMPEG=1 cargo test --workspace`
   pass locally and in `scripts/ci_linux.sh`; GitHub CI green on Linux and macOS.
4. Docs updated: `docs/LANGUAGE.md` / `docs/MCP.md` / `docs/PERCEPTION.md` as relevant, `SPEC` or
   topics, `ROADMAP.md` status, `docs/STATUS.md` snapshot, this file's checkbox.
5. MCP schema size re-measured if tool descriptions changed (docs/MCP.md, docs/VERIFICATION.md).
