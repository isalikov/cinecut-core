# Changelog

What changes from release to release, for people and applications that use Cinecut Core. [docs/API.md](docs/API.md) says what is stable and what counts as breaking.

## 0.12.1 — what agents are told

### Changed

- What an agent reads says what the program does and does not do: help topics `export` and `limits`, topics found by the name of any function and by plain words (`zoom`, `crop`, `captions`, …), an overview of all functions in SKILL.md, the limits in one place. Topics `watch`, `editing`, `lint` and `follow` gained what only the files of the repository had (proxies, `project()`, undo after a restart, `min_clip`, a label beside someone).
- `cinecut-core --help` names the mode `colour` of `watch`.

## 0.12.0 — flicker of artificial light

### New

- `c | deflicker()` takes the flicker of artificial light out of footage: lamps on mains power make the picture pulse or bands roll through it. It is measured once in the whole source and undone on every frame, for each part of the frame and each colour, before grades and effects, in previews and finals, on V1 and V2..V9. Footage without it comes out as before, and changes of light that are no such flicker are kept. `inspect q=lint` says what was found after a render (`DEFLICKERED`, `NO_FLICKER`). Limits are in [LANGUAGE.md](docs/LANGUAGE.md); it was tested on made footage only (D79).

### Changed

- Projects that use `deflicker()` are written as format version 7, which 0.11 refuses; others keep their version and bytes.
- `deflicker` became a function of the pipe. Scripts that use it as a name of their own run as before.

## 0.11.1 — graded drawings with FFmpeg 6.1

### Fixed

- With FFmpeg 6.1 a drawing (`draw()`) without effects on the main track came out in wrong colours when it had a grade or a LUT: the grade was mostly undone. FFmpeg 8.0 and 9.1 showed the right colours; releases between were not tried. Older versions of Cinecut Core have it too. Exports made before are told `stale` (D78).

## 0.11.0 — finals that reuse parts, bars, exact moves

### New

- Bars: the audio analysis reads the metre (3 or 4 beats a bar) and the downbeats of music, with how sure it is, and gives none when they are not clear. `bar(bed, 2)` is the time of the second downbeat, in the source or on the timeline, like `beat()`. `inspect q=asset` lists them; its data gains `audio_analysis` once the sound is analyzed (`duration`, `peak_db`, `lufs`, `silence`, `tempo`, `beats`, and `bars`: `{"metre", "first_beat", "confidence", "downbeats"}` or `null`) (D71).
- `watch mode=colour`: for each frame watch would show, the mean R, G, B of the darkest tenth, the middle tenth and the brightest tenth by luma, and the share of pixels at 0 and at 255 per channel, as numbers (`frames[].colour`, `measured` says which picture: the source before any grade, or the film with every grade) (D72).
- EDL and OTIO exports carry a clip's grade when it is exactly an ASC CDL (contrast, lift, gamma, gain, saturation): `*ASC_SOP` and `*ASC_SAT` lines, OTIO `metadata.cdl`. A grade with exposure, white balance, curves or a LUT is not a CDL: the EDL names what it has in a `* CINECUT GRADE` comment and no CDL is written; OTIO keeps it in `metadata.cinecut` as before (D73).
- Finals reuse the parts an edit did not touch, as previews do: a final is rendered in content-defined parts kept in `<cache>/finals` (a limit of its own, 4 GiB), so an export after a small edit renders only the parts around it (a 72 s 4K film: 88 s of CPU instead of about 420), and an unchanged one is joined from the cache (under a second). The final has the same bytes whether its parts came from the cache or not. `reused` in the reply of a final counts them (D74).
- `benchmarks/profile.py`: where the time of load, watch, sheets, previews and finals goes, by the FFmpeg runs of each call, on 1080p and 4K (D75).

### Changed

