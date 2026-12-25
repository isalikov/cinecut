# Cine-Pipe v0.1

A small declarative language for building timelines. One statement per line; `#` starts a comment; a line that starts with `|` continues the previous statement; newlines inside `(...)`/`[...]` are ignored.

```python
project("Travel", fps=30, size=(1920,1080))
city = load("footage/city.mp4")          # import (probe + fingerprint)
sea  = load("footage/sea.mp4")
intro = city
  | trim(12.4s, 17.4s)                   # source time, half-open [12.4s, 17.4s)
  | fade_in(0.5s)
outro = sea | trim(8s, dur=8s) | fade_out(1.5s) | volume(-3db)
timeline(intro, gap(1s), outro)          # V1 in order
```

## Values and literals

| literal | meaning |
|---|---|
| `2.5s`, `500ms`, `1.5min` | time (exact decimal → flicks) |
| `48f` | 48 frames at the project frame rate (whole numbers only) |
| `01:15.5`, `1:02:03.250` | `MM:SS(.fff)` / `H:MM:SS(.fff)` — the format printed on contact sheets |
| `12.4` | bare numbers are seconds where a time is expected |
| `-6db`, `50%` | numbers (gain in dB; percent → 0.5) |
| `"text"` | string (`\n \t \\ \" \'` escapes) |
| `"""text"""` | string over several lines, exactly as written (no escapes, up to 64 KiB) |
| `(1920,1080)`, `[a, b]` | lists |
| `true`, `false` | booleans |

Arithmetic: `+ -` on times; `*` `/` between a time and a number; `time / time` gives a number.

## Names

`name = expr` binds a name in the project:
- an `asset` (from `load`) — the asset id becomes the name;
- a `clip` — stored as a clip with a **stable id** = the name; re-assigning the name updates the clip in place, and the timeline (which refers to ids) follows;
- a time/number/string — a named value that persists in the project.

Built-in names (`trim`, `timeline`, `shots`, …) cannot be assigned. Assets, clips, annotations and values share one namespace; effects have names of their own.

## Functions (statements)

