# MCP interface

`cinecut-core mcp` serves the Model Context Protocol over stdio (newline-delimited JSON-RPC 2.0).

```
cinecut-core mcp [--root DIR]... [--read-root DIR]... [--project FILE.cinecut] [--cache DIR] [--save-images DIR] [--log FILE.jsonl]
```

- `--root` (repeatable; also `CINECUT_ROOTS`) — directories the server may read media from and write to. Default: the working directory. `--root /` disables the boundary.
- `--read-root` (repeatable; also `CINECUT_READ_ROOTS`) — directories it may only read (footage, subtitles, LUTs, projects). A `load()` outside every root says which `--read-root` would allow it.
- `--project` — open or create a project file; every change is autosaved to it atomically.
- `--save-images` — also write every returned image to a directory and mention the path (for clients that cannot display image content).
- `--log` — append one JSON line per tool call (tool, args, ok, ms, text/image bytes) for evaluation.

Protocol, both eras:

- **2026-07-28 (stateless).** No handshake: every request carries `params._meta` with `io.modelcontextprotocol/protocolVersion` = `"2026-07-28"` and `io.modelcontextprotocol/clientCapabilities` (`clientInfo` optional). `server/discover` returns `supportedVersions: ["2026-07-28"]`, the tools capability, the server instructions, `ttlMs` (one hour) and `cacheScope: "public"`; `tools/list` carries the same caching hints. Every result has `resultType: "complete"` and `_meta["io.modelcontextprotocol/serverInfo"]`; `structuredContent` is included. Another version in `_meta` gets `-32022` with `data: { supported: ["2026-07-28"], requested }`; a missing or malformed `clientCapabilities` gets `-32602`. `ping`, `resources/list` and `prompts/list` were removed from this revision and get `-32601`.
- **`initialize`-based (2024-11-05, 2025-03-26, 2025-06-18, 2025-11-25).** The client's version is echoed when supported, otherwise 2025-11-25; `ping`, `tools/list`, `tools/call`, empty `resources/list` and `prompts/list`. `structuredContent` for ≥ 2025-06-18. Requests without protocol `_meta` are served this way even without `initialize`; `server/discover` without `_meta` gets `-32602`.

Tool failures, including invalid arguments, are results with `isError: true` (so the model can read and fix them); an unknown tool is a JSON-RPC error (`-32602`); invalid JSON gets `-32700`.

Order and concurrency. Calls that change the project (`eval`, `tx`) run one at a time, in the order they arrive, and every call sees the changes of the calls sent before it. While a call that leaves the project unchanged runs — an `export`, a `watch` (a timeline watch renders a preview), an `inspect` with analysis or transcription — read-only calls that arrive after it (`inspect`, and `watch` of anything but the timeline: an asset, a clip, a drawing, `effect:NAME`) are answered at once from the same state, in parallel; other calls wait. So an agent can look at footage while a long export renders. `notifications/cancelled` with a request id stops that request: a running render or analysis is killed (temporary files removed, the destination left untouched), a waiting call is dropped, and the cancelled request gets no response.

## Tools (1,462 o200k tokens in total)

### eval `{code | file, replace?=false, strict?=true, preview?=false}`
Runs Cine-Pipe atomically: `code`, or the `.cine` script `file` (inside the allowed roots; up to 4 MB) so a long script is not sent with every call. `replace=true` runs it on the project with its edit cleared (assets and annotations kept), so a script that builds the whole edit can be re-run after every change with nothing stale left over. Reply:

```
OK rev=7 dur=00:13.000 (390f @30fps 1280x720) V1: 4 clips
diff: ~calm ~texture
V1: open[00:00.000+120f] calm[00:04.000+90f] texture[00:07.000+75f] close[00:09.500+105f]
lint: clean (2 info)
preview: stale (rev 6) | export: none
```

Markers add `; N markers` and, when they change, a line `markers: 00:04.000 beat, 00:12.500 drop`. Overlay tracks add `; V2: N clips` and a line per track `V2: pip[00:04.000+210f 30%, (0.82, 0.8)]`. Titles add `; T1: N titles` and a line `T1: hello[00:02.000+3s "Hello, world"]`. Sped clips show their factor (`fast[00:00.000+75f 4x]`). Dissolves appear in the V1 line as `dissolve[15f]` and in the counts (`V1: 3 clips, 1 dissolve`). When the A2 music track has items the first line adds `; A2: N items` and a line `A2: bed[00:00.500+13s -18.0dB]` follows the V1 line. With `preview: true` the reply also contains a rendered contact sheet of the new cut (8 frames) — edit and look in one call. Errors: `ERR line L:C: ...` plus `rolled back: rev=N unchanged`.

