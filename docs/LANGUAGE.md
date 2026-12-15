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
| `(1920,1080)`, `[a, b]` | lists |
| `true`, `false` | booleans |

Arithmetic: `+ -` on times; `*` `/` between a time and a number; `time / time` gives a number.

## Names

`name = expr` binds a name in the project:
- an `asset` (from `load`) — the asset id becomes the name;
- a `clip` — stored as a clip with a **stable id** = the name; re-assigning the name updates the clip in place, and the timeline (which refers to ids) follows;
- a time/number/string — a named value that persists in the project.

Built-in names (`trim`, `timeline`, `shots`, …) cannot be assigned. Assets, clips, annotations and values share one namespace.

## Functions (statements)

| function | effect |
|---|---|
| `project(name?, fps=, size=(w,h), sample_rate=)` | timeline settings (`fps` accepts `30`, `29.97`, `"30000/1001"`) |
| `load(path)` | import a media file (relative to the project file / working dir; must be inside `--root`) |
| `timeline(items...)` | replace V1 with items in order; items are clips, assets (whole file), `gap(d)` or lists |
| `append(items...)` | add to the end |
| `insert(item, at=N \| before=clip \| after=clip)` | insert (1-based `at`) |
| `remove(clip \| N)` | remove every use of a clip, or the item at position N (the clip stays in the project) |
| `music(source, at=0s, volume=-18db, fade_in=, fade_out=)` | place a clip on the A2 music track at timeline time `at` (`source`: an asset = its whole audio, or a clip); see [Audio track](#audio-track-a2) |
| `remove_music(clip)` / `remove_music()` | take a clip off A2 (the clip stays in the project) / clear A2 |
| `del("name")` | delete a clip (and its uses on every track), value, annotation, or an unused asset |
| `annotate(asset, from, to, "text", tags=[], confidence=, method="agent", model=, evidence=[t...])` | persistent observation; `annotate(clip, "text")` uses the clip's source range |
| `lint_policy(min_clip=, ignore=["CODE"...])` | configure lint |
| `dur(x)`, `dur()`, `shots(asset)` | queries (reported as notes) |

## Operations (pipes)

| operation | on | effect |
|---|---|---|
| `trim(from, to)` / `trim(from, dur=d)` / `trim(from)` | asset → source time; clip → clip-relative | new clip range |
| `shot(n)` | asset | clip covering detected shot n (needs analysis) |
| `mute` / `mute(false)` | clip/asset | silence the clip's audio |
| `volume(db)` | clip/asset | gain in dB (−100..40) |
| `fade_in(d)`, `fade_out(d)`, `fade(d)` | clip/asset | video fade from/to black + audio fade, frame- and sample-exact |

An operation applied to an asset (other than `trim`/`shot`) first takes the whole asset as a clip.

## Semantics

- V1 is magnetic: items butt together. Clip length = `round((to-from) * fps)` frames (ties to even); `gap(d)` likewise.
- Different source frame rates are resampled to the project rate; different sizes/aspects are fitted and letterboxed (`LETTERBOX`, `RATE_CONVERSION` infos).
- A source without audio contributes silence (`NO_AUDIO` info).
- A2 (music) items are positioned, not magnetic; see below.
- Evaluation is atomic. In strict mode (default) the resulting project must have no `ERROR` diagnostics.
- The language cannot run commands, write files or open the network.

## Audio track (A2)

V1 clips carry their source audio (A1). `music()` puts music or ambience on **A2**:

```python
song = load("music/theme.m4a")
bed  = music(song | trim(30s, 75s), at=2s, fade_in=1s, fade_out=3s)   # -18 dB by default
bed  = music(song | trim(30s, 75s), at=1.5s, volume=-15db)            # re-run: updates bed in place
remove_music(bed)                                                      # off A2; the clip stays
```

- `source` is an asset (its whole audio stream) or a clip. A clip keeps its own `volume()` and fades unless `volume=`/`fade_in=`/`fade_out=` are given; otherwise the bed's gain is −18 dB.
- `at` is the timeline time of the bed's first sample. A2 items are **positioned**: V1 edits never move them.
- A bed plays its exact source range, sample-accurate (no frame rounding). Fades are linear over the item's full length and keep their shape when a range render starts inside a fade.
- A2 is added to the V1 audio without normalization: levels add, V1 is not turned down.
- Rules (validated): items on A2 must not overlap (`AUDIO_OVERLAP`); the source needs an audio stream (`NO_AUDIO_STREAM`); `at` must not be negative; audio past the timeline end is cut (`AUDIO_PAST_END`, info).
- Bound to a name, re-running `bed = music(...)` updates the clip and its position. Options go inside `music()`; piping `music(...)` into another operation is an error. The empty A2 track disappears, so adding and removing music returns the project to the identical state.
- Observations show the track as `A2: bed[00:02.000+45s -18.0dB, fade_in 1s, fade_out 3s]`.

## Errors

Errors name the line and column and show a caret:

```
line 2:9: unknown operation '| trimm' (did you mean 'trim'?); operations: trim, shot, mute, volume, fade_in, fade_out, fade
  c = a | trimm(1s, 2s)
          ^
```

## Grammar

```
program  := (stmt NEWLINE)*
stmt     := IDENT '=' expr | expr
expr     := sum ('|' IDENT args?)*
sum      := term (('+'|'-') term)*
term     := unary (('*'|'/') unary)*
unary    := '-' unary | atom
atom     := NUMBER UNIT? | CLOCK | STRING | 'true' | 'false' | IDENT args? | list | '(' expr (',' expr)* ','? ')'
list     := '[' (expr (',' expr)* ','?)? ']'
args     := '(' (arg (',' arg)* ','?)? ')'
arg      := (IDENT '=')? expr
```

A GBNF version for constrained decoding is in [`grammar/cine_pipe.gbnf`](../grammar/cine_pipe.gbnf).
