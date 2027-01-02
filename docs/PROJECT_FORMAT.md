# Project format and time semantics

## File

A project is one UTF-8 JSON file (`.cinecut`), written atomically. It references media by absolute canonical path and content fingerprint; media is never copied or modified. Every field of every version is described by the JSON Schema [schema/project.schema.json](schema/project.schema.json) (2020-12), which allows only what this release writes; [API.md](API.md#project-files) says which release reads which version.

```json
{
  "format": "cinecut-project",
  "version": 1,
  "name": "Demo",
  "settings": { "fps": { "num": 30, "den": 1 }, "width": 1280, "height": 720, "sample_rate": 48000,
                "lint": { "min_clip": 352800000, "ignore": [] } },
  "assets": { "alpha": { "id": "alpha", "path": "/abs/media/alpha.mp4", "fingerprint": "e3b0c442…-1b9a3c1",
                         "media": { "container": "mov,mp4,m4a,3gp,3g2,mj2", "duration": 14112000000, "start": 0, "...": "..." } } },
  "clips": { "open": { "id": "open", "asset": "alpha", "src_in": 2540160000, "src_out": 5362560000,
                       "gain_db": 0.0, "mute": false, "fade_in": 352800000, "fade_out": 0 } },
  "timeline": { "tracks": [ { "id": "V1", "kind": "video", "items": [ { "type": "clip", "clip": "open" }, { "type": "gap", "duration": 705600000 } ] },
                            { "id": "A2", "kind": "audio", "items": [ { "type": "placed", "clip": "bed", "at": 1411200000 } ] } ] },
  "annotations": { "n3": { "id": "n3", "asset": "alpha", "start": 2540160000, "end": 5362560000, "text": "...", "tags": ["hero"],
                           "confidence": null, "method": "agent", "model": null, "evidence": [2587200000] } },
  "values": { "t0": { "type": "time", "value": 8749440000 } },
  "counters": { "clip": 0, "asset": 0, "annotation": 8 },
  "saved_rev": 12
}
```

`settings.loudness` (LUFS) appears only when a loudness target is set. `titles` (`{ "id", "text", "dur", "pos": "center"|"top"|"bottom"|{"at":{"x","y"}}, "size", "color": [r,g,b,a], "bg", "fade_in", "fade_out" }`) and the `T1` track (`kind: "text"`, items `{ "type": "title", "title": "hello", "at": … }`) appear only when there are titles. `markers` (`[{ "at": 8820000000, "label": "drop" }]`, sorted by time) appears only when there are markers. `sequences` (`{ "intro": [ { "type": "clip", "clip": "logo" }, … ] }`) appears only when there are sequences; V1 and sequences use them as `{ "type": "sequence", "sequence": "intro" }`. `subtitles` (`{ "source": {"file": {"path", "offset"}} | {"transcripts": {"assets": []}}, "cues": [{ "start", "end", "text" }], "burn", "size", "pos", "color", "bg" }`) appears only when set. All times are integers in **flicks**. `version` is 1, 2 for a project with drawings or effects ([Version 2](#version-2-drawings-and-effects)), or 3 for a project with speed keys or freezes ([Version 3](#version-3-time-inside-a-clip)), clips shown by effects or transitions drawn by effects ([Two pictures](#version-3-two-pictures)), or 4 for a project with pictures ([Version 4](#version-4-pictures)), or 5 for a project that follows an object ([Version 5](#version-5-following-an-object)), or 6 for a project with a colour wheel or curve in a grade ([Version 6](#version-6-colour-wheels-and-curves)). Readers reject a different `format` and any `version` newer than they support; unknown fields are ignored.

The look of a title or of `subtitles` adds fields beside `size`, `color` and `bg`, each only when it was given: `"style": "clean" | "boxed"`, `"weight": "medium"`, `"font": { "path", "fingerprint", "face": 2, "name": "Avenir Next Medium" }` (`face` omitted when 0), `"outline": 0.03` (0: none), `"outline_color": [r,g,b,a]`, `"shadow": { "blur", "dy", "opacity" }` (opacity 0: none), `"radius"`, `"padding"`, `"line_height"`, `"margin"`. Without them the JSON is the same as in 0.4.1, so content ids and undo histories of older projects stay valid. Older versions of Cinecut ignore these fields and draw the classic look.

Tracks: the first track is always `V1` (`kind: "video"`, magnetic `clip`/`gap` items, plus `{ "type": "transition", "kind": "dissolve", "duration": 352800000 }` between two clips). Overlay video tracks `V2`..`V9` (`kind: "video"`, right after V1 in number order) and audio tracks `A2`..`A9` (`kind: "audio"`, after the video tracks in number order) exist only while they have items; each item is `placed`: a clip shown or played from timeline time `at`. A clip may carry `"speed": { "num": 2, "den": 1 }` (omitted at normal speed) and `"keys": { "volume": [{ "at": 0, "v": -20.0 }, …], "scale": […], "pos": [{ "at": 0, "x": 0.25, "y": 0.5 }, …], "opacity": […] }` (keyframes at clip-local timeline times; omitted when there are none; a list replaces the constant gain or transform value). A key may add `"ease": "ease" | "ease_in" | "ease_out" | "hold"` (the curve to the next key; omitted when linear) and `"span": [0.0, 0.5]` (the part of that ease it follows, left by a split; omitted when whole). `anchors` (omitted when empty) maps positioned items — overlay and audio-track clips by clip id, titles by title id — to the V1 clip they follow: `{ "clip": "c3", "end": true, "offset": 352800000 }` (`end` omitted for the start); their `at` is recomputed after every edit. `"clip": ""` is the whole of V1: with `end`, the end of the film (`end()`). A clip may carry `"level": -21.0` (loudness target in LUFS; omitted when unset). A bed on an audio track may carry `"duck": { "db": -12.0, "fade": 176400000 }` (turned down while V1 is heard; omitted when unset). A clip may carry `"look": { "grade": { "exposure": 0.5, "contrast": 1.0, "saturation": 1.2, "temp": 0.0, "tint": 0.0 }, "lut": { "path": "/abs/look.cube", "fingerprint": "…", "mix": 0.8 } }` (grade and LUT of its picture; omitted when neutral, missing grade values are neutral), and `settings.look` the same for the whole frame. A clip on an overlay track may carry `"transform": { "scale": 0.4, "x": 0.75, "y": 0.25, "opacity": 1.0, "crop": [0.0, 0.0, 0.0, 0.0] }` (omitted when unset; `"fill": true` is added when scale counts from covering the frame, and left out when false); since version 6 a clip on V1 may too. Builds before the A2 track, dissolves or overlays cannot read projects that use them (unknown `audio`/`placed`/`transition` variants, a second video track); projects without them are unchanged.

## Version 2: drawings and effects

A project with at least one effect definition, drawn asset or clip with effects is written as version 2; any other project is written as version 1, byte for byte as 0.5.0 wrote it. The version is worked out again at every write, so a project whose last drawing and definition are gone (`eval replace=true` with a script that has none) is written as version 1 again. This build reads both; a version 1 file keeps its bytes and its content id.

Cinecut 0.5.0 refuses a version 2 file instead of rendering it without its drawings and effects, and leaves it untouched: the CLI prints `project format version 2 is newer than this build supports (1)` and exits with status 1, `cinecut-core mcp --project` stops at start with that line on stderr, and `tx action=open` answers `ERR project format version 2 is newer than this build supports (1)`.

The engine wrote this file for the script below, run in `/abs/demo` next to `talk.mp4`, `logo.png`, `Brand.ttf`, `warm.cube` and the drawing files `card.svg` and `badge.svg`, whose texts the file keeps:

```
project(name="Demo", fps=25, size=(1280,720))
talk = load("talk.mp4")
effect tint(color="#1060ff", amount=0.3) {
  picture | lut("warm.cube", mix=0.5)
  fill(color) | opacity(amount)
  draw("badge.svg")
}
effect count(to=100) {
  draw("""<svg viewBox="0 0 {w} {h}"><text x="640" y="400" font-size="96" fill="white">{round(to * p)}</text></svg>""")
}
card = draw("card.svg", dur=2s, title="Day two", logo=image("logo.png"))
cam = talk | trim(1s, 5s) | tint(amount=0.2)
n = count(to=250, dur=1s)
timeline(card, cam, n)
split(cam, at=2s)
```

```json
{
  "format": "cinecut-project", "version": 2, "name": "Demo",
  "settings": {
    "fps": {"num": 25, "den": 1}, "width": 1280, "height": 720, "sample_rate": 48000,
    "lint": {"min_clip": 352800000, "ignore": []}
  },
  "assets": {
    "d1": {
      "id": "d1", "path": "", "fingerprint": "drawing-d3a1bfdd3c9dd5f9",
      "media": {
        "container": "drawing", "duration": 1411200000, "start": 0, "size_bytes": 0,
        "bit_rate": null,
        "video": {
          "codec": "drawing", "width": 1280, "height": 720, "display_width": 1280,
          "display_height": 720, "rotation": 0, "rate": {"num": 25, "den": 1}, "vfr": false,
          "duration": 1411200000, "frames": 50, "pix_fmt": null, "color_space": "bt709",
          "color_transfer": "bt709", "color_primaries": "bt709", "color_range": "tv"
        },
        "audio": null, "audio_streams": 0
      },
      "drawing": {
        "source": {
          "type": "svg",
          "text": "<svg viewBox=\"0 0 {w} {h}\"><rect width=\"{w}\" height=\"{h}\" fill=\"#101820\"/><image href=\"{logo}\" x=\"64\" y=\"64\" width=\"128\" height=\"64\"/><text x=\"64\" y=\"400\" font-size=\"72\" font-family=\"{font(\"Brand.ttf\")}\" fill=\"white\">{title}</text></svg>\n",
          "file": "card.svg",
          "fonts": {
            "Brand.ttf": {
              "path": "/abs/demo/Brand.ttf", "fingerprint": "89b946dc53e594cf-667a0",
              "name": "Inter SemiBold"
            }
          }
        },
        "args": {
          "logo": {
            "type": "image",
            "value": {
              "path": "/abs/demo/logo.png", "fingerprint": "5c50878fe5ef71c4-4a", "width": 3,
              "height": 2
            }
          },
          "title": {"type": "text", "value": "Day two"}
        }
      }
    },
    "d2": {
      "id": "d2", "path": "", "fingerprint": "drawing-4c5b924f99222f7c",
      "media": {
        "container": "drawing", "duration": 705600000, "start": 0, "size_bytes": 0,
        "bit_rate": null,
        "video": {
          "codec": "drawing", "width": 1280, "height": 720, "display_width": 1280,
          "display_height": 720, "rotation": 0, "rate": {"num": 25, "den": 1}, "vfr": false,
          "duration": 705600000, "frames": 25, "pix_fmt": null, "color_space": "bt709",
          "color_transfer": "bt709", "color_primaries": "bt709", "color_range": "tv"
        },
        "audio": null, "audio_streams": 0
      },
      "drawing": {
        "source": {"type": "effect", "name": "count"},
        "args": {"to": {"type": "number", "value": 250.0}}
      }
    },
    "talk": {
      "id": "talk", "path": "/abs/demo/talk.mp4", "fingerprint": "b4aa301d221b6cf8-38c74",
      "media": {
        "container": "mov,mp4,m4a,3gp,3g2,mj2", "duration": 4233600000, "start": 0,
        "size_bytes": 232564, "bit_rate": 310085,
        "video": {
          "codec": "h264", "width": 320, "height": 180, "display_width": 320, "display_height": 180,
          "rotation": 0, "rate": {"num": 25, "den": 1}, "vfr": false, "duration": 4233600000,
          "frames": 150, "pix_fmt": "yuv420p", "color_space": null, "color_transfer": null,
          "color_primaries": null, "color_range": null
        },
        "audio": {
          "codec": "aac", "sample_rate": 44100, "channels": 1, "layout": "mono",
          "duration": 4233600000
        },
        "audio_streams": 1
      }
    }
  },
  "clips": {
    "cam_a": {
      "id": "cam_a", "asset": "talk", "src_in": 705600000, "src_out": 2116800000, "gain_db": 0.0,
      "mute": false, "fade_in": 0, "fade_out": 0,
      "fx": [
        {
          "effect": "tint", "args": {"amount": {"type": "number", "value": 0.2}},
          "part": {"offset": 0, "total": 2822400000}
        }
      ]
    },
    "cam_b": {
      "id": "cam_b", "asset": "talk", "src_in": 2116800000, "src_out": 3528000000, "gain_db": 0.0,
      "mute": false, "fade_in": 0, "fade_out": 0,
      "fx": [
        {
          "effect": "tint", "args": {"amount": {"type": "number", "value": 0.2}},
          "part": {"offset": 1411200000, "total": 2822400000}
        }
      ]
    },
    "card": {
      "id": "card", "asset": "d1", "src_in": 0, "src_out": 1411200000, "gain_db": 0.0,
      "mute": false, "fade_in": 0, "fade_out": 0
    },
    "n": {
      "id": "n", "asset": "d2", "src_in": 0, "src_out": 705600000, "gain_db": 0.0, "mute": false,
      "fade_in": 0, "fade_out": 0
    }
  },
  "timeline": {
    "tracks": [
      {
        "id": "V1", "kind": "video",
        "items": [
          {"type": "clip", "clip": "card"}, {"type": "clip", "clip": "cam_a"},
          {"type": "clip", "clip": "cam_b"}, {"type": "clip", "clip": "n"}
        ]
      }
    ]
  },
  "annotations": {},
  "effects": {
    "count": {
      "source": "effect count(to=100) {\n  draw(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><text x=\"640\" y=\"400\" font-size=\"96\" fill=\"white\">{round(to * p)}</text></svg>\"\"\")\n}"
    },
    "tint": {
      "source": "effect tint(color=\"#1060ff\", amount=0.3) {\n  picture | lut(\"warm.cube\", mix=0.5)\n  fill(color) | opacity(amount)\n  draw(\"badge.svg\")\n}",
      "drawings": {
        "badge.svg": "<svg viewBox=\"0 0 {w} {h}\"><image href=\"{image(\"logo.png\")}\" x=\"{w - 160}\" y=\"32\" width=\"128\" height=\"64\"/></svg>\n"
      },
      "images": {
        "logo.png": {
          "path": "/abs/demo/logo.png", "fingerprint": "5c50878fe5ef71c4-4a", "width": 3,
          "height": 2
        }
      },
      "luts": {"warm.cube": {"path": "/abs/demo/warm.cube", "fingerprint": "477ab608d012a546-6e"}}
    }
  },
  "values": {}, "counters": {"clip": 0, "asset": 0, "annotation": 0, "drawing": 2}, "saved_rev": 1
}
```

- **Drawn assets** have `drawing` and no file: `path` is empty, `fingerprint` is `drawing-` and 16 hex digits of an FNV-1a hash of the drawing and its length (so caches tell drawings apart), and `media` is a silent picture of the project's size and rate, BT.709 limited range, as long as `dur=`; it follows the settings when they change. Their ids `d1`, `d2`, … come from `counters.drawing` (omitted while 0). A drawing with the same source, values and length is used again; drawn assets no clip uses are removed at the end of every run, and `replace=true` numbers them from `d1` again. They do not count towards the 500 assets.
- `drawing.source` is either `{"type": "svg", "text", "file", "images", "fonts"}` or `{"type": "effect", "name"}`. An SVG template is stored when the drawing is made, a file's text included, so a later change to the file changes nothing until the statement runs again; `file` is the path as written (omitted for inline SVG), `images` and `fonts` are the files the template names with `{image("…")}` and `{font("…")}`, by the path as written (each omitted when empty). `effect` is an effect without `picture` drawn as a clip. `drawing.args` (omitted when empty) holds the values given, by name.
- `drawing.follows` (omitted when the length is fixed) is an anchor as in `anchors`, kept when `dur=` was `end()`, `end(c)` or `start(c)` plus or minus a time. After every edit a clip that shows the whole drawing (from 0 to its length, at normal speed, without speed keys or freezes) and is not on V1 is moved to a drawn asset of the length the anchor gives then: one with the same drawing and length, or a new `dN`. A file without the field reads and hashes as before; a build that does not know it keeps the lengths the file has, which are the ones this build rendered.
- **Values** are `{"type", "value"}`: `number` (a JSON number), `text`, `bool`, `time` (flicks), `list` (of values), `image` (`{path, fingerprint, width, height}`) and `font` (`{path, fingerprint, face, name}`, `face` omitted when 0, as in a title's font).
- **`effects`** (omitted when there are none) maps names to definitions. `source` is the definition as written; `drawings` holds the texts of the template files it draws or masks with; `images`, `fonts` and `luts` (`{path, fingerprint}`) are the files it and its drawings name. Each is keyed by the path written in the source (relative to the pack for a definition imported from one), a font with ` face=2` or ` face="Medium"` added when a face is named; files are recorded with absolute paths. The texts live in the project, so a changed or lost `.svg` or `.cine` file never changes the film; pictures, fonts and LUTs stay files with fingerprints, and lint reports one that is missing or changed (`MISSING_IMAGE`, `IMAGE_CHANGED`, `MISSING_FONT`, `FONT_CHANGED`, `MISSING_LUT`, `LUT_CHANGED`).
- **`fx`** on a clip (omitted when there are none) lists its effects in the order applied: `effect` (a name in `effects`), `args` (omitted when empty; parameters not given take their defaults) and `part`. `split` gives both halves a `part`, `{"offset", "total"}`: the timeline time of the whole clip before the half and the whole clip's length, so the effect's clock runs on over the cut. An operation that changes the clip's source range, speed, speed keys or freezes (`trim`, `trim_in`, `trim_out`, `speed`, `freeze`, `slip`, `roll`) removes it: the clock starts again at the clip's first frame.
- Limits, checked by validation: 8 effects per clip and 500 definitions (`TOO_MANY_EFFECTS`); 2,000 drawn assets (`TOO_MANY_DRAWINGS`); 256 KiB for a definition, each template text it keeps and a drawing's template, 64 KiB for a text value, 2,000 items in a list and finite numbers (`BAD_EFFECT`, also for an empty definition and a `part` outside its clip). A clip or drawing that names an effect the project does not define is `EFFECT_UNKNOWN`.

## Version 3: time inside a clip

A project with a clip that has speed keys or freezes is written as version 3; without them it is written as version 2 or 1 as before, byte for byte, and the version is worked out again at every write. Cinecut 0.6.0 reads versions 1 and 2 and refuses a version 3 file (`project format version 3 is newer than this build supports (2)`) instead of playing it at the wrong speed.

`hit = game | trim(29s, 34s) | speed(keys=[(30.8s, 1), (31s, 0.25)]) | freeze(at=32s, dur=1.5s) | freeze(dur=0.5s)` is written as (424 frames of motion and 60 held, 484 in all at 30 fps):

```json
"hit": { "id": "hit", "asset": "game", "src_in": 20462400000, "src_out": 23990400000,
  "gain_db": 0.0, "mute": false, "fade_in": 0, "fade_out": 0,
  "speed_keys": [ { "at": 21732480000, "speed": { "num": 1, "den": 1 } },
                  { "at": 21873600000, "speed": { "num": 1, "den": 4 } } ],
  "freezes": [ { "at": 22579200000, "dur": 1058400000 }, { "dur": 352800000 } ] }
```

- `speed_keys` (omitted when there are none): `at` is a **source** time, like `src_in`; `speed` is a ratio whose `den` divides 1000 (steps of 0.001), within 0.1..10. Times increase; at most 64 keys. Keys replace `speed`, which is then absent (1).
- `freezes` (omitted when there are none), in the order given: `at` is a source time, omitted for the clip's last frame; `dur` is timeline time, counted in whole frames (`round(dur · fps)`), within 0..1 h; at most 64. A freeze whose `at` lies outside `[src_in, src_out]` does nothing and is kept.
- `split` gives both halves the keys, and each half the freezes that fall in it (one outside the clip goes by its time). A cut inside a hold gives the first half that freeze with `dur` up to the cut, and the second half, which starts on the held frame, a freeze at its `src_in` (without `at` for a last-frame freeze) with the rest; that `dur` is 0 when the cut falls on the hold's last frame.

### Version 3: two pictures

A project with a clip that an effect shows, or with a transition drawn by an effect, is version 3 too (version 3 was not released before these came); one without them keeps its version and bytes. Cinecut 0.6.0 refuses it as above, instead of rendering it without the second picture.

- A clip given to an effect is a value `{"type": "clip", "value": "cam_take"}` in the use's `args` (or a drawing's `args` for an effect drawn as a clip): the id of a clip in `clips`, kept by name like the clips of tracks, so a change to that clip changes the picture. An `asset | trim(…)` or an asset written in the call is stored as a clip of its own (`clip_1`, …).
- A transition drawn by an effect is the V1 (or sequence) item of a dissolve of its length with `effect`, an effect use like those of `fx` (without `part`): `{ "type": "transition", "kind": "dissolve", "duration": 17640000, "effect": { "effect": "reveal", "args": { "color": {"type": "text", "value": "white"} } } }`. `effect` is written only when set; the overlap, rules and sound are the dissolve's.
- Validation: a clip shown must exist (`UNKNOWN_CLIP`) and have a picture; at most 4 clips per effect, 8 per clip with those its clips show, nested 3 levels deep, and clips cannot show each other (`BAD_EFFECT`, naming the path); a clip drawn by an effect that shows clips plays at normal speed. A shown clip shorter than what shows it is an info (`INPUT_HELD`): its last frame holds.
- `del` of a clip takes off the effect uses that show it (a transition becomes a plain dissolve) and deletes effect clips that show it.

## Version 4: pictures

A project with a picture file among its assets (a photo or a logo: PNG, JPEG, HEIC, HEIF, AVIF, WebP, TIFF) is written as version 4; one without keeps its version and bytes. Cinecut 0.7.0 refuses it (`project format version 4 is newer than this build supports (3)`) instead of failing on a source it cannot read.

- The asset has `picture`: `{ "kind": "png", "width": 200, "height": 200, "alpha": true }`, its upright size (turned as the camera held it), `alpha` written only when it has transparency, `profile` only when its colour profile is not sRGB (it is converted to sRGB when read). Its `media` says what a clip of it is: one silent frame of that size at the project's rate, sRGB, 5 s long (`"duration": 3528000000`).
- A clip of it has any `src_in` and `src_out` (`photo | trim(0s, 40s)` lasts 40 s; untrimmed 5 s); what it shows does not depend on them. It cannot have a speed other than 1, speed keys or freezes (`BAD_SPEED`, `BAD_FREEZE`); `OUT_OF_RANGE` and `NO_AUDIO` do not apply to it.
- Renders read a copy of it prepared once (upright, sRGB, covering 2, 4 or 8 times the frame, the first its clips need: the largest scale over the part the crop leaves, twice that under effects; never above the picture's own size) from the cache; its content fingerprint finds it, so a picture changed on disk is noticed as footage is.

## Version 5: following an object

A project with a follow (`face = follow(...)`, [LANGUAGE.md](LANGUAGE.md#following-a-face-or-a-thing)) is written as version 5; one without keeps its version and bytes. Cinecut 0.8.0 refuses it instead of drawing its effects without the places: as an argument it has no name for (``unknown variant `follow` ``) when an effect takes the follow, by the version otherwise. From 0.9.0 on a file of a newer version is refused by its version whatever it holds.

```json
"follows": {
  "face": {
    "asset": "talk", "fingerprint": "33d2c185395605b7-1d43b",
    "from": 0, "to": 2116800000,
    "boxes": [ { "at": 705600000, "box": [0.16, 0.11, 0.31, 0.2] } ],
    "size": 320, "version": 1,
    "places": "AQNLAIDUug0BAUqA1LoNAQBLlCmgHeBQjjQK…"
  }
}
```

- `follows` (omitted when there are none) is keyed by name. `fingerprint` is the asset's when it was followed: the places belong to that file (`BAD_FOLLOW` when the asset's differs). `from`, `to`: the source range read, half-open. `boxes`: in order of time, each `at` a source time and `box` the centre and size as fractions of the upright picture, at most 64. `size`: the long side of the frames read. `version`: the tracker's (`TRACK_VERSION`). `check` (omitted when empty): source ranges `[from, to]` where the place looks less like the boxes given. `disagree` (omitted when empty): source ranges between two boxes where following on from the box before and back from the box after found different places, so the frames there are lost (one of the two boxes is likely wrong).
- `places`: every frame read, base64 of a packed form (`follow::Places::pack`): a layout byte (1); flags (1: the first frame read is the source's first; 2: the time of the frame after the last read follows); the number of frames and the first one's time; the unit of the steps between frames and the steps as runs of equal ones; the step to the next frame; the states as runs (0 followed, 1 lost, 2 outside); then the place of each followed frame, x, y, w, h in 1/16384 of the picture, the first of a run whole and the next as differences. Integers are LEB128 varints, signed ones zigzag first. Anything inconsistent is refused when the file is read: among others more than 2^20 frames, times that do not increase or lie more than 1000 hours from 0 (the next frame's too), and places more than 16 pictures from the corner. A minute at 60 fps takes about 3 to 22 KB.
- An effect is given a follow as `{"type": "follow", "value": {"name": "face", "smooth": 352800000}}` in a use's `args`; `smooth` (a time, up to 10 s) is written only when set. The places a clip's frames read are not stored: they are computed from the follow, the clip's time map and where its picture lies, whenever a render is planned.
- Opening a file also refuses a follow whose range, boxes or ranges no follow has: `from` below 0, `to` not after it, past 1000 hours or more than 10 minutes after `from`; no box or more than 64, boxes outside the range or out of order; `check` or `disagree` ranges that are empty, overlap or end after `to`, `disagree` ranges that start before `from`, and `check` ranges that start more than 1000 hours before 0 (they start on a frame, and the first may lie before `from`).
- Validation: `BAD_FOLLOW` for a follow given to an effect that does not exist, follows another asset than the clip's or was made from another file, and for a follow whose asset is gone; `FOLLOW_LOST` and `FOLLOW_CHECK` name the timeline ranges ([LANGUAGE.md](LANGUAGE.md#following-a-face-or-a-thing)).

## Version 6: colour wheels and curves

A grade (`look.grade` of a clip, or of `settings` for the whole frame) holds `exposure`, `contrast`, `saturation`, `temp` and `tint` (always written) and, each only when set, `lift`, `gamma`, `gain` (three numbers: red, green, blue) and `curve`, `curve_r`, `curve_g`, `curve_b` (points `[x, y]` as given, at most 16; the implied ends are not written). A project with one of them in a grade is written as version 6; one without keeps its version and bytes. Cinecut 0.9 refuses it by the version instead of rendering it without its wheels and curves.

A project is version 6 too when a clip used on V1 (also in a sequence) has a `transform` or keys on scale, position or opacity, or when any transform has `"fill": true` (D70). Cinecut 0.9 refused such clips on V1 and knows no `fill`.

A project with a clip whose flicker of artificial light is taken out (`"deflicker": true` on the clip, written only when true, D79) is version 7. What was measured and the gains are not in the project but in the cache, and are made again when they are missing. Cinecut Core 0.11 refuses such a file and leaves it untouched.

```json
"look": { "grade": { "exposure": 0.0, "contrast": 1.0, "saturation": 1.0, "temp": 0.0, "tint": 0.0,
                     "lift": [0.0, 0.0, 0.03], "curve": [[0.25, 0.2], [0.75, 0.8]] } }
```

Effect definitions are kept as their text, so one that uses the wheels or curves in a layer's `grade` needs no new version: 0.9 opens the project and refuses that effect with its place (`grade() has no argument 'lift'`), as 0.6.0 did with later layer operations.

## Time

- 1 s = 705,600,000 flicks. Exact for 24, 25, 30, 48, 50, 60, 120, 24000/1001, 30000/1001, 60000/1001 fps and 8–192 kHz audio. Other rates round to the nearest flick, ties to even.
- Decimal literals convert with integer arithmetic (no floats).
- Frame rates are rationals `num/den` (`29.97` parses to 30000/1001).

## Ranges

- All ranges are half-open `[start, end)`.
- Source time 0 is the container start (FFmpeg `-ss` semantics); `media.start` keeps the raw offset.
- A clip's timeline length is `frames = round((src_out - src_in) / speed * fps)`, ties to even, at least 1 (`speed = num/den`, exact integer arithmetic; 1 when absent). Its effective source out point is `src_in + speed · frames / fps`; that is what renders. Validation allows the effective out point to pass the end of the source by at most half a timeline frame (the renderer repeats the last frame).
- Timeline frame k of a clip shows the last source frame whose time from `src_in`, divided by the clip's speed, is less than k + 1/2 timeline frames (before the first such frame, the first frame read); one that lies exactly k + 1/2 frames from `src_in` is shown from frame k + 1 on. So every source frame is shown from the timeline frame nearest to it until the next one's: mostly the frame nearest to `src_in + speed · k / fps`, but one halfway between two timeline frames comes at the later, and footage with fewer frames than the timeline never shows a frame early. Example: 24 fps footage in a 30 fps film from an in point on a source frame shows source frames 0, 1, 1, 2, 3, 4, 5, 5 in timeline frames 0 to 7: source frame 2 lies exactly at 2.5 timeline frames, so timeline frame 2 still shows source frame 1. Source times are those of the frames' timestamps (FFmpeg `setpts`, then `fps`, which rounds each time to a timeline frame, halves up, and keeps the last; footage whose time base is coarser than 1/600 s is timed in flicks so that this holds exactly, D58; with a finer one a frame lying halfway, or less than a unit of the time base after, can come a frame early, docs/STATUS.md). Its sound is time-stretched to the clip's sample count with pitch kept. A range render starting inside a clip that is sped or at another rate decodes it from `src_in` and drops the frames before the range, so ranges show the full render's frames; footage at another constant rate in MP4/MOV or Matroska goes through that graph from `src_in` too, decoded from near the range with the graph's timestamps (D56).
- An audio-track item (A2..A9) at speed s covers `[at, at + (src_out − src_in) / s)`.
- With speed keys or freezes ([Version 3](#version-3-time-inside-a-clip)), the clip's map from timeline to source (`cinecut_model::pace::Pace`) replaces `speed`. Between two keys `(s0, v0)` and `(s1, v1)` the picture moves with constant acceleration over `2·(s1 − s0) / (v0 + v1)` of timeline; before the first key the first key's speed holds, after the last the last's. Timeline positions are counted in thousandths of a flick from the first key: each stretch's length is rounded once, a position inside a stretch is the exact curve between its rounded ends, rounded once (integer arithmetic, no floats). The clip lasts `round(T(src_out) · fps)` frames, `T` being the timeline time of a source time without freezes, plus each freeze's frames; an A2..A9 item lasts `T(src_out)` plus its freezes. Timeline frame k shows, by the rule above, the last source frame whose time along the map is less than m + 1/2 frames, m being the motion frame it shows (k without freezes). A freeze holds the frame shown at timeline frame `round(T(at) · fps)` (at most the last frame) for its frames, and the clip goes on with the next frame. The sound follows the map with its pitch kept and is silent from a frozen frame until the picture moves on.
- Audio sample counts derive from cumulative frame positions: `samples(k) = round(k * sample_rate * den / num)`; a segment from frame a to b has `samples(b) − samples(a)` samples, so the total stays within one sample of the video at any length. So has a range render of frames `[a, b)`, and every part of a render in parts: it holds the samples the whole render has there (D60).
- Fades are frame-exact for video and sample-exact for audio and stay at their timeline positions when a range render cuts into a clip.
- A dissolve of `d = round(duration · fps)` frames between clips A and B starts B `d` frames before A ends; the overlap `[B.start, A.end)` shows both, and the timeline is `d` frames shorter. Its sound overlap is `samples(A.end) − samples(B.start)` with the cumulative sample positions above.
- An overlay item (V2..V9) starts at timeline frame `round(at · fps)` (ties to even) and lasts the clip's frame count, like a V1 clip; its sound uses the cumulative sample positions of those frames.
- An audio-track item (A2..A9) covers `[at, at + (src_out − src_in))` exactly (not frame-quantized); in a render it starts at sample `round(at · sample_rate)` from the timeline start, and anything past the timeline end is cut. Its fades are applied over its full length before a range render cuts it, so they keep their shape.

## Pictures

- `media.video.display_width`/`display_height` are the size on screen: rotation applied, and for non-square pixels the width times the sample aspect ratio (rounded to even). A source is stretched to it, then fitted into the project frame keeping its aspect ratio (letterboxed when the aspect differs). The project records what the probe said at import; re-running `load()` refreshes it.
- Renders are 8-bit SDR BT.709, limited range, tagged as such. BT.601 sources (`color_space` `bt470bg`/`smpte170m`, or untagged with a storage size narrower than 1280 and at most 576 lines) are converted to the BT.709 matrix; untagged larger sources are taken as BT.709; full-range sources (`color_range` `pc` or a `yuvj` format) are converted to limited range. PQ (`smpte2084`) and HLG (`arib-std-b67`) sources are tone-mapped to SDR BT.709 (`zscale` to linear light at 100 nits, BT.709 primaries, Hable curve); an FFmpeg without `zscale` cannot render them (`HDR_UNSUPPORTED`).

## Invariants (validated)

Errors (`ERROR`, block strict evaluation and rendering): clip range reversed or before 0; effective out point beyond the source (+½ frame); clip shorter than one frame; missing asset; missing or changed source file; unknown clip on the timeline; gap shorter than a frame; fades longer than the clip; gain outside −100..40 dB; a clip on a video track from an asset without video; A2 clip from an asset without audio, overlapping A2 items, overlapping items on one overlay track, negative `at`, an item on the wrong kind of track, a video track other than V1..V9 or a track that appears twice; a transform with scale outside 0.01–4, opacity outside 0–1, position outside −1..2, a crop that leaves nothing; a speed outside 0.1–10, speed keys with speeds outside 0.1–10 or not in steps of 0.001, times outside the asset or not increasing, more than 64, or beside a `speed` other than 1 (`BAD_SPEED`), freezes with `dur` outside 0–1 h, `at` outside the asset or more than 64 (`BAD_FREEZE`); keyframes whose times do not increase from 0 or whose values leave their range, or picture keys on a V1 clip; a dissolve not between two clips or shorter than a frame, a clip shorter than its dissolves; a loudness target outside −50..−5 LUFS; a title with empty text, a duration under one frame, a size outside 0.01–0.5 or another look value out of range, a font file that is missing or not usable, a position outside the frame, fades longer than it, or not defined; an empty subtitle cue; a marker with an empty label or a negative time; an HDR source when the FFmpeg build cannot tone-map it; an empty or self-containing sequence, or an unknown one; invalid size/fps/sample rate; too many items/assets; an effect or drawing beyond the limits of [Version 2](#version-2-drawings-and-effects), or one that names an undefined effect; a missing picture, font or LUT of a shown drawing or effect, or a changed LUT. A clip used only on A2 is checked against the asset's audio duration with its exact range. See `inspect q=spec topic=lint` for warnings and infos.

## Revisions

`saved_rev` stores the session revision at save time so revision numbers continue across sessions. It is excluded from the content id used for preview/export staleness.

Undo/redo history and checkpoints are kept next to the project file, in `<file>.history/` (for `edit.cinecut`: `edit.cinecut.history/`), so a new session on the same file can undo, redo and roll back:

```text
edit.cinecut.history/index.json          { "format": "cinecut-history", "version": 1, "current": "<content id>",
                                           "undo": [{ "state": "<content id>", "rev": 3 }, …], "redo": […],
                                           "checkpoints": [{ "name": "v1", "state": "<content id>", "rev": 5, "seq": 2 }], "seq": 2 }
edit.cinecut.history/states/<id>.json    each past state once, as a project file, named by its content id
edit.cinecut.history/export.json         { "format": "cinecut-export", "path": "/abs/out.mp4", "fingerprint": "…",
                                           "content_id": "<content id>", "rev": 7 }
```

`export.json` notes the last whole final export (written after it, and when the project is saved under another name), so that `export: fresh | stale | none (…)` in a new session is as true as in the one that exported: the file is fingerprinted again whenever the line is written. It also names the version of the renderer that made the file, so that an export made before a fix of the renderer is told as stale. Losing it loses only that line.

The index is rewritten after every change and every `tx` action (states first, atomically); states no entry refers to are deleted. The stored states are capped at 64 MiB: beyond it the oldest undo states go first, then redo states, then the oldest checkpoints (undo depth is 200 and checkpoints 64 in any case). When the project file no longer matches `current` (it was changed outside Cinecut), only the checkpoints are restored. Projects without a file keep their history in memory.