### inspect `{q, id?, tag?, text?, topic?, from?, to?, verify?, analyze?, limit?, offset?}`
`status` · `assets` · `asset` (`id`; `analyze=true` runs shot/audio analysis) · `timeline` (V1, then the overlay tracks with source ranges and transforms, A2 with positions, gains and fades, titles, markers and subtitles) · `annotations` (`id`=asset, `tag`, `text`; then notes other projects wrote about the same files, marked `source=library (project #id)`) · `transcript` (`id`=asset, `from`/`to`; transcribes with the optional whisper.cpp backend on first use, then cached; lines `00:02.010-00:04.800 The quick brown fox …`, all words in `structuredContent.words`; with `verify=true` and both `from` and `to` it checks that range instead, see [Checked speech](#checked-speech)) · `search` (`text`: the phrase in every transcribed asset, with `on V1: clip@time`, and in annotation texts) · `proxy` (`id`=asset: builds a 720p proxy once; watch, analysis and previews read it, exports the original — [PERCEPTION.md](PERCEPTION.md#proxies)) · `effects` (every effect definition with its parameters and where it is used: `tint(color="#1060ff", amount=0.3) — on clips: cam_a, cam_b`, `count(to=100) — a drawing: drawn as d2`, or `unused`; `id`=name: one definition with the files it keeps or names and its source; an unknown name lists the defined ones) · `lint` (the codes are in `spec topic=lint`; the only call besides `export` that judges flashes of drawings and effects, `FLASHING`; the files that drawings and effects name: `MISSING_IMAGE`, `MISSING_FONT`, `MISSING_LUT` and `LUT_CHANGED` are errors, `IMAGE_CHANGED` and `FONT_CHANGED` warnings — the file is drawn as it is now until the statement that names it runs again) · `spec` (`topic`: time, lint, watch, annotations, audio, transitions, speech, titles, subtitles, overlays, editing, color, effects) · `doctor` (Cinecut's own version first, then the FFmpeg version against the 6.0 minimum, encoders, filters, hardware decode, transcription backend, cache). Lists paginate with `limit`/`offset`.

#### Checked speech

`{"q": "transcript", "id": "c0006", "from": 29.4, "to": 32.8, "verify": true}` — for every line before it becomes a caption. It recognises the range six times and shows which words hold up ([PERCEPTION.md](PERCEPTION.md#checked-speech)). A reply on real footage:

```
checked speech of c0006 00:29.400-00:32.800: 6 passes by whisper.cpp 1.9.6 ggml-large-v3-turbo-q8_0.bin (took 6293 ms)
(? да 1) Бегать{5 of 6} начинаешь (? как 2) (? то 1) вроде (? и 1) неплохо
words: 4 confirmed, 4 NOT confirmed [? word passes | ...], 4 of them (? ...): most passes have no word there; word{n of 6}: confirmed by n passes, one heard another word; 6 of 6 passes heard speech
confirmed, source seconds: 29.54-32.94 Бегать начинаешь вроде неплохо
passes (words outside the range in parentheses):
  raw +0.3s: Двигать начинаешь? Вроде неплохо.
  denoised +0.3s: Бегать начинаешь? Вроде неплохо.
  speech band +0.3s: (А) бегать начинаешь? Вроде неплохо.
  raw +2.5s: (тяжело с утра лень какая-то) бегать начинаешь как вроде неплохо (приходите на тренировки)
  denoised +2.5s: (О, тяжело с утра, обедень какая-то, да?) Бегать начинаешь? Как-то вроде неплохо. (Кайф, приходите на тренировки.)
  speech band +2.5s: (Тяжело, тяжело с утра, лень какая-то,) да? Бегать начинаешь, вроде и неплохо. (По-кайфу, приходите на тренировки.)
Caption the confirmed words in this order: no rewording, nothing added. Leave out (? ...), a word most passes did not hear; the words around it may be joined. …
```

Here "А" starts before 29.4 and is left out: give the line about 0.5 s more on both sides.

- Plain word: confirmed. `word{5 of 6}`: confirmed, but one pass heard another word. `word{3 of 6}`: thin support, the other passes heard no speech.
- `[? a 3 | b 2 | (nothing) 1]`: unknown, with the passes per reading; "(nothing) 1" is a pass without a word there and counts as differing. It breaks the line: a caption takes an unbroken run of confirmed words on one side of it. `(? a 1)`: a word most passes do not have; it is left out and the words around it may be joined.
- `confirmed, source seconds:` lists those runs with their times, separated by `|`; the times of single words are in `structuredContent.slots`.
- A check or a transcription may first wait for another process's run of the speech model (one at a time on the machine). Read-only calls are still answered meanwhile; `eval` and `tx` wait behind it. Cancelling the call ends the wait.
- `NO SPEECH`: no pass heard a word. `(only invented words, dropped)`: a pass whose words were all removed as inventions.
- `the ordinary transcript … says:` appears when a cached transcript has other words.

`structuredContent`: `reading`, `confirmed`, `unconfirmed`, `thin`, `heard` (passes that heard speech), `slots[]` (`start`, `end`, `confirmed` or null, `agreed`, `heard` (passes with a vote), `thin`, `variants[]`), `passes[]` with `words` and `dropped`, `transcript` when it differs. Times are source seconds. The range is 0.2 to 25 s, inside the sound. The result is cached; a check runs beside other reads, can be cancelled, and neither needs nor makes a transcript. `verify` with another `q` is an error.

### watch `{target, mode?, from?, to?, n?, size?, times?, format?}`
Returns standard image content blocks (`{"type":"image","data":<base64>,"mimeType":"image/jpeg"}`) plus a text mapping and `structuredContent.frames[]` (`i`, source/clip/timeline times, shot, item).
- `target`: asset id, clip id, `"effect:NAME"` or `"timeline"`. A drawn asset, or a clip of one, is drawn directly, as renders draw it, on neutral grey where it is transparent: the header says `card (drawing: card.svg) 00:00.000-00:02.000 sheet, drawn on grey`, each frame is captioned `d1 frame 6` (`frame 6` when the asset itself is watched), and `structuredContent.frames[]` has `drawing` and `frame`; it has no sound, so `mode="audio"` is an error. `"effect:NAME"` shows a definition by itself, the quick way to look at an effect while writing it: three seconds with its default values, over a neutral picture of grey squares when it treats a picture, otherwise on grey (`effect:tint (tint(color="#1060ff", amount=0.3) over a neutral picture) 00:00.000-00:03.000 sheet, drawn on grey`); frames are captioned `frame N` and carry `effect` instead of `drawing`, and a parameter without a default is an error that names it. A clip of footage with effects is shown alone with them, without a render, as renders paint it: on V1 fitted into the frame, on V2..V9 cropped and fitted, with transparency on grey. The timeline's scale, position, opacity and fades are not in it, and the reply says so (`target="timeline"` shows them). The header names the effects and the track (`a with its effects (marked) as on V1 00:00.000-00:01.000 frames`; `pip with its effects (marked) as on V2 …, drawn on grey`). Times are the clip's, from its first frame (they differ from offsets in the source only when its speed is not 1); each caption also gives the source time for `trim()` and the clip's frame (`#1 a +00:00.500 | red 00:01.500 frame 15`), and `structuredContent.frames[]` has `clip`, `clip_offset`, `frame`, `source`, `src` and `src_s`. `mode="shots"` shows the source's shots within the clip, `mode="audio"` the source's sound; frames are read from the source's proxy when it holds what they show. For the timeline, frames come from a real preview render of the current state: only what is watched is rendered — a timeline of up to 20 s whole, otherwise one range when the frames are close together and one frame per pick when they are not — and cached by content; `mode="audio"` renders the requested range.
- `mode`: `sheet` (n frames, default 12, max 48), `shots` (asset: one frame per detected shot, analyzing on first use; timeline: one frame per item; a drawing or `effect:NAME` has no shots: an error that names `sheet`), `frames` (`times`, up to 8 separate large frames, for more a sheet; `size` is a frame's longer side, up to 1280, in a sheet 96 to 640), `audio` (waveform image + peak/RMS/LUFS/silences, plus transcript lines when the source is transcribed; on the timeline it analyzes the rendered mix and shows the V1 words at timeline times, naming the clips of the range that are not transcribed).
- Times are strings (`"12.4s"`, `"01:15.5"`, `"48f"`) or numbers (seconds).

### tx `{action, name?, path?}`
`checkpoint` / `rollback` (name) · `undo` · `redo` · `save` / `open` (path) · `new` · `status`. Rollback restores project state only; files already exported are not touched. With a project file, undo/redo history and checkpoints are kept next to it (`<file>.history/`, PROJECT_FORMAT.md) and come back when the file is opened again, also by a restarted server.

### export `{kind?=final, out?, from?, to?}`
`final` (requires `out`, project resolution, quality encode), `preview` (640 px, fast; default path in the cache; rendered in content-defined parts that are reused from `<cache>/parts` when unchanged — the report says how many), `project` (writes the `.cinecut` file), `subtitles` (writes the cues as SubRip or WebVTT by the extension of `out`; `from`/`to` shift them to the range start), `otio`, `edl`, `fcpxml` (write the timeline as OpenTimelineIO JSON, a CMX3600 EDL or FCPXML 1.10; `out` with that extension; see [Interchange](#interchange)). Drawings and clips with effects are computed by Cinecut frame by frame before the FFmpeg run, the same in previews and exports ([ARCHITECTURE.md](ARCHITECTURE.md#painted-pictures)). Before a render, flashes of drawings and effects are judged: `FLASHING` is a warning, so the export goes on and its reply lists them. Every render is verified; the reply includes frames, duration, audio rate, size and time. With `project(loudness=...)` it also reports the measured loudness, sample peak and applied gain (`loudness -14.0 LUFS, peak -7.6 dBFS (gain +7.5 dB, limit -1 dBFS)`; `structuredContent` has `loudness`, `peak_db`, `gain_db`).

## Interchange

`export kind=otio` writes an OpenTimelineIO `Timeline.1` (the `.otio` JSON format), checked to load with the `opentimelineio` Python package (same duration as the Cinecut timeline):

- V1 (nested sequences expanded) is a video track of clips and gaps at the project frame rate; each clip references its file (`ExternalReference`, `file://` URL) with its source range.
- A dissolve becomes an `SMPTE_Dissolve` transition centred on a cut placed `floor(d/2)` frames into Cinecut's overlap (`in_offset = floor(d/2)`, `out_offset = d − floor(d/2)`), so the blended frames are the same.
- Overlay tracks V2..V9 and audio tracks A2..A9 become video/audio tracks with gaps between their positioned items; timeline markers become `Marker.2` on the top-level stack.
- Speed becomes a `LinearTimeWarp` effect (the clip's source range duration is its timeline length). A drawn clip has no file: its media reference is a `GeneratorReference.1` of kind `cinecut.drawing`, with the drawing's values as `parameters` (times in seconds, pictures and fonts by path) and what it draws in `metadata.cinecut` (`asset`, and `svg`: the file or `inline`, or `effect`); this reference has not been read back with `opentimelineio`. Losses: fades, gain, mute, transforms, keyframes, grades/LUTs and effects (`fx`, as the project stores them) are only in each clip's `metadata.cinecut` (the whole frame's look in the timeline's); titles in the timeline's `metadata.cinecut`; subtitles only as a cue count; loudness targets are not exported.

`export kind=edl` writes a CMX3600 EDL (checked with OTIO's `cmx_3600` reader: the same events and the same V duration):

- V1 events (`B` when the source has sound, `V` otherwise), cuts as `C`; a dissolve as a two-line event — the outgoing clip held from where the dissolve starts (zero length) and the incoming clip with `D <frames>`, so the frames blended are Cinecut's; gaps are jumps in record time. A2 items as `A2` events; sped clips get an `M2` line (source frames per second).
- Non-drop-frame timecode at the project rate rounded to an integer (29.97 counts as 30), record side from 01:00:00:00; reel `AX` with `* FROM CLIP NAME: file`.
- A drawn clip uses the black reel `BL` with a comment `* CINECUT DRAWING: d1 (card.svg)`; each effect on a clip is a comment `* CINECUT EFFECT: tint(amount=0.2)`.
- Losses: overlay tracks, titles, subtitles, fades, gain, transforms, keyframes, grades/LUTs and markers are not written.

`export kind=fcpxml` writes FCPXML 1.10 (read back with `otio-fcpx-xml-adapter`: the same durations and lanes; not opened in Final Cut Pro):

- V1 is the primary storyline of `asset-clip`s and `gap`s; a dissolve is a `Cross Dissolve` transition centred on the cut, as in the OTIO export. Overlay tracks V2..V9 are connected clips on lanes 1..8, A2 items on lane −1 (`audioRole="music"`), attached to the storyline element under their start; markers go into the element that contains them; speed is a two-point linear `timeMap`. Times are exact rational seconds.
- A drawn clip has no file: on V1 a gap of its length stands for it, with a note naming the drawing; on other tracks it is left out and named in a note on the storyline element under its start. A clip's effects are named in a note on it (`Cinecut effects: tint(amount=0.2)`).
- Losses: fades, gain, transforms, keyframes, grades/LUTs, effects, drawings, titles and subtitles.

The CLI picks the kind by extension: `cinecut-core export edit.cinecut --out cut.otio` (also `.edl`, `.fcpxml`, `.srt`, `.vtt`).

## Example session

See [DEMO.md](DEMO.md) and `scripts/mcp_call.py`.
