# Effects and drawings

How to make titles, lower thirds, looks, zooms, split screens, transitions and simple motion graphics with Cinecut Core. The reference is [LANGUAGE.md](LANGUAGE.md#drawings-and-effects). Every script here runs as written with the clips `talk.mp4` and `cam.mp4` (a test runs them).

## What you can make

A **drawing** is SVG made into a clip without sound: a title card, a lower third, a chart. An **effect** is a stack of layers, written in Cine-Pipe, that a clip shows instead of its picture: the picture graded, moved, scaled, turned, cropped, masked, blurred, sharpened, pixelated, with grain or colour channels apart, laid over the others in a blend mode; fills; drawings. Any value can change over time. Previews and exports show the same frames.

An effect can also show other clips beside the picture (a split screen), or stand between two clips as a transition of its own (both in the examples below). Freezing a frame and changing speed smoothly are not effects but operations on the clip, `freeze` and `speed(keys=)` ([LANGUAGE.md](LANGUAGE.md#freeze)); an effect on such a clip sees its picture as the timeline shows it.

Not possible: keying (chroma key: green or blue screen), stabilizing, playing backwards, secondary grading by hue or brightness (a `mask` limits a grade to a place). Cinecut does not find a face by itself: given a box around one on a frame, `follow()` finds it in the frames around, for an effect that hides it, labels it or keeps it in the frame (examples below).

## The shortest drawing and effect

```python
project(fps=25, size=(1280,720))
hello = draw("""<svg viewBox="0 0 {w} {h}"><text x="{w / 2}" y="{h / 2}" font-size="{h / 8}" fill="white" text-anchor="middle">Hello</text></svg>""", dur=2s)
timeline(hello)
```

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect warm(amount=0.3) {
  picture | grade(temp=amount)
}
sunny = talk | trim(0s, 3s) | warm()
timeline(sunny)
```

Nothing is escaped in `"""…"""`; inside it, `{…}` is an expression. `w` and `h` are the project's frame: draw in these units and every render size fits. An effect that shows `picture` goes on a clip (`clip | warm()`); one without is a clip of its own (`progress(dur=3s)` below).

## Look, check, correct

- `watch target="effect:warm"`: the definition alone, 3 s with its defaults (each parameter needs one), over grey squares if it uses `picture`.
- `watch target="sunny"` or `"hello"`: a clip with its effects, or a drawing, alone and without a render.
- `watch target="timeline"`: the rendered cut, with positions, scale and fades.
- From a shell: `cinecut-core watch edit.cinecut --target effect:warm --out look.jpg`, `cinecut-core lint edit.cinecut`.

1. `eval`. Each run checks the first, middle and last frame of every new use, and texts about 5 times a second; an error names the line and the frame.
2. `watch`, and look: is the text readable, inside the frame, on time?
3. `inspect q=lint` before an export: it also draws every frame for flashing, without a render.
4. Correct and run again. A second `effect warm` replaces the first everywhere.

## Parameters and time

A parameter takes the kind of its default (number, text, `true`/`false`, list, `image("logo.png")`, `font("fonts/My.ttf")`); one without a default is required. Every parameter and local must be used.

- `t`: seconds since the clip's start; `dur`: its length; `p`: 0 at the first frame, 1 at the last.
- `ramp(t, 1s, 2s)`: 0 to 1 between two times. `ease`, `ease_in`, `ease_out` shape it: `ease_out(t, 0s, 0.5s)`.
- `keys([(0s, 0), (0.3s, 1.2, "ease_out"), (0.5s, 1)], x=t)`: through several values.
- `if(p < 0.5, "red", "blue")` chooses a value; in SVG, `{if cond}…{end}` keeps or drops elements.
- `random(seed)`: 0..1, the same on every frame; `random(seed, frame)`: a new value on every frame. `noise(t, seed)`: smooth movement.
- Typed text: `slice(text, 0, floor(max(0, t - 0.5) * 14))`, 14 letters a second from 0.5 s; keep the `max(0, …)`, as a negative position counts from the end.
- A spring: `1 - exp(-8 * t) * cos(10 * t)` goes from 0 to 1, about 11 % over, and settles within half a second; in `transform="scale({…})"` a shape pops in.
- `timecode(t)`: `HH:MM:SS:FF`. `fixed(x, 1)`, `pad(n, 3)` format numbers.
- Locals (`k = …`) exist only in effects.

`trim`, `speed`, `freeze`, `slip` and `roll` restart a clip's clock; `split` keeps it.

## Text

- Sizes as shares of `h`, at least `h * 0.035`, or lint says `TEXT_TOO_SMALL`.
- Inside the central 90 % (`w * 0.05` to `w * 0.95`, the same with `h`), or `TEXT_OUTSIDE_SAFE_AREA`.
- Fonts: the bundled Inter (`font-weight` 400, 500, 600, 700) or a file, `font-family="{font("fonts/Brand.ttf")}"`; never system fonts.
- For a shape or a big word that must fit any frame, wide or upright, take `min(w, h)` instead of `h`.
- `text_width(text, size, weight=700)` measures a text in frame pixels; `wrap(text, width, size)` splits it into lines, and `text_width(join(wrap(…), "\n"), size)` is the width of the widest.

## On a clip, or over the film

An effect that shows `picture` belongs to one clip: it lasts as long as the clip, ends at its cut and moves when the clip moves. A drawing, or an effect without `picture`, is a clip of its own with `dur=`, which `place()` puts on a track above, over any part of the film and across cuts. A lower third that should stay up when the picture cuts, and a watermark over the whole film, are therefore clips of their own; a look, or a frame that belongs to one shot, is an effect on that clip.

## Examples

### A lower third as a drawing

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
intro = talk | trim(0s, 6s)
timeline(intro)
strap = draw("""<svg viewBox="0 0 {w} {h}">
  <g transform="translate({-60 * (1 - ease_out(t, 0s, 0.5s))}, 0)">
    <rect x="{w * 0.05}" y="{h * 0.72}" width="{max(text_width(name, h * 0.05, weight=700), text_width(role, h * 0.038)) + w * 0.04}" height="{h * 0.15}" fill="#101820" fill-opacity="0.85"/>
    <text x="{w * 0.07}" y="{h * 0.79}" font-size="{h * 0.05}" font-weight="700" fill="white">{name}</text>
    <text x="{w * 0.07}" y="{h * 0.845}" font-size="{h * 0.038}" fill="#f5c400">{role}</text>
  </g>
</svg>""", dur=4s, name="Ann Lee", role="Director of photography")
lt = place(strap | fade_in(0.3s) | fade_out(0.3s), at=1s, track="V2")
```

The values given to `draw()` fill the template; `place` puts it on V2, with its transparency, and the drawing fades in and out like any clip. To fade only a part of a drawing, give that part `opacity="{min(ramp(t, 0s, 0.3s), 1 - ramp(t, dur - 0.3s, dur))}"`.

### A viewfinder with a timecode, on a clip

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect viewfinder(label="CAM 1", color="white") {
  k = ease_out(t, 0s, 0.4s)
  picture
  draw("""<svg viewBox="0 0 {w} {h}" opacity="{k}">
    <rect x="{w * 0.06}" y="{h * 0.08}" width="{w * 0.88}" height="{h * 0.84}" fill="none" stroke="{color}" stroke-width="{h * 0.004}"/>
    {if blink(t, 1s)}<circle cx="{w * 0.1}" cy="{h * 0.15}" r="{h * 0.018}" fill="#e03030"/>{end}
    <text x="{w * 0.125}" y="{h * 0.165}" font-size="{h * 0.045}" font-weight="600" fill="{color}">{label}</text>
    <text x="{w * 0.9}" y="{h * 0.165}" font-size="{h * 0.045}" font-weight="600" fill="{color}" text-anchor="end">{timecode(t)}</text>
  </svg>""")
}
cam2 = talk | trim(2s, 6s) | viewfinder(label="CAM 2")
timeline(cam2)
```

Layers are drawn in order: the picture, then the drawing.

### A gradual change of colour

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect dusk(amount=1) {
  k = amount * ease(p)
  picture | grade(exposure=-1.5 * k, temp=-0.6 * k, saturation=1 - 0.5 * k)
}
evening = talk | trim(0s, 5s) | dusk()
timeline(evening)
```

`grade` takes the ranges of [Colour](LANGUAGE.md#colour); its values may change on every frame, the wheels and the points of curves too: `picture | grade(lift=(0, 0, 0.03 * k), curve=[(0.5, 0.5 - 0.1 * k)])`. A layer's grade is computed per channel for every 8-bit value, so it is exact.

### A picture in a rounded frame over its blurred copy

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect inset(size=0.8, corner=0.04) {
  picture | blur(h * 0.03) | grade(exposure=-0.5)
  picture | transform(scale=size) | mask(round=h * corner)
}
framed = talk | trim(0s, 4s) | inset()
timeline(framed)
```

The first layer is the picture blurred and darker; the second is the same picture made smaller, its corners rounded. A picture that is not moved or masked keeps its edges when blurred: it does not darken towards the border of the frame. The operations of a layer apply in the order written: `mask(round=…) | transform(scale=0.5)` rounds the corners first and then makes them smaller with the rest.

### A slow push-in

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect push_in(to=1.15) {
  picture | transform(scale=lerp(1, to, ease(p)))
}
closer = talk | trim(2s, 6s) | push_in()
timeline(closer)
```

`transform` inside an effect moves the picture within the clip's frame; it is never rounded to whole pixels, so a slow move does not judder, and a picture made smaller is filtered, not aliased. `pos=(x, y)` puts its middle, `rotate=` turns it in degrees, `crop=` cuts it first. `transform()` on the clip itself zooms and moves it too, on every track ([LANGUAGE.md: Overlay tracks](LANGUAGE.md#overlay-tracks-v2v9)): it comes after all effects of the clip and takes keys at fixed times; inside an effect the move follows `p`, whatever the clip's length, can turn the picture and can lie between other layers.

### A zoom into a point, and a punch-in

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect zoom_to(x=0.5, y=0.5, to=1.5, moving=true) {
  s = lerp(1, to, if(moving, ease(p), 1))
  picture | transform(scale=s, pos=(x + (0.5 - x) * s, y + (0.5 - y) * s))
}
wide = talk | trim(0s, 2s)
closer = talk | trim(2s, 5s) | zoom_to(x=0.7, y=0.35, to=1.6)
punch = talk | trim(5s, 7s) | zoom_to(x=0.7, y=0.35, to=1.6, moving=false)
timeline(wide, closer, punch)
```

The point `(x, y)`, in fractions of the frame, stays where it is while the picture grows around it, so the frame never shows the picture's edge. With `moving=false` the clip is close from its first frame: cut to it from a wide clip of the same shot for a punch-in. A Ken Burns move over a photo is the same effect on a clip of the photo: `photo = load("IMG_0042.heic") | trim(0s, 6s) | zoom_to(x=0.3, y=0.4, to=1.4)`. The first effect on a clip of a picture draws `picture | transform(…)` from the photo itself, kept at least twice the size that covers the frame, not from the picture fitted into the frame: the zoom shows the photo's own detail, and it moves without steps (measured: a disc in a 640x360 photo zoomed from 1 to 1.25 over 60 frames of a 320x180 film moves 0.2765 px a frame, never more than 0.03 px from a smooth move; fitted first, 1-pixel stripes at a zoom of 2 lose their contrast, from above 80 levels to below 10).

### A glitch from shifted copies

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect glitch(amount=1) {
  hit = if(random(floor(t * 6)) < 0.4, amount, 0)
  band = h * random(floor(t * 6), 1)
  picture | shift(r=(w * 0.006 * hit, 0), b=(-w * 0.006 * hit, 0))
  picture | transform(pos=(0.5 + 0.02 * hit, 0.5)) | mask("""<svg viewBox="0 0 {w} {h}"><rect y="{band}" width="{w}" height="{h * 0.07}" fill="white"/></svg>""")
}
noisy = talk | trim(0s, 3s) | glitch()
timeline(noisy)
```

Six times a second `random` decides whether the picture breaks: its red and blue move apart, and a band of it slides sideways. A mask is a drawing like `draw`'s, with the effect's values; the layer shows where it is opaque.

### A face or a number plate blurred for a while

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect hide(x=0.5, y=0.5, r=0.12, t0=0, t1=3) {
  on = if(t >= t0 and t < t1, 1, 0)
  picture
  picture | blur(h * 0.03) | mask("""<svg viewBox="0 0 {w} {h}"><circle cx="{w * x}" cy="{h * y}" r="{h * r}" fill="white" opacity="{on}"/></svg>""")
}
street = talk | trim(0s, 6s) | hide(x=0.4, y=0.35, t0=1s, t1=4s)
timeline(street)
```

The second layer is the picture blurred, kept only inside the circle and only from `t0` to `t1` (seconds of the clip); `pixelate(h * 0.04)` instead of `blur` gives squares. Cinecut does not find faces: watch the frames (`mode="frames"`) and give the place. For one that moves, let the circle follow time: `cx="{w * keys([(0s, 0.4), (3s, 0.55)], x=t)}"`, without the parameter `x`; or let `follow()` find it in every frame (next).

### A face hidden wherever it goes

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
face = follow(talk, box=(0.16, 0.11, 0.31, 0.2), at=1s, from=0s, to=6s)
effect hide(obj, grow=1.5) {
  picture
  picture | pixelate(h * 0.03) | mask("""<svg viewBox="0 0 {w} {h}">{if obj.seen}<ellipse cx="{w * obj.x}" cy="{h * obj.y}" rx="{w * obj.w * grow / 2}" ry="{h * obj.h * grow / 2}" fill="white"/>{else}<rect width="{w}" height="{h}" fill="white"/>{end}</svg>""")
}
street = talk | trim(1s, 5s) | hide(obj=face)
timeline(street)
```

`follow()` finds the face in every frame of `talk` from 0 to 6 s, starting from the box given on the frame at 1 s: its centre and size as fractions of the picture, read off `watch target="talk"`. Its times are source times, like `trim`'s. The reply says where it was followed, lost or outside the picture, and which frames to check; `watch target="face"` shows each frame with the place drawn. Where the place goes wrong, a box on that frame corrects it: `face = follow(face, box=(…), at=4.2s)`.

In the effect, `obj.x` and `obj.y` are the face's centre and `obj.w` and `obj.h` its size, as fractions of the frame (the clip's picture where it lies in the frame). `obj.seen` is false where the face has no place; there the four hold the nearest place, which is not a found one, and this effect hides the whole picture. `FOLLOW_LOST` names those stretches on the timeline. A wrong place can still pass as followed, so a hidden face has to be watched through before the film is given away; `watch target="face"` is the quick way. More: [LANGUAGE.md: Following a face or a thing](LANGUAGE.md#following-a-face-or-a-thing).

### A label beside someone who moves

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
runner = follow(talk, box=(0.16, 0.11, 0.31, 0.2), at=1s, from=0s, to=6s)
effect name_tag(obj, name="") {
  picture
  draw("""<svg viewBox="0 0 {w} {h}">{if obj.seen}<text x="{w * (obj.x + obj.w * 0.7)}" y="{h * obj.y}" font-size="{h * 0.045}" font-weight="700" fill="white">{name}</text>{end}</svg>""")
}
ann = talk | trim(1s, 5s) | name_tag(obj=runner | smooth(0.3s), name="Ann")
timeline(ann)
```

`smooth(0.3s)` averages each place with those within 0.15 s of it, so the label does not shake with every small error of the places; where the runner has no place, the label is not drawn. A mask is better not smoothed: it would lag behind what it hides.

### A progress bar over the whole film

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect progress(color="#f5c400") {
  draw("""<svg viewBox="0 0 {w} {h}">
    <rect y="{h * 0.975}" width="{w}" height="{h * 0.025}" fill="black" fill-opacity="0.5"/>
    <rect y="{h * 0.975}" width="{w * p}" height="{h * 0.025}" fill="{color}"/>
  </svg>""")
}
one = talk | trim(0s, 3s)
two = talk | trim(4s, 7s)
timeline(one, two)
bar = place(progress(dur=end()), at=0s, track="V3")
```

`end()` is the end of the film: the bar runs across the cut from `one` to `two`, and keeps the film's length through later edits (`two = talk | trim(4s, 9s)` makes it two seconds longer) as long as it is not trimmed itself. `end(two) - 1s` would follow the end of `two` the same way.

### A logo over the whole film

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
one = talk | trim(0s, 3s)
two = talk | trim(4s, 7s)
timeline(one, two)
mark = place(draw("""<svg viewBox="0 0 {w} {h}"><image href="{img}" x="{w * 0.86}" y="{h * 0.06}" width="{w * 0.08}" height="{h * 0.08}" opacity="0.8"/></svg>""", dur=end(), img=image("logo.png")), at=0s, track="V3")
```

A drawing shows a picture file, here in the top right corner for the whole film (a watermark), as long as the film whatever its length (`dur=end()`). A loaded picture does it too, for a length given: `place(load("logo.png") | trim(0s, 20s) | transform(scale=0.08, pos=(0.9, 0.1), opacity=0.8), at=0s, track="V3")`.

### Two cameras side by side

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
cam = load("cam.mp4")
effect side_by_side(right, gap=0.01) {
  fill("#111111")
  picture | transform(scale=0.5 - gap, pos=(0.25, 0.5))
  right   | transform(scale=0.5 - gap, pos=(0.75, 0.5))
}
cam_take = cam | trim(4s, 7s)
both = talk | trim(1s, 4s) | side_by_side(right=cam_take)
timeline(both)
```

`right` is used as a layer, so it takes a clip: a named one, or `cam | trim(4s, 7s)` written in the call. The clip is shown as it would look alone (its speed, look, crop and effects), starting with the effect: frame k of `both` shows frame k of `cam_take`, and its last frame stays if it is shorter. Length and sound are those of `both`. `cam_take = cam | trim(5s, 8s)` later changes what `both` shows. `watch target="effect:side_by_side"` shows the clip as an orange checkerboard beside the grey one.

### A vertical film from wide footage

```python
project(fps=25, size=(720,1280))
talk = load("talk.mp4")
effect fill_frame(x=0.5) {
  picture | transform(scale=16 / 9 * 16 / 9, pos=(x, 0.5))
}
upright = talk | trim(0s, 3s) | fill_frame()
timeline(upright)
```

In a 9:16 frame, 16:9 footage is fitted with black bars above and below (the info `LETTERBOX`, which stays and says that the effect may fill the frame). Scaled by (16/9)², the picture fills the frame's height and the frame shows its middle; `x` moves it sideways (above 0.5 the frame shows more of its left part). Titles in an upright frame: [LANGUAGE.md: Titles](LANGUAGE.md#titles).

To keep someone in the middle as they move, a follow gives the position:

```python
project(fps=25, size=(720,1280))
talk = load("talk.mp4")
speaker = follow(talk, box=(0.16, 0.11, 0.31, 0.2), at=1s, from=0s, to=6s)
effect reframe(obj) {
  s = 16 / 9 * 16 / 9
  picture | transform(scale=s, pos=(clamp(0.5 + (0.5 - obj.x) * s, lo=1 - s / 2, hi=s / 2), 0.5))
}
upright = talk | trim(1s, 5s) | reframe(obj=speaker | smooth(1s))
timeline(upright)
```

`clamp` stops the picture before its edge would show; `smooth(1s)` makes the frame move like a camera, not with every step.

### A transition of your own

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
cam = load("cam.mp4")
effect reveal(edge="#f5c400") {
  x = w * ease(p)
  from
  to | mask("""<svg viewBox="0 0 {w} {h}"><rect width="{x}" height="{h}" fill="white"/></svg>""")
  draw("""<svg viewBox="0 0 {w} {h}"><rect x="{x - 3}" width="6" height="{h}" fill="{edge}"/></svg>""")
}
a = talk | trim(0s, 3s)
b = cam | trim(4s, 7s)
timeline(a, reveal(dur=0.6s), b)
```

An effect that shows `from` and `to` is a transition: `from` is the end of the clip before it, `to` the start of the next, and `p` goes from 0 to 1 over the transition. It stands where `dissolve(0.6s)` could, with the same length, rules and crossfade of the sound; only the picture is its own. `watch target="effect:reveal"` plays it from orange to blue.

## A file of effects for several projects

A pack is a `.cine` file of effect definitions and comments. [examples/effects.cine](../examples/effects.cine) holds the examples as effects; copy it into a project as `packs/effects.cine`:

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
import("packs/effects.cine")
cam = load("cam.mp4")
a = talk | trim(0s, 3s) | viewfinder(label="CAM 1")
b = talk | trim(3s, 6s) | dusk(amount=0.8) | push_in()
c = talk | trim(6s, 8s) | inset(size=0.7) | glitch(amount=0.5)
d = talk | trim(0s, 2s) | side_by_side(right=cam | trim(2s, 4s))
timeline(a, b, c, reveal(dur=0.5s), d)
who = place(lower_third(name="Ann Lee", role="Director", dur=3s), at=1s, track="V2")
bar = place(progress(dur=end()), at=0s, track="V3")
```

To share a pack, keep it in a folder the server may read (`--read-root`) and import it by its path; paths inside it are relative to it. A project stores each definition's text, so a changed pack changes an edit only when its `import` runs again.

## Common errors

An error stops the run and changes nothing:

```text
card = draw("""<svg viewBox="0 0 {w} {h}"/>""")
ERR line 1:8: draw() needs dur=, the length of the clip, e.g. dur=3s
effect grey() {
  picture | grade(saturation=0)
}
g = grey(dur=2s)
ERR line 4:5: effect grey treats a picture: put it on a clip, clip | grey(…)
effect grey(amount=1) {
  picture | grade(saturation=1 - amout)
}
ERR line 2:34: unknown name 'amout' (did you mean 'amount'?)
effect boost() {
  picture | grade(saturation=p * 8)
}
b = talk | trim(0s, 2s) | boost()
ERR line 4:27: boost on clip 'b', frame 25: line 2:19: grade: saturation 4.0816 is outside 0..4
```

Unused parameters, system fonts, `%` (use `mod(a, b)`), `<animate>` (use `{…}`) and an effect without `picture` on a clip are errors too, each with the fix in its message.

Lint warnings do not stop a run; `BAD_EFFECT` is an error:

| code | what to do |
|---|---|
| `BAD_EFFECT` | a frame cannot be drawn: change what the message names (the frame, the line, the value) |
| `TEXT_TOO_SMALL` | multiply the size by the factor it gives |
| `TEXT_OUTSIDE_SAFE_AREA` | move the text inward or shorten it |
| `EFFECT_EMPTY` | it shows or changes nothing: check opacity, conditions, times |
| `FLASHING` | over 3 flashes a second on a large area: slow or shrink it (judged by `inspect q=lint` and export) |

## Cost

Clips with drawings or effects are computed frame by frame first, so exporting them takes about twice as long (8 s of 1080p: 3.0 s, not 1.4 s). The frames wait beside the output, lossless (about 20 MB per second of 1080p, at most about 2 GB at a time), deleted as the export goes; previews keep them in the cache (2 GiB at most). Operations on a layer add little to that: at 1080p on one thread a blur takes 9 to 24 ms per frame at any radius, a transform 5 to 34 ms, the rest less, and the frames are computed on several threads (8 s of 1080p with a rounded frame over a blurred copy, a glitch or a push-in: 3.2 to 4.3 s). Long clips cost in proportion to their length, also footage at another frame rate than the film's or at another speed: 5 minutes of 1080p at 59.94 fps under an effect in a 30 fps film export in about 92 s. Each clip an effect shows is decoded and drawn as well: 10 s of 1080p side by side with a second 1080p clip exported in about 5 s, against 3.6 s with one picture made smaller and 2.7 s without an effect; a transition drawn by an effect costs about what a dissolve does (measured on a busy machine). Other clips cost what they did.

## Details

| about | in |
|---|---|
| allowed SVG, values, files | [LANGUAGE.md: Drawings](LANGUAGE.md#drawings) |
| layers, parameters, clocks, limits | [LANGUAGE.md: Effects](LANGUAGE.md#effects) |
| all functions | [LANGUAGE.md: The language inside effects](LANGUAGE.md#the-language-inside-effects) |
| packs, pictures, fonts | [LANGUAGE.md: Packs and files](LANGUAGE.md#packs-and-files) |
| errors and lint codes | [LANGUAGE.md: Checks and errors](LANGUAGE.md#checks-and-errors) |
| how lint reads drawings | [PERCEPTION.md: Drawings](PERCEPTION.md#drawings) |
| all of it in short | `inspect q=spec topic=effects` |