- Audio analyses made before 0.11.0 are still used for beats, levels and lint; `bar()` on such an asset asks for `inspect q=asset analyze=true`, which makes the analysis again with bars (its beats come out the same).
- `bar` became a function. Scripts that use `bar` as a name of their own (a clip, a value, an effect) run as before; where an effect is called `bar`, `bar(...)` calls the effect.
- EDL and OTIO of films with grades gain the lines above; films without grades export the same documents.
- Clips on V2..V9 with keys on `scale` or `pos` are placed exactly on every frame, as on V1; they were rounded to even pixels, so slow moves went in steps. Films with such moves change slightly and take longer there (about 60 ms of CPU per 1080p frame); every export made before is told `stale` (D76).
- Analysis, proxies and `follow()` decode footage with fewer threads: 20 to 30 % less memory with 4K on ten cores, about 6 % slower, the same frames (D77).
- A final of more than one part differs slightly from the same final in one piece: each part starts on a key frame (at a hard cut, where x264 mostly puts one anyway). Measured on 36 s of 4K: 0.2 % smaller, PSNR 0.01 dB lower. A film of one part keeps its bytes. Progress of a final names its steps by part, as that of a preview does (`picture (part 2 of 3)`).
- Kept parts are keyed also by the renderer's version and the FFmpeg build (its libraries, libx264, the cores), and checked against a sum before they are used; a damaged file is rendered again. Preview parts kept by 0.10.0 are therefore rendered again once.
- Every command of the CLI starts about 0.14 s sooner: it learns what the FFmpeg build can do with four runs side by side instead of one after another.
- The footage a script loads is probed side by side before the script runs (500 new sources: 7 s instead of 26 s).

### Fixed

- 0.10.0: a drawing (`draw()`) on the main track with keys on `scale` or `pos` stood still or moved in jumps, and lost its `crop`.

## 0.10.0 — zoom, colour wheels and curves, a stable interface

### Breaking

Replies now follow two rules: data is always an object, and times are seconds (except the asset object, which is as the project file holds it, in flicks).