| function | effect |
|---|---|
| `project(name?, fps=, size=(w,h), sample_rate=, loudness=)` | timeline settings (`fps` accepts `30`, `29.97`, `"30000/1001"`; `loudness` is a target in LUFS or `false`, see [Loudness](#loudness-target)) |
| `load(path)` | import a media file (relative to the project file / working dir; must be inside a `--root` or `--read-root`) |
| `timeline(items...)` | replace V1 with items in order; items are clips, assets (whole file), `gap(d)`, transitions (`dissolve(d)`, `dip`, `wipe`, `slide`) or lists |
| `append(items...)` | add to the end |
| `insert(item, at=N \| before=clip \| after=clip)` | insert (1-based `at`) |
| `remove(clip \| N)` | remove every use of a clip on V1 and the overlay tracks, or the V1 item at position N (the clip stays in the project); a removed clip takes the dissolves touching it along |
| `s = sequence(items...)` | a named nested sequence of V1 items, usable like a clip in `timeline`/`append`/`insert`; see [Sequences](#sequences) |
| `marker(t, "label")` / `marker("label", n=)` | add a timeline marker (returns its time) / the time of the marker with that label; see [Markers](#markers) |
| `remove_markers("label")` / `remove_markers()` | remove the markers with a label / all markers |
| `roll(a, b, d)` | move the cut between adjacent V1 clips by `d` (timeline length stays); see [Edits relative to the cut](#edits-relative-to-the-cut) |
| `slip(clip, d)` | play a clip's source `d` later (in and out together; length and position stay) |
| `split(clip, at=d)` | cut a named clip `d` after its start (timeline time, rounded to a frame) into `clip_a` and `clip_b`, which replace it on every track; see [Split](#split) |
| `dissolve(d)`, `dip(d, color="black")`, `wipe(d, dir="left")`, `slide(d, dir="left")` | a transition of length `d`, used as an item between two clips; see [Dissolves and other transitions](#dissolves-and-other-transitions) |
| `music(source, at=0s, volume=-18db, fade_in=, fade_out=, track="A2", duck=, duck_fade=0.25s)` | place a clip on an audio track (`A2`..`A9`) at timeline time `at` (`source`: an asset = its whole audio, or a clip); see [Audio tracks](#audio-tracks-a2a9) |
| `remove_music(clip)` / `remove_music()` | take a clip off its audio track (the clip stays in the project) / clear every audio track |
| `place(source, at=0s, track="V2")` | put a clip (an asset = the whole file) on an overlay video track `V2`..`V9` at timeline time `at`; see [Overlay tracks](#overlay-tracks-v2v9) |
| `title("text", at=0s, dur=3s, pos=, style=, size=0.07, color=, bg=, fade=)` | a text title on track T1; more look parameters in [Titles](#titles) |
| `remove_title(t)` / `remove_title()` | take a title off T1 (it stays in the project) / clear T1 |
| `subtitles("file.srt", offset=)` / `subtitles(from=asset \| "timeline")` | subtitle cues from a SubRip/WebVTT file or from transcripts; see [Subtitles](#subtitles) |
| `remove_subtitles()` | drop the subtitles |
| `del("name")` | delete a clip (and its uses on every track), title, value, annotation, or an unused asset |
| `annotate(asset, from, to, "text", tags=[], confidence=, method="agent", model=, evidence=[t...])` | persistent observation; `annotate(clip, "text")` uses the clip's source range |
| `grade(exposure=, contrast=, saturation=, temp=, tint=)` / `lut("file.cube", mix=)` | grade / LUT of the whole frame (after overlays, before titles); see [Colour](#colour) |
| `draw(svg, dur=, name=value...)` | a clip without sound over a drawing (inline SVG or an `.svg` file); see [Drawings and effects](#drawings-and-effects) |
| `effect NAME(param=default, ...) { ... }` / `NAME(args, dur=)` | define an effect / make a clip of an effect that does not show `picture` |
| `import("file.cine")` | read effect definitions from a pack |
| `image("file.png")`, `font("file.ttf", face=)` | a picture or a font, as a value for `draw()` and effects |
| `lint_policy(min_clip=, ignore=["CODE"...])` | configure lint |
| `dur(x)`, `dur()`, `shots(asset)` | queries (reported as notes) |
| `beat(x, n)` | the n-th beat (from 1): of an asset in source time, of a placed clip (a bed on A2..A9, a V1 clip) in timeline time, counting the beats inside the clip; needs the audio analysis |

## Operations (pipes)

| operation | on | effect |
|---|---|---|
| `trim(from, to)` / `trim(from, dur=d)` / `trim(from)` | asset → source time; clip → clip-relative | new clip range |
| `shot(n)` | asset | clip covering detected shot n (needs analysis) |
| `phrase("text", n=, pad=)` | asset/clip | clip covering the spoken words (needs a transcript); see [Speech](#speech) |
| `mute` / `mute(false)` | clip/asset | silence the clip's audio |
| `volume(db)` / `volume(keys=[(t, db), ...])` | clip/asset | gain in dB (−100..40), or linear gain keyframes; see [Keyframes](#keyframes) |
| `loudness(lufs)` / `loudness(false)` | clip/asset | bring the clip's sound to a loudness: renders measure its whole source range (BS.1770, gated) and set the gain to the target, replacing `volume(db)` (volume keys keep their shape around it); the gain never lifts the source's sample peak above −1 dBFS. Measured within 0.6 LU of −30 and −24 on rendered clips (`BAD_LEVEL` outside −60..−5) |
| `fade_in(d)`, `fade_out(d)`, `fade(d)` | clip/asset | video fade from/to black + audio fade, frame- and sample-exact (on overlay tracks: an alpha fade); the sound alone fades with volume keys, `volume(keys=[(0s, 0db), (3s, 0db), (4s, -40db)])` |
| `trim_in(d)` / `trim_out(d)` | clip | move the in / out point by `d` of timeline time (`+` later, `-` earlier); on V1 the rest ripples |
| `speed(factor)` | clip/asset | play `factor` times as fast (0.1..10; `2` = double speed, `0.5` = half); see [Speed](#speed) |
| `transform(scale=, pos=(x,y), opacity=, crop=(l,t,r,b))` | clip/asset | size, position, opacity and crop of a clip on an overlay track (scale/pos/opacity also take keyframes); `transform()` removes it |
| `grade(exposure=, contrast=, saturation=, temp=, tint=)` | clip/asset | colour grade of the clip's picture; only the values given change, `grade()` resets; see [Colour](#colour) |
| `lut("file.cube", mix=)` | clip/asset | a `.cube` LUT after the grade, blended by `mix`; `lut(mix=)` changes the mix, `lut()` removes it |
| `NAME(args)` | clip/asset | put the effect `NAME` on the clip's picture (after its look and crop, in the order written); see [Drawings and effects](#drawings-and-effects) |
| `remove_effects()` / `remove_effects("NAME")` | clip | take all effects off / one |

An operation applied to an asset (other than `trim`/`shot`/`phrase`) first takes the whole asset as a clip.

## Semantics

- V1 is magnetic: items butt together. Clip length = `round((to-from) / speed * fps)` frames (ties to even); `gap(d)` likewise.
- Different source frame rates are resampled to the project rate; different sizes/aspects (display aspect, with non-square pixels stretched) are fitted and letterboxed (`LETTERBOX`, `RATE_CONVERSION` infos). Renders are SDR BT.709: BT.601 and full-range sources are converted, HDR (PQ/HLG) sources tone-mapped where FFmpeg has `zscale` (`HDR_TONEMAPPED` info), otherwise refused (`HDR_UNSUPPORTED`).
- A source without audio contributes silence (`NO_AUDIO` info).
- Audio-track items (A2..A9), overlay video items (V2..V9) and titles are positioned, not magnetic; see below. Their `at=` may follow a V1 clip — `at=start(c) + 0.3s`, `at=end(c) - 1s` — and then moves with it whenever V1 changes (trims, inserts, removals, re-ordering), until the item is placed with a plain time. If the clip leaves V1, the item stays where it was and `ANCHOR_LOST` (warning) says so. `start(c)`/`end(c)` used where a plain time is needed give the clip's current time.
- A script that builds the whole edit can be run with `replace` (MCP `eval` `replace=true`, CLI `--replace`): it runs on the project with its edit cleared — clips, tracks, titles, subtitles, markers, sequences, script values, lint policy, loudness target and frame look — keeping imported assets, annotations, the frame rate and size, so running it again after changing it leaves nothing from earlier runs. MCP `eval` also takes `file=` (a `.cine` file inside the allowed roots) instead of `code`.
- `dissolve(d)` between two clips overlaps them by `d` (the timeline gets `d` shorter); see below.
- Evaluation is atomic. In strict mode (default) the resulting project must have no `ERROR` diagnostics.
- The language cannot run commands, write files or open the network.

## Split

```python
split(interview, at=12.4s)        # interview -> interview_a + interview_b on V1 (and wherever it was used)
interview_b = interview_b | trim(1s)          # then edit the halves by name
remove(interview_a)
```

- `at` is the time from the clip's start on its track (timeline time, so at 2x speed `at=1s` is 2 s of source), rounded to a frame; it must leave at least one frame on each side.
- `clip_a` and `clip_b` replace every use of the clip — on V1 (dissolves around it stay around the pair), on overlay tracks (`clip_b` placed where `clip_a` ends) and on A2 — and the original clip is deleted. Both keep the source, speed, gain, mute and transform; `clip_a` keeps the fade-in, `clip_b` the fade-out; keyframes are split so both halves play the same curves.
- The render does not change: the halves show exactly the frames the clip showed (also for sped or rate-converted clips, whose second half starts between source frames). A sped clip's time-stretched sound meets with a slight phase jump at the cut (measured within 1 dB of a pure tone in the 40 ms across it).
- Errors: `at` outside the clip, `clip_a`/`clip_b` already taken, an unnamed or modified clip (`split(c | trim(...), ...)`).

## Edits relative to the cut

```python
a = a | trim_in(+0.5s)     # a starts 0.5 s later; V1 is magnetic, so everything after it moves up
a = a | trim_out(-12f)     # a ends 12 frames earlier
roll(a, b, +5f)            # the cut between a and b moves 5 frames later; the timeline length stays
slip(c, -10f)              # c shows source 10 frames earlier, in the same place and length
```

- Amounts are timeline time (frames are timeline frames; at 2x speed `1s` moves 2 s of source); a leading `+` is allowed.
- `trim_in` keeps keyframes with the material (a later start drops the keys before it, keeping the value there); `trim_out` does not touch them.
- `roll(a, b, d)` needs `b` directly after `a` on V1 (a dissolve between them stays); `slip` keeps keyframes where they are.
- An edit that leaves less than a frame is an error; running past the source is `OUT_OF_RANGE` (strict eval rolls it back).

## Sequences

```python
intro = sequence(logo, dissolve(0.5s), title_card, gap(0.5s))
timeline(intro, interview, intro)        # played in place, twice
intro = sequence(logo, title_card)       # re-assigning changes every use
```

- A sequence is a named list of V1 items (clips, gaps, dissolves, other sequences) that plays in place wherever V1 uses it; it must be bound to a name. Sequences nest up to 8 deep and never contain themselves.
- A dissolve next to a sequence blends with the sequence's first or last clip. `dur(s)` is its length; `remove(s)` takes it off V1; `del("s")` deletes it and its uses; `split()` replaces a clip inside sequences too.
- Observations and `inspect q=timeline` show its clips as `s/clip`. Rules: `BAD_SEQUENCE` (empty, contains itself, holds positioned items), `UNKNOWN_SEQUENCE`.

## Markers

```python
marker(12.5s, "drop")
marker(4s, "beat")
marker(6s, "beat")
bed = music(song, at=marker("drop"))          # a marker's time, anywhere a time is accepted
logo = place(badge, at=marker("beat", n=2))   # n= picks among markers sharing a label
remove_markers("beat")
```

- Markers are labelled timeline times, kept sorted; the same time and label is stored once, and several markers may share a label. They are positioned: V1 edits never move them.
- `marker("label")` is an error when no marker or several markers carry the label (then `n=` is required).
- Observations add `; N markers` and a line `markers: 00:04.000 beat, 00:12.500 drop` when they change; `inspect q=timeline` lists them.
- Rules: `BAD_MARKER` (empty label, negative time) is an error; `MARKER_PAST_END` (info) for a marker after the timeline end.

## Speed

```python
fast = city | trim(10s, 20s) | speed(4)        # 10 s of source in 2.5 s
slow = jump | trim(3s, 4s) | speed(0.5)        # 1 s of source in 2 s
odd  = city | trim(0, 3s) | speed(1.25)        # exactly 5/4: 2.4 s
```

- The factor is stored as an exact ratio (a decimal literal is exact: `1.25` is 5/4; `50%` is 1/2), so lengths are computed with integers: a clip lasts `round(source length / speed · fps)` frames, ties to even.
- Picture: timeline frame k shows the source frame nearest to `src_in + k · speed / fps` (FFmpeg `setpts` + `fps`, as for rate conversion); at 0.5x a source at the timeline rate shows each frame twice, at 2x every second frame.
- Sound: time-stretched with its pitch kept (FFmpeg `atempo`, chained in steps within 0.5..2) and cut to the exact sample count of the clip's frames.
- `trim` and `phrase` keep selecting **source** time; `fade_in`/`fade_out`, dissolves and `dur(c)` are timeline durations. Speed works on V1 clips, overlay clips and A2 music.
- A range render that starts inside a sped clip — or inside a clip whose source runs at another frame rate — decodes it from the clip's start through the same graph as the full render and drops the frames before the range, so it shows exactly the full render's frames.
- Rules (validated): speeds outside 0.1..10 are errors (`BAD_SPEED`). Observations show `fast[00:00.000+75f 4x]`.

## Keyframes

```python
base = interview | trim(0, 30s) | volume(keys=[(0s, -30db), (2s, 0db), (28s, 0db), (30s, -30db)])
pip  = place(cam | trim(5s, 12s) | transform(scale=[(0s, 0.2), (1s, 0.35)], pos=[(0s, (1.1, 0.8)), (1s, (0.8, 0.8))], opacity=[(0s, 0), (0.5s, 1)]), at=4s)
logo = place(mark | transform(pos=[(0s, (0.25, 0.75), "ease_in"), (2s, (0.75, 0.75))], opacity=[(0s, 0, "hold"), (1s, 1)]), at=0s)
bed  = music(song | volume(keys=[(0s, -40db), (2s, 0db)], ease="ease"))
```

- A keyframe is a `(time, value)` pair, or `(time, value, ease)`; times are clip-local timeline times (from the clip's first frame on its track) and must increase from 0. From each key to the next the value follows that key's ease (`ease=` on `volume`/`transform` sets it for keys that name none; default `linear`), and it holds before the first key and after the last.

| Ease | From this key to the next, at progress `u` of the time |
|---|---|
| `linear` | `u` |
| `ease` | slow start and end: `3u² − 2u³` |
| `ease_in` | slow start: `u²` |
| `ease_out` | slow end: `1 − (1 − u)²` |
| `hold` | stays at this key's value, jumps at the next key |

- Measured on rendered output: volume keys `(0s, −40db, "ease"), (2s, 0db)` give −33.75 dB of gain at 0.5 s (linear: −30), −20 at 1 s, −6.25 at 1.5 s; `hold` keeps its value to the next key; an overlay moving with `ease_in` has covered a quarter of the way at half the time. `split()` and `trim_in` inside an eased key keep both sides on the original curve (each side keeps the part of the ease it covers).
- `volume(keys=...)`: values in dB (linear in dB), on V1, overlay and A2 clips; they replace the clip's constant gain (`volume(-6db)` drops the keys). Rendered by FFmpeg `volume` evaluated every 256 samples (5 ms at 48 kHz).
- `transform(scale=, pos=, opacity=)`: a list of pairs keyframes that property (`pos` values are `(x, y)`); a plain value sets it and drops its keys; `crop` is not animated; `transform()` removes the transform and its keys. Size and position are recomputed and even-rounded every frame (`scale`/`overlay` with `eval=frame`); opacity keys use `geq` on the alpha plane.
- Range renders that start inside keyframes continue them exactly. `fade_in`/`fade_out` still apply on top.
- Rules (validated): `BAD_KEYS` for times that do not increase from 0, values out of range (volume −100..40 dB, scale 0.01..4, opacity 0..1, position −1..2), or picture keys on a V1 clip. `OVERLAY_OUTSIDE_FRAME` is checked at the start and at every key time (every ease moves one way between keys, so motion reaches its extremes there).
- Observations and `inspect q=timeline` show `volume -30.0→-30.0dB (4 keys)` and `keys: scale, pos, opacity`.

## Dissolves and other transitions

```python
timeline(a, dissolve(0.5s), b, c)     # a cross-dissolves into b, hard cut to c
append(dip(12f), d)                    # c dips to black, d comes up from it
insert(wipe(1s, dir="up"), after=b)    # a wipe at the cut after b
```

| Call | Picture over the overlap (measured on rendered output) |
|---|---|
| `dissolve(d)` | linear blend (FFmpeg `xfade=transition=fade`) |
| `dip(d, color="black")`, `color="white"` | the outgoing clip fades linearly to the colour over the first half (`floor(d/2)` frames), the incoming one from it over the rest; the last outgoing frame is the colour. Drawn with `fade` filters, not `xfade` `fadeblack`, which reaches black after a fifth of the span and fades in over the other four fifths |
| `wipe(d, dir="left")`, `"right"`, `"up"`, `"down"` | a straight edge travels in `dir`, revealing the incoming clip behind it (`left`: incoming from the right) — `xfade` `wipeleft`… |
| `slide(d, dir="left")`, … | the incoming clip pushes the outgoing one out towards `dir` — `xfade` `slideleft`… |

Every kind uses the same overlap, rules and range handling; the sound always crossfades linearly.

- The clips overlap by `d`: `b` starts `d` before `a` ends, so the timeline is `d` shorter than the sum of its clips. The dissolve uses the last `d` of `a` and the first `d` of `b`; no media beyond the trims is needed.
- Sound: a linear crossfade over the same span, sample-exact.
- Exports: OTIO keeps the kind (`Custom_Transition` with `metadata.cinecut.kind`, `SMPTE_Dissolve` for dissolves); CMX 3600 EDL and FCPXML write the other kinds as dissolves of the same span (EDL with a `* CINECUT TRANSITION: wipe_left (written as a dissolve)` comment, FCPXML with the kind as the transition name).
- Rules (validated): a dissolve sits between two clips — not first or last, not next to a gap or another dissolve, at least one frame (`BAD_TRANSITION`); a clip must be at least as long as the dissolves on both its sides (`TRANSITION_TOO_LONG`).
- `remove(clip)` and `del("clip")` also remove the dissolves touching that clip; `remove(N)` on a dissolve removes only it.
- A range render that starts or ends inside a dissolve renders the whole dissolve and trims the result, so the blend continues exactly.
- Observations show `V1: a[00:00.000+60f] dissolve[15f] b[00:01.500+60f]` (`wipe_up[15f]` and so on for other kinds); `watch target="timeline"` labels frames inside a dissolve `a>b`.

## Audio tracks (A2–A9)

V1 clips carry their source audio (A1). `music()` puts music or ambience on **A2**, or on `track="A3"` .. `"A9"`:

```python
song = load("music/theme.m4a")
bed  = music(song | trim(30s, 75s), at=2s, fade_in=1s, fade_out=3s)   # -18 dB by default
bed  = music(song | trim(30s, 75s), at=1.5s, volume=-15db)            # re-run: updates bed in place
rain = music(ambience, at=0s, volume=-28db, track="A3")             # under the music, on its own track
next = music(song2, at=40s, fade_in=4s, track="A4")                 # crossfade: bed fades out, next fades in
remove_music(bed)                                                      # off its track; the clip stays
```

- `source` is an asset (its whole audio stream) or a clip. A clip keeps its own `volume()` and fades unless `volume=`/`fade_in=`/`fade_out=` are given; otherwise the bed's gain is −18 dB.
- `at` is the timeline time of the bed's first sample. A2 items are **positioned**: V1 edits never move them.
- A bed plays its exact source range, sample-accurate (no frame rounding). Fades are linear over the item's full length and keep their shape when a range render starts inside a fade.
- A2 is added to the V1 audio without normalization: levels add, V1 is not turned down.
- `duck=-12db` turns the bed down by 12 dB while V1 is heard, with linear ramps of `duck_fade` (default 0.25 s) before and after; pauses shorter than two ramps keep it down. "Heard" is the words of a V1 clip's source when it is transcribed (pauses under 0.5 s bridged), otherwise its sound outside measured silences (RMS below −45 dBFS for 0.4 s or more; the audio analysis runs at render time when it is missing); muted clips do not count. The envelope becomes the bed's volume keyframes when a render is planned, so ranges continue it exactly; `duck=false` turns it off (`BAD_DUCK`: −60..0 dB, ramps 0..5 s).
- `beat(bed, n)` is the timeline time of the bed's n-th beat (beats come from the audio analysis: `inspect q=asset id=song analyze=true` lists the tempo and the first beats), so cuts and markers can land on the music: `marker(beat(bed, 17), "drop")`.
- Tracks `A2`..`A9` are mixed together; beds on different tracks may overlap, so two beds crossfade with `fade_out` on one and `fade_in` on the other track. `music(..., track=)` moves a bed between tracks.
- Rules (validated): items on one track must not overlap (`AUDIO_OVERLAP`); audio track ids are `A2`..`A9` (`BAD_TRACK`); the source needs an audio stream (`NO_AUDIO_STREAM`); `at` must not be negative; audio past the timeline end is cut (`AUDIO_PAST_END`, info).
- Bound to a name, re-running `bed = music(...)` updates the clip and its position. Options go inside `music()`; piping `music(...)` into another operation is an error. The empty A2 track disappears, so adding and removing music returns the project to the identical state.
- Observations show the track as `A2: bed[00:02.000+45s -18.0dB, fade_in 1s, fade_out 3s]`.

## Overlay tracks (V2–V9)

```python
pip  = place(cam | trim(5s, 12s) | transform(scale=0.3, pos=(0.82, 0.8)), at=4s)           # picture in picture on V2
cut  = place(broll | trim(0, 3s) | mute, at=10s)                                          # full-frame cutaway, V1 sound continues
logo = place(badge | transform(scale=0.15, pos=(0.9, 0.1), opacity=0.8), at=0s, track="V3")
pip  = place(pip | transform(crop=(0.1, 0, 0.1, 0)), at=5s)                               # re-run: moves it, keeps scale/pos
remove(pip)                                                                               # off its track; the clip stays
```

- Overlay clips are drawn over the joined V1 picture in track order (V3 over V2), titles and subtitles over all of them. They are **positioned**: `at` is a timeline time rounded to the nearest frame, the item lasts the clip's frame count, and V1 edits never move it.
- The picture: `crop=(left, top, right, bottom)` cuts those fractions of the source; the rest is fitted into the frame keeping its aspect ratio, multiplied by `scale` (1 = fitted, 0.01..4), and centred at `pos=(x, y)` fractions of the frame (default `(0.5, 0.5)`); `opacity` is 0..1. Sizes and positions are rounded to even pixels for each render's size, so the 640 px preview and the export show the same composition. Without a transform a clip is fitted like V1, and V1 shows where it does not cover the frame.
- `transform()` sets only the values it is given and keeps the clip's others; `transform()` with no arguments removes it. V1 clips cannot have a transform (`BAD_TRANSFORM`).
- `fade_in`/`fade_out` on an overlay clip are alpha fades over the picture below, frame-exact; a range render that starts inside a fade continues it.
- Sound: the clip's source audio is mixed with the V1 audio like an A2 bed, at sample positions that follow its frames, with the clip's `volume()` and fades; `| mute` silences it.
- A clip is placed once: placing it again (or re-running a bound `pip = place(...)`) moves it, also to another track. An unbound `place(c)` of a named clip uses that clip; an asset becomes a new whole-file clip. `remove(clip)` takes it off; `del("clip")` deletes it. Empty overlay tracks disappear.
- Rules (validated): items on one track must not overlap (`VIDEO_OVERLAP`); the source needs video (`NO_VIDEO`); invalid transform values (`BAD_TRANSFORM`: scale outside 0.01..4, opacity outside 0..1, position outside −1..2, a crop that leaves nothing); a picture that leaves the frame is a warning (`OVERLAY_OUTSIDE_FRAME`); an item past the timeline end is cut (`VIDEO_PAST_END`, info).
- Observations show `V2: pip[00:04.000+210f 30%, (0.82, 0.8)]`; `watch target="timeline"` labels frames with the overlays drawn on them (`c1@00:05.000 +pip`).

## Titles

```python
hello = title("Hello, world", at=2s, dur=3s, pos="bottom", size=0.07, bg="#000000aa", fade=0.3s)
name = title("Утро в манеже", at=0s, dur=3.5s, pos="bottom", style="clean", fade=0.2s)
corner = title("LIVE", at=0s, dur=10s, pos=(0.88, 0.1), size=0.05, color="#ffd60a")
hello = title("Hello again", at=2.5s)        # re-run: updates hello in place
remove_title(corner)
```

- Rendered by Cinecut (bundled Inter 4.1 or a font file, not FFmpeg `drawtext`) into transparent images at the render's resolution and overlaid after V1 is joined, so they sit over cuts, dissolves and fades. Later titles draw on top.
- `at`/`dur` are timeline times rounded to frames; titles are positioned, not magnetic.
- `pos`: `"center"` (default), `"top"`, `"bottom"` (the edge of the text box lies `margin` from the edge of the frame, a fraction of its height, default 0.08), or `(x, y)` — the box centre as fractions of the frame.
- `size`: font height as a fraction of the frame height (default 0.07; `clean` and `boxed` 0.066), so previews and exports match. Text wraps to 90 % of the width; `"\n"` breaks lines.
- `color`/`bg`: `"#rrggbb"`, `"#rrggbbaa"` or `white`/`black`/`yellow`/`red`/`green`/`blue`/`gray`. `bg=false`: no box.
- `style`: a ready-made look; any parameter given beside it wins.

  | Style | Look |
  |---|---|
  | `"classic"` (default) | Inter Bold; a dark outline (6 %), or a square box when `bg` is set |
  | `"clean"` | Inter Medium, soft shadow, no box, no outline; default `size` 0.066 for titles, 0.044 for subtitles |
  | `"boxed"` | Inter Medium on a compact translucent box (`#0000008c`) with round corners; the same sizes |

- `weight`: `"regular"`, `"medium"`, `"semibold"` or `"bold"` of the bundled Inter. Or `font="fonts/My.ttf"`: a `.ttf`, `.otf` or `.ttc` file inside the roots (at most 64 MB); for a collection `face="Medium"` (style name or full name) or its number from 0. Both together are an error, fonts are not looked up by name in the system, and nothing is replaced silently: an unknown file or face is an error that lists the faces. A variable font draws its default instance.
- `outline=false` or a width (`0.03`, at most 0.2), `outline_color=`. `shadow=false`, `true` or `(blur, dy, opacity)`: a black blurred shadow, `true` = `(0.12, 0.04, 0.6)`; `blur` is the standard deviation, `dy` the distance below the letters. `radius=` (corners) and `padding=` of the box. All lengths are fractions of the font height. Drawn from the bottom up: box, shadow, outline, letters. A shadow neither moves the text nor counts for the safe area.
- `line_height=` multiplies the font's own distance between lines (0.5–3).
- A parameter that would change nothing (`radius=` without a box, `margin=` with `pos="center"`) is an error.
- Vertical 9:16 video: `size` stays a fraction of the (now long) height, so use about 0.037 for titles and 0.025 for subtitles, and `margin=0.32` to stay above the interface of Shorts and Reels.
- `fade` (both), `fade_in`, `fade_out`: alpha fades, frame-exact; a range render that starts inside a fade continues it.
- Lint: `TEXT_OUTSIDE_SAFE_AREA` (the box leaves the central 90 %), `TEXT_TOO_SMALL` (font height < 3.5 % of the shorter side of the frame), `TEXT_MISSING_GLYPHS` (the font, named in the message, lacks a character, such as an emoji), `FONT_CHANGED` (the font file changed since `title()` read it; it is drawn as it is now), `MISSING_FONT` (error: the file is gone or no longer usable), `TITLE_PAST_END` (info); `BAD_TITLE` errors for empty text, a duration under one frame, a size outside 0.01–0.5, another look value out of range, a position outside the frame, or fades longer than the title.

## Subtitles

```python
subtitles("subs.srt")                         # cues from a .srt/.vtt file, times = timeline times
subtitles("subs.vtt", offset=1.5s, burn=false) # shifted; exported only, not drawn
subtitles(from=interview)                     # from interview's transcript, where V1 plays it
subtitles(from="timeline", style="clean")     # from every V1 clip's transcript
```

- Burned in by default (`burn=true`): each cue is drawn like a title (`pos="bottom"`, `size=0.055`, white with a dark outline unless `bg=`; `style=` and every look parameter of [titles](#titles) work the same), frame-exact, over everything else. `export kind=subtitles out="x.srt"|"x.vtt"` writes them (with `from`/`to`, shifted to the range start).
- Transcript cues are rebuilt at the end of every `eval`, so they follow the cut. A cue ends at a pause of 0.5 s, after a sentence, or before exceeding two lines of 42 characters or 6 s. Assets without a transcript contribute nothing (`from=asset` without one is an error).
- Transcript cues show what one run of the speech model wrote, wrong words included. Check each line, about 0.5 s wider on both sides, before it is burned in (`inspect q=transcript id= from= to= verify=true`, [PERCEPTION.md](PERCEPTION.md#checked-speech)). To correct them, export them (`export kind=subtitles out="fixed.srt"`), fix the text and use `subtitles("fixed.srt")`; from then on they are file cues and no longer follow the cut.
- File cues are fixed — they belong to the edit they were written for. Markup (`<i>`, `{\an8}`) is dropped; only one set of subtitles exists at a time.
- Lint `SUBTITLE_UNCONFIRMED` (WARN): the cue has words that a cached speech check of the V1 sound under it does not confirm; the message names them and what the passes heard. When checks disagree it gives their ranges; checking another range does not clear it, except for a word at the edge of the checked range, which a wider one decides. The lint reply starts with how many cues were compared (`subtitles: 1 of 1 cues compared with speech checks, all words confirmed`). Thin support is not reported. Burned or not, from a file or transcripts. Words are compared like `phrase()` matches them, with ё as е; a number written in digits differs from the spoken word. Speech on overlay and music tracks is not considered. `SUBTITLE_UNCHECKED` (INFO): burned transcript cues with words that no check covers, with the call for the first one.
- Lint `SUBTITLE_OVERFLOW` (WARN): more than 2 lines, a line over 42 characters, or more than 20 characters per second. `TEXT_MISSING_GLYPHS`, `FONT_CHANGED` and `MISSING_FONT` as for titles, for burned-in cues. `BAD_SUBTITLES` errors for empty cues or a look value out of range.

## Speech

With a transcription backend (see [PERCEPTION.md](PERCEPTION.md#speech-transcripts-optional)) and a transcript (`inspect q=transcript id=a`):

```python
answer = interview | phrase("we shipped it")            # from the first matched word's start to the last one's end
answer = interview | phrase("we shipped it", n=2, pad=0.15s)
tail   = answer | phrase("it")                          # on a clip: only its range, its volume/fades kept
```

- Matching ignores case and punctuation and works on the model's words (check them with `inspect q=transcript`; add `from=`, `to=` and `verify=true` to see which words hold up).
- Several occurrences need `n=` (the error lists their times); no occurrence, or no transcript, is an error — `phrase()` never transcribes and never guesses.
- `pad=` widens both ends (clamped to the asset or clip).
- Lint `CUT_IN_SPEECH` (WARN) flags a clip that starts or ends inside a transcribed word by at least 50 ms.

## Colour

```python
c = cam | trim(2s, 6s) | grade(exposure=0.5, contrast=1.1, saturation=1.2, temp=0.2)
c = c | lut("looks/film.cube", mix=0.8)     # after the grade, blended
grade(saturation=0.9)                       # no clip on the left: the whole frame
lut("looks/print.cube")
c = c | grade() | lut()                     # reset
```

- Renders are SDR BT.709 (limited range); sources are converted first (fit and letterbox, non-square pixels, frame rate, BT.601 and full range, HDR tone mapping — see [PROJECT_FORMAT.md](PROJECT_FORMAT.md#pictures)).
- `grade`: `exposure` in stops (−5..5, linear light × 2^stops); `contrast` around mid grey, the BT.709 value of 18 % grey (1 unchanged, 0 flat, 0..4); `saturation` around each pixel's luma (1 unchanged, 0 grey, 0..4); `temp` −1 (cooler) .. 1 (warmer: red up, blue down by up to 20 % of linear light); `tint` −1 (greener) .. 1 (more magenta: green down by up to 20 %). White balance and exposure act on linear light, contrast and saturation on BT.709 values, in that order; results are clipped to 0..1.
- `lut`: a `.cube` file (1D or 3D, 2..129 points per axis, `DOMAIN_MIN`/`DOMAIN_MAX` honoured; inside the roots, at most 32 MB) applied to the graded BT.709 values, blended with them by `mix` (0..1, default 1). The file's fingerprint is recorded: a changed file is `LUT_CHANGED`, a missing one `MISSING_LUT` (both errors) until `lut("…")` is run again.
- On V1 clips and overlays (the overlay keeps its transparency); `grade(...)`/`lut(...)` without a clip grade the whole frame after the overlays and before titles and subtitles, which keep their colours. `split()` keeps the look on both halves.
- Renders bake the grade, the LUT and its mix into one 33³ 3D LUT applied by FFmpeg's `lut3d` (tetrahedral interpolation, 16-bit RGB with the BT.709 matrix around it), so the arithmetic is Cinecut's and the same on every FFmpeg build. `BAD_GRADE` for values out of range.

## Drawings and effects

Cinecut draws pictures from SVG and computes effects written in Cine-Pipe, frame by frame, the same in previews and exports (`resvg`; no browser, no system fonts). A drawing is a clip without sound. An effect is a stack of layers that a clip shows instead of its own picture.

```python
project(fps=25, size=(1280,720))
talk = load("talk.mp4")
effect viewfinder(label="REC", color="white") {
  k = ease_out(t, 0s, 0.35s)                    # a local value, computed for every frame
  picture | grade(saturation=0)                 # layer 1: the clip's own picture
  draw("""<svg viewBox="0 0 {w} {h}">
    <rect x="{w * 0.05}" y="{h * 0.07}" width="{w * 0.9}" height="{h * 0.86}" fill="none" stroke="{color}" stroke-width="3" opacity="{k}"/>
    <circle cx="{w * 0.09}" cy="{h * 0.15}" r="{h * 0.02}" fill="red" opacity="{if(blink(t, 1s), 1, 0)}"/>
    <text x="{w * 0.12}" y="{h * 0.17}" font-size="{h * 0.05}" fill="{color}">{label} {timecode(t)}</text>
  </svg>""")                                    # layer 2, over layer 1
}
aside = talk | trim(2s, 5s) | viewfinder(label="CAM 2")
card = draw("cards/chapter.svg", dur=3s, title="Day two", logo=image("logo.png"))
timeline(card, aside)
```

`cards/chapter.svg`, a template: `{…}` holds an expression, here of the values given to `draw()` and of time.

```svg
<!-- cards/chapter.svg -->
<svg viewBox="0 0 {w} {h}">
  <rect width="{w}" height="{h}" fill="#101820"/>
  <image href="{logo}" x="{w * 0.08}" y="{h * 0.12}" width="{h * 0.12}" height="{h * 0.08}"/>
  <text x="{w * 0.08}" y="{h * 0.6}" font-size="{h * 0.1}" font-family="{font("fonts/Brand.ttf")}" fill="white" opacity="{ramp(t, 0s, 0.5s)}">{title}</text>
  <rect x="{w * 0.08}" y="{h * 0.65}" width="{w * 0.84 * ease_out(p)}" height="{h * 0.006}" fill="#f5c400"/>
</svg>
```

### Drawings

- `draw(svg, dur=, name=value…)` makes a clip without sound over a new drawn asset (ids `d1`, `d2`, …). `svg` is inline SVG (text that starts with `<`; write it in `"""…"""`, where nothing is escaped) or the path of an `.svg` file. `dur=` is required (at least one frame). The names given are the template's values; each must be used.
- The clip goes wherever a clip goes: V1 (over black), `place()` on V2..V9 (with its transparency), `sequence`, `split`, `trim`, `transform`, fades, `grade`, effects. A drawing with the same text, values and length is used again, so running a script twice adds nothing; drawings no clip uses are removed at the end of a run.
- `watch target=` the clip or its asset draws the drawing directly, on grey where it is transparent; `watch target="timeline"` shows it in the cut.
- The template sees its values and `w`, `h` (the project's frame size: draw in these units, previews scale them), `t` (seconds since the clip's start), `p` (0 at the first frame, 1 at the last), `dur`, `frame`, `fps`.
- What an SVG may contain: shapes and paths, `text` and `tspan`, gradients, patterns, `mask`, `clipPath`, `use`, `style`, filters (blur, drop shadow, colour matrix, …), `image`. Fonts: the bundled Inter (`font-weight` 400, 500, 600, 700) or a file given with `font()`; no system fonts. Pictures come in as values (`href="{logo}"` with `logo=image("logo.png")`) or as `{image("logo.png")}`; an SVG reads no files or URLs itself. There is no `animate`: values follow time through `{…}`. No scripts, links or HTML. An element or attribute that cannot be drawn is an error that names it, never a silent gap. Limits (text size, elements, filter area, blur radius, …) are named in the message that meets them.

### Effects

```python
effect tint(color="#1060ff", amount=0.3) {
  picture
  fill(color) | opacity(amount)
}
effect counter(to=100, size=0.2) {
  draw("""<svg viewBox="0 0 {w} {h}"><text x="{w / 2}" y="{h * 0.6}" font-size="{h * size}" font-weight="700" fill="white" text-anchor="middle">{round(to * ease_out(p))}</text></svg>""")
}
blue = talk | trim(5s, 7s) | tint() | viewfinder()   # effects combine on the clip, in order
count = counter(to=250, dur=2s)                     # without picture: a clip of its own
timeline(card, aside, blue, count)
blue = blue | remove_effects("viewfinder")          # remove_effects() takes all off
```

- `effect NAME(param=default, …) { … }` defines an effect; each line of the body is one of
  - `name = expression`: a local value, computed for every frame;
  - `picture`: the clip's picture, with its grade, LUT and crop and the effects before this one (it may appear several times);
  - `draw(svg, name=value…)`: a drawing as a layer; it sees the effect's parameters and locals, and the values given to it hide those of the same name;
  - `fill(color)`: the whole frame in one colour (`"#rrggbb"`, `"#rrggbbaa"` or white/black/yellow/red/green/blue/gray).
- Layers are drawn bottom first, each over the ones before. Each takes operations: `| opacity(0..1)`, `| grade(exposure=, contrast=, saturation=, temp=, tint=)` (the ranges of [Colour](#colour)), `| lut("file.cube", mix=)`. Where no layer covers the frame the result is transparent: black on V1, the tracks below on V2..V9.
- Parameters: one with a default takes values of the default's kind (number, text, `true`/`false`, list, `image(…)`, `font(…)`; a time is a number of seconds); one without a default is required. Every parameter and local must be used. Defaults are computed once, so they cannot use `t`, `p`, `frame` or measure text.
- `clip | NAME(args)` is for effects that show `picture`; values go by position, in the order of the parameters, or by name; up to 8 effects per clip, applied in the order written to the clip's picture after its `grade`, `lut` and `transform(crop=)`; the rest of `transform` (scale, position, opacity) and fades come after. Not on a sequence (put it on its clips) or on sound. `NAME(args, dur=)` makes a clip of an effect without `picture`. `clip | remove_effects()` takes them all off, `remove_effects("NAME")` one.
- The clock is the clip's: `t` runs from its start. `split` keeps it running over both parts; `trim`, `trim_in`, `trim_out`, `speed`, `slip` and `roll` start it again.
- A second `effect NAME` replaces the first everywhere; a use that no longer fits stops the run with an error at the definition. The text of a definition and of its drawings is stored in the project, so a changed or lost file never changes an old edit; pictures, fonts and LUTs stay files with fingerprints.
- A definition does not use other effects, and not itself: effects are combined on the clip (`clip | a() | b(x=1)`). An effect's name is not a function or an operation of Cine-Pipe, nor a name or function of the language inside effects (`t`, `frame`, `lower`, `opacity`, …). Effects and clips have separate names.
- `inspect q=effects` lists the definitions with their parameters and uses; `id=NAME` shows the source.
- `watch target="effect:NAME"` shows a definition by itself, the quick way to look at an effect while writing it: 3 s with its defaults, over a neutral picture of grey squares when it shows `picture`, otherwise on grey. A parameter without a default is an error there that names it.
- `watch target=<clip>` of a clip with effects shows it alone with them, without a render: on V1 fitted into the frame, on V2..V9 cropped, with transparency on grey. The timeline's scale, position, opacity and fades are not in it; `watch target="timeline"` shows them. Its times run from the clip's first frame, and the captions also give the source time for `trim()`.

### Packs and files

```python
import("packs/news.cine")
ann = place(strap(name="Ann Lee", role="Director", dur=4s), at=start(aside) + 0.5s)
```

```python
# packs/news.cine
# Lower thirds for the news: effect definitions and comments only.
effect strap(name, role="") {
  k = ease_out(t, 0s, 0.4s)
  draw("cards/strap.svg", who=upper(name))
}
```

```svg
<!-- packs/cards/strap.svg -->
<svg viewBox="0 0 {w} {h}">
  <g opacity="{k}" transform="translate({-40 * (1 - k)}, 0)">
    <rect x="{w * 0.05}" y="{h * 0.74}" width="{w * 0.42}" height="{h * 0.13}" fill="black" fill-opacity="0.75"/>
    <text x="{w * 0.07}" y="{h * 0.8}" font-size="{h * 0.045}" font-weight="700" fill="white">{who}</text>
    {if role != ""}<text x="{w * 0.07}" y="{h * 0.85}" font-size="{h * 0.03}" fill="#f5c400">{role}</text>{end}
  </g>
</svg>
```

- `import("file.cine")` reads a pack: effect definitions and comments, nothing else (anything else is an error with the file's line). Imports do not nest.
- Paths in a pack, and in the SVG files it names, are relative to the pack's folder; in a script they are relative to the project folder. Drawing and pack files are UTF-8, at most 256 KiB.
- `image("file.png")` (PNG or JPEG) and `font("file.ttf", face=)` (`.ttf`, `.otf`, `.ttc`; `face="Medium"` or a number from 0) are values for `draw()` and effects; they cannot be stored in a name.

### The language inside effects

The same expressions as Cine-Pipe, computed for every frame:

- Values: numbers (a time is a number of seconds: `2s` is 2, `500ms` is 0.5, `10f` is 10 frames at the project's rate, `50%` is 0.5), texts, `true`/`false`, lists `[…]`, `image(…)`, `font(…)`.
- Names: `t`, `dur`, `p`, `frame`, `fps`, `w`, `h`, `pi`, the parameters and the locals.
- Operators: `+ - * /` (`"text" + x` joins), `== !=` (one kind), `< <= > >=` (numbers), `and or not`, `if(cond, a, b)`. There is no `%`: `mod(a, b)`.

| function | gives |
|---|---|
| `min(a, b, …)`, `max(…)`, `abs`, `sign`, `floor`, `ceil`, `sqrt`, `exp`, `sin`, `cos` (radians), `pow(x, y)`, `atan2(y, x)` | numbers |
| `round(x, digits=0)`, `mod(a, b)` (the sign of `b`), `clamp(x, lo=0, hi=1)`, `lerp(a, b, k)` | numbers |
| `ramp(x, from, to)` | progress of `x` from `from` to `to`, 0..1 |
| `ease(x)`, `ease_in(x)`, `ease_out(x)`, or `(x, from, to)` | the curves of keyframes over a progress 0..1 |
| `keys([(0s, 0), (1s, 1, "ease_out")], x=t)` | the value at `x` between keys (numbers or lists of numbers); a key's ease (`linear`, `ease`, `ease_in`, `ease_out`, `hold`) shapes the way to the next |
| `blink(x, period, on=0.5)` | `true` for the first `on` part of every period |
| `random(seed, …)` | 0..1 from a hash: the same seeds give the same number on every frame and platform |
| `noise(x, seed=0)` | smooth noise, −1..1 |
| `timecode(x)` | `HH:MM:SS:FF` at the project's rate |
| `fixed(x, digits)`, `pad(n, width)` | `fixed(2.5, 2)` is `2.50`, `pad(7, 3)` is `007` |
| `upper`, `lower`, `len` (text or list), `words`, `chars`, `lines`, `slice(x, from, to)`, `join(list, sep="")`, `item(list, i)`, `range(n)`, `range(a, b)` | texts and lists; positions from 0, negative ones count from the end |
| `text_width(text, size, weight=400, font=)`, `wrap(text, width, size, weight=, font=)` | the width in pixels of the frame, and the lines that fit, for Inter (400, 500, 600, 700) or a font file; a text with line breaks is as wide as its widest line, so `text_width(join(wrap(…), "\n"), size)` is the width of a wrapped text |
| `mix("#ffffff", "#000000", k)` | the colour between two colours |

Templates (the SVG of `draw()`):

- `{expr}` inserts a value: numbers with up to 4 decimals, `true`/`false` as 1/0, texts with `& < > " '` escaped for XML, images and fonts as their references.
- `{for x in list}…{end}`, `{for i, x in list}…{end}` (i from 0), `{if cond}…{else}…{end}`; `{{` and `}}` are literal braces (CSS in `<style>` needs them).

```python
effect bars(values=[3, 5, 2], color="#f5c400") {
  draw("""<svg viewBox="0 0 {w} {h}">{for i, v in values}<rect x="{w * (0.1 + 0.15 * i)}" y="{h * (0.9 - 0.08 * v * ease_out(p))}" width="{w * 0.1}" height="{h * 0.08 * v * ease_out(p) + 1}" fill="{color}"/>{end}</svg>""")
}
chart = bars(values=[4, 7, 5, 9], dur=3s)
```

Limits: 200,000 evaluation steps per frame, lists of 2,000 items, texts of 64 KiB, 8 effects per clip, 500 definitions per project.

### Checks and errors

At the end of a run every drawing and effect use that is new or changed is computed and checked at its first, middle and last frame, so nothing that cannot be drawn is stored. An error points at the call in the script and names the frame and the place inside the definition, the pack (`packs/news.cine line 4:9`) or the SVG file. Errors met most:

```text
c = draw("<svg/>")
ERR line 1:5: draw() needs dur=, the length of the clip, e.g. dur=3s
x = talk | counter(to=5)
ERR line 1:12: effect counter draws without a picture: use it as a clip of its own, counter(…, dur=3s)
y = viewfinder(dur=2s)
ERR line 1:5: effect viewfinder treats a picture: put it on a clip, clip | viewfinder(…)
z = talk | viewfinder(lable="x")
ERR line 1:23: viewfinder(): viewfinder has no parameter 'lable' (did you mean 'label'?); it takes label, color
effect glow(amount=1) {
  picture | opacity(amout)
}
ERR line 2:21: unknown name 'amout' (did you mean 'amount'?)
c = draw("""<svg><text>{titel}</text></svg>""", dur=1s, title="x")
ERR line 1:25: unknown name 'titel' (did you mean 'title'?)
c = draw("""<svg><animate/></svg>""", dur=1s)
ERR line 1:5: the drawing d5 (inline SVG), frame 0: line 1:18: <animate> is not drawn: drawings do not animate by themselves: let values follow time with {…}, e.g. opacity="{ramp(t, 0s, 1s)}" or transform="rotate({360 * p})"
effect flash() {
  picture | grade(saturation=p * 8)
}
f = talk | trim(0s, 2s) | flash()
ERR line 4:27: flash on clip 'f', frame 25: line 2:19: grade: saturation 4.0816 is outside 0..4
c = draw("""<svg><image href="{image(\"logo.png\")}"/></svg>""", dur=1s)
ERR line 1:38: a backslash before a quote in {…}: write a plain quote, {image("logo.png")}; nothing is escaped in a """…""" text or a drawing file
effect both() {
  picture | tint()
}
ERR line 2:13: 'tint' is an effect: a definition cannot use effects, also not itself; combine them on the clip: clip | both() | tint()
```

Lint checks the files that shown drawings and effects name: a missing picture, font or LUT is an error (`MISSING_IMAGE`, `MISSING_FONT`, `MISSING_LUT`); a picture or font that changed since it was chosen is a warning and is drawn as it is now (`IMAGE_CHANGED`, `FONT_CHANGED`), a changed LUT an error (`LUT_CHANGED`), until the statement that names it runs again. Validation: `EFFECT_UNKNOWN`, `BAD_EFFECT`, `TOO_MANY_EFFECTS`, `TOO_MANY_DRAWINGS` (limits in [PROJECT_FORMAT.md](PROJECT_FORMAT.md#version-2-drawings-and-effects)). Lint reports `BAD_EFFECT` too when a frame it checks cannot be drawn although the first, middle and last could: an error, so a strict run is refused and an export stops before it writes. Lint also judges what they show: `TEXT_TOO_SMALL` and `TEXT_OUTSIDE_SAFE_AREA` for texts in drawings, `EFFECT_EMPTY` for a drawing or effect that shows nothing or changes nothing, and `FLASHING`, judged by `inspect q=lint` and before an export ([PERCEPTION.md](PERCEPTION.md#drawings)).

## Loudness target

```python
project(loudness=-14)      # LUFS; loudness=false turns normalization off
```

- Every render — preview, export and range renders — gets **one gain** computed from the measured integrated loudness (BS.1770, Cinecut's analyzer) of the whole timeline's mix, followed by a sample-peak limiter at −1 dBFS (`alimiter`, delay-compensated). Range renders use the whole timeline's gain, so a range sounds exactly like that part of the export.
- The mix measurement is cached per mix, independently of the target, so changing the target does not re-measure.
- After a full render the output is measured; the export reply reports `loudness -14.0 LUFS, peak -7.6 dBFS (gain +7.5 dB, limit -1 dBFS)`. A final export that misses the target by more than 0.5 LU while its peaks stay below the limiter is re-rendered once with the corrected gain (the mix is measured before encoding, and AAC drops the highest frequencies, which K-weighting favours).
- When the limiter caps a very dynamic or noisy mix, the export stays below the target and lint reports `LOUDNESS_OFF_TARGET` (WARN, more than 1 LU off, for the state that was rendered). Targets must lie within −50..−5 LUFS (`BAD_LOUDNESS`).

## Errors

Errors name the line and column and show a caret:

```
line 2:9: unknown operation '| trimm' (did you mean 'trim'?); operations: trim, shot, phrase, mute, volume, fade_in, fade_out, fade, transform
  c = a | trimm(1s, 2s)
          ^
```

## Grammar

```
program  := (stmt NEWLINE)*
stmt     := IDENT '=' expr | expr | effect
effect   := 'effect' IDENT args '{' line (NEWLINE line)* '}'    (lines of the language inside effects)
line     := IDENT '=' expr | expr
expr     := sum ('|' IDENT args?)*
sum      := term (('+'|'-') term)*
term     := unary (('*'|'/') unary)*
unary    := ('-' | '+') unary | atom
atom     := NUMBER UNIT? | CLOCK | STRING | '"""' TEXT '"""' | 'true' | 'false' | IDENT args? | list | '(' expr (',' expr)* ','? ')'
list     := '[' (expr (',' expr)* ','?)? ']'
args     := '(' (arg (',' arg)* ','?)? ')'
arg      := (IDENT '=')? expr
```

A GBNF version for constrained decoding is in [`grammar/cine_pipe.gbnf`](../grammar/cine_pipe.gbnf).
