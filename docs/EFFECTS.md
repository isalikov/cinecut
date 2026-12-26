# Effects and drawings

How to make titles, lower thirds, looks and simple motion graphics with Cinecut Core. The reference is [LANGUAGE.md](LANGUAGE.md#drawings-and-effects). Every script here runs as written with a clip `talk.mp4` (a test runs them).

## What you can make, and what not yet

A **drawing** is SVG made into a clip without sound: a title card, a lower third, a chart. An **effect** is a stack of layers, written in Cine-Pipe, that a clip shows instead of its picture: the picture with a grade or LUT, fills, drawings. Any value can change over time. Previews and exports show the same frames.

Not possible yet: blurring, masking, moving or scaling the clip's picture inside an effect (SVG filters work on the drawing only); freezing a frame or ramping speed; two clips in one effect (split screen); effects as transitions. These are planned, not built.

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

`trim`, `speed`, `slip` and `roll` restart a clip's clock; `split` keeps it.

## Text

- Sizes as shares of `h`, at least `h * 0.035`, or lint says `TEXT_TOO_SMALL`.
- Inside the central 90 % (`w * 0.05` to `w * 0.95`, the same with `h`), or `TEXT_OUTSIDE_SAFE_AREA`.
- Fonts: the bundled Inter (`font-weight` 400, 500, 600, 700) or a file, `font-family="{font("fonts/Brand.ttf")}"`; never system fonts.
- For a shape or a big word that must fit any frame, wide or upright, take `min(w, h)` instead of `h`.
- `text_width(text, size, weight=700)` measures a text in frame pixels; `wrap(text, width, size)` splits it into lines, and `text_width(join(wrap(…), "\n"), size)` is the width of the widest.

## On a clip, or over the film

An effect that shows `picture` belongs to one clip: it lasts as long as the clip, ends at its cut and moves when the clip moves. A drawing, or an effect without `picture`, is a clip of its own with `dur=`, which `place()` puts on a track above, over any part of the film and across cuts. A lower third that should stay up when the picture cuts, and a watermark over the whole film, are therefore clips of their own; a look, or a frame that belongs to one shot, is an effect on that clip.

## Four examples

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

`grade` takes the ranges of [Colour](LANGUAGE.md#colour); its values may change on every frame.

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
bar = place(progress(dur=end(two)), at=0s, track="V3")
```

`end(two)` is where the film ends: the bar runs across the cut from `one` to `two`.

## A file of effects for several projects

A pack is a `.cine` file of effect definitions and comments. [examples/effects.cine](../examples/effects.cine) holds the four examples as effects; copy it into a project as `packs/effects.cine`:

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
import("packs/effects.cine")
a = talk | trim(0s, 3s) | viewfinder(label="CAM 1")
b = talk | trim(3s, 7s) | dusk(amount=0.8)
timeline(a, b)
who = place(lower_third(name="Ann Lee", role="Director", dur=3s), at=1s, track="V2")
bar = place(progress(dur=end(b)), at=0s, track="V3")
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

Clips with drawings or effects are computed frame by frame first, so exporting them takes about twice as long (8 s of 1080p: 3.0 s, not 1.4 s). The frames wait beside the output, lossless (about 20 MB per second of 1080p, at most about 2 GB at a time), deleted as the export goes; previews keep them in the cache (2 GiB at most). Long clips cost in proportion to their length, also footage at another frame rate than the film's or at another speed: 5 minutes of 1080p at 59.94 fps under an effect in a 30 fps film export in about 92 s. Other clips cost what they did.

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