- `inspect q=lint`: the data was a list of diagnostics, which MCP did not send as `structuredContent`, each `range` in flicks. Now `{"diagnostics": [{"severity", "code", "object", "range", "message"}]}`, `range` `[from, to]` in seconds or `null`.
- `export`: `expected_duration` and `duration` were integer flicks, now seconds. `reused` was `[pictures, sounds]`, now `{"pictures": N, "sounds": N}`.
- `inspect q=asset analyze=true`: `video_analysis` was the analysis as the cache keeps it (with `version`, times in flicks). Now `{"frames", "duration", "shots": [{"n", "start", "end", "rep", "motion", "luma", "sharpness"}], "black": [[from, to]], "frozen": [[from, to]], "gradual": [{"kind", "start", "end"}]}`, times in seconds, no `version`.
- `inspect q=asset` of a drawn asset: was `{"asset": {"id", "duration" (flicks), "drawing"}}`, now `{"asset": ...}` with the whole asset object as for other assets (its drawing's text shortened as before).
- `inspect q=timeline`: `follows` and `dur_follows` of overlays, audio items and titles were the anchor as the file holds it (`offset` in flicks, `end` left out when false). Now `{"clip", "end": true|false, "offset": seconds}`.
- MCP: an argument a tool does not know, or one of the wrong type, was ignored; now the call is refused (`isError`) and nothing runs, naming the argument, the nearest known one when it is close, and those the tool takes (D68). `null` counts as not given for every argument (`"verify": null` was an error, `"id": null` was not).
- CLI: an option the command does not use (`lint edit.cinecut --fps 30`) and arguments beyond those it reads were ignored; now they exit with 2, naming the nearest option. `--limit` and `--offset` that are not numbers were ignored, now they exit with 2. `lint --verify` exits with 2 (it was ignored).
- CLI `--json`: the data of `probe` and `scan` was a list, now `{"assets": [...]}`.

### New

- [docs/API.md](docs/API.md): what is stable, the units, how a change is announced. [docs/schema/project.schema.json](docs/schema/project.schema.json): the project file in JSON Schema 2020-12, every format version. [docs/schema/contract.txt](docs/schema/contract.txt): the tools, arguments, reply fields, diagnostic codes, commands and exit codes, checked by tests.
- When lint stops a call (`eval` in strict mode, `export`, `watch target=timeline`), the error carries `structuredContent.diagnostics`. The CLI decides exit code 3 from them, no longer from the text.
- Colour wheels and curves: `grade(lift=, gamma=, gain=)`, each one number or `(r, g, b)` (lift is where black goes, gain where white goes, gamma bends the middle; together exactly an ASC CDL), and `grade(curve=[(x, y), ...])`, `curve_r`, `curve_g`, `curve_b` (monotone cubics through up to 16 points, `(0, 0)` and `(1, 1)` implied). On clips, overlays, the whole frame and in effects, where they may change on every frame. Renders apply them within 1 level of 255 of their arithmetic, steep curves and strong gammas included (D69). A project that uses them is written as format version 6; OTIO keeps them in `metadata.cinecut.look`.
- Clips on the main track take `transform()`: `c | transform(scale=1.3, pos=(0.5, 0.45))` is a punch-in, `c | transform(scale=[(0s, 1), (4s, 1.2)], ease="ease")` a slow push, `crop` and `opacity` work as on V2..V9, over black. Before, only an effect could do this. Moves with keys are placed exactly, so they have no steps, and a zoom takes its detail from the source (4K footage in a 1080p film stays sharp up to scale 2) (D70). Such a project is written as format version 6.
- `transform(fill=true)`, on every track: the picture covers the frame instead of being fitted with bars, whatever its shape; `pos` picks the part, `scale` counts from there.
- Lint: `OFF_FRAME` (warning: a V1 clip's transform leaves none of its picture in the frame), `UPSCALED` (info: it shows a pixel of the source over more than 1.5 pixels of the frame); `LETTERBOX` names the sides where black shows.

### Changed

- Grades and LUTs are exact: exposure, contrast, saturation, temperature, tint and LUTs are now applied within 1 level of 255 of their arithmetic, in FFmpeg and in pictures Cinecut draws. Renders baked each look into one cube of 33³ points, which was up to about 3 levels of 255 off for ordinary grades (exposure 0.3, contrast 1.1, saturation 1.2, temperature 0.2: 3.2 at most, 6 % of colours more than one level off), 5 for contrast 3, 7 for saturation 4, 29 for contrast 4 with saturation 4, about 2.5 for a grade followed by a LUT and 1.2 for a 65-point LUT alone (D69). A film with a grade or a LUT exported again has slightly different colours. Every export made before is told `stale` (made before a fix of the renderer), and previews are made again once. Films without a grade or a LUT keep their FFmpeg arguments and pixels.

### Fixed

- A clip's grade and LUT change its picture only: on the main track they coloured the black bars beside it, and the black where a photo or a drawing is transparent, too (a lifted black made the bars grey). The whole frame's look still applies to all of it.
- Frames `watch` shows have the exact colours of their source: they were up to 3 levels of 255 too dark in greys and up to 8 off in colours.
- Footage in BT.601 (most SD video) was 1 to 2 levels of 255 too dark in exported films when it was scaled to the frame: FFmpeg's scaler rounds the conversion to BT.709 down unless told to be accurate. BT.709 and full-range footage was exact and is unchanged.
- The info `LETTERBOX` said "with black bars" also where an effect or a zoom on the clip may fill the frame; there it now says so.

## 0.9.1 — a fix for watching single clips

- Fixed: `watch` of a single clip with effects failed with `BAD_FOLLOW` when the project followed something in another file.
- Intel Macs are not supported any more: no program for them in releases, and the installer says so.

## 0.9.0 — following a face or a thing through footage

- New: `face = follow(talk, box=(...), at=12.3s, from=10s, to=20s)` finds what the box holds in the frames around it; effects read where it is (`obj.x`, `.y`, `.w`, `.h`, `obj.seen`), so a face stays hidden, a label stays beside someone, a vertical film keeps them in the middle (`face | smooth(1s)`). Works on trimmed, sped, frozen and overlay clips, in transitions and on footage of a variable frame rate.
- New: more boxes where it goes wrong (`follow(face, box=..., at=...)`); the reply names two boxes that lead to different places. `watch target="face"` draws the places; `FOLLOW_LOST` and `FOLLOW_CHECK` say where it was lost or looks different.
- It does not find faces by itself, and a box does not turn with the object. A wrong place can pass as followed: watch a hidden face through before a film is given away.
- Fixed: a project written by a newer version is refused by its version number, whatever it holds.
- Projects with a follow are written in format 5, which older versions refuse; others stay readable by 0.8.0.

## 0.8.0 — photos are clips, and progress for applications

- New: pictures are clips (PNG, JPEG, HEIC/HEIF, AVIF, WebP, TIFF): any length, upright as the camera held them, colour profiles converted; on the main track, overlays, transitions, effects, `watch`, analysis and the interchange exports. `image()` in drawings takes the same files.
- New: progress of exports, previews, proxies, analysis and transcription, one rising number with the stage: MCP `notifications/progress` for a request with a progress token, a line on a terminal for the CLI.
- New: `.dv`, `.qt`, `.caf`, `.oga`, `.wma`; on a Mac, proxies of 4K H.264 and HEVC 2 to 4 times faster, the same bytes.
- For applications: the server ends with its client, and FFmpeg, whisper.cpp and temporary files with it (on Windows a killed server leaves its FFmpeg running). A client that reads answers after closing stdin must accept spaces before a line of JSON.
- Fixed: films with clips of one frame in a row were refused or could shift frames; a turned JPEG or a picture with a profile other than sRGB was drawn wrongly by `image()`; a slow computer no longer stops the painting of an effect still at work; the installer fetches the skill of its version.
- Exports made before are `stale`; only films with one-frame clips differ. Projects with a picture are written in format 4, which older versions refuse.

## 0.7.0 — speed ramps, split screens, and sound that stays with its picture

- Renamed to Cinecut Core: the program, the MCP server and the skill are `cinecut-core` (the installer moves an old install). Project files, settings and caches keep their names; scripts and permission rules that name `cinecut` or `mcp__cinecut__*` need the new one.
- New: speed ramps and freeze frames (`speed(keys=...)`, `freeze(at=, dur=)`) with the sound stretched along; effects that move, mask, blur, blend (13 modes) and add grain over time, show other clips (split screen, picture in picture) or are transitions.
- New for agents: `end()`, `min`/`max` of times; every reply says whether the export on disk is of the current state (`stale` after a fix of the renderer); errors name their place; checked SKILL.md and help topics.
- Faster: long clips under effects decoded once per render; footage at another frame rate starts near its frames. Previews are kept under 2 GiB.
- Fixed (export again if a film uses it): sound early in footage whose sound and picture start apart, and in some Matroska/WebM clips; the first 20 to 45 ms of AAC and MP3 music; clips from MPEG-TS, AVCHD, MPEG-PS and Ogg that started late or with sound out of place; neighbouring frames in AVI, MXF and similar footage; overlays stuck at their first size; fades restarting in ranges and parts; `shot(n)` early when the clock does not start at 0; flashes at cuts at 59.94 fps; with FFmpeg 6 to 8, clips after the end of the source's sound; with FFmpeg 9.1, slow proxies of single-microphone footage.
- Projects with speed keys, freezes, clips shown by effects or drawn transitions are written in format 3, which older versions refuse. HDR footage is converted to SDR; there is no HDR output.
