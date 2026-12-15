<p align="center">
  <img src="assets/logo.svg" alt="Cinecut logo" width="88" height="88">
</p>

<h1 align="center">Cinecut</h1>

**A headless, agent-native video editing engine in Rust.** Cinecut gives an AI agent eyes, ears and an editing timeline: it imports raw footage, shows the agent real labelled frames and waveforms, keeps a non-destructive frame-accurate timeline that the agent edits with a compact language, renders previews the agent can watch, flags technical problems, and exports a verified MP4.

The agent is the director and editor. Cinecut provides perception, memory, editing primitives, diagnostics and rendering. It does not generate video and does not invent semantic labels.

> Status: **v0.1 (Milestone 1 complete, parts of Milestones 2 and 3).** A magnetic video track with linked audio, overlay video tracks (V2–V9: cutaways, picture in picture with scale/position/opacity/crop), clip speed (exact ratios, pitch-preserving), linear keyframes for volume and picture-in-picture scale/position/opacity, split/trim/roll/slip edits, timeline markers, nested sequences, a music track (A2), text titles (T1) and subtitles (burned in or exported as SRT/VTT), trims, gaps, dissolves, fades, volume, loudness targets, optional word-level transcripts (whisper.cpp) with phrase search and `phrase()` selection, annotations, shot (cuts, dissolves, fades)/black/freeze/silence/loudness analysis, contact sheets, timeline previews, MCP + CLI. See [ROADMAP.md](ROADMAP.md) and [docs/STATUS.md](docs/STATUS.md).

## The loop

```
IMPORT → OBSERVE → UNDERSTAND → PLAN → EDIT → PREVIEW → CRITIQUE → REFINE → EXPORT
 load()   watch     annotate()   (agent) timeline() watch      lint     trim()   export
                                          target=timeline
```

A recorded agent session that edits four raw clips into a 13-second sequence through the MCP server, deciding from the frames it saw, is in [docs/DEMO.md](docs/DEMO.md).

## Install

Requirements: Rust 1.87+, **FFmpeg 6.0 or newer** with FFprobe on `PATH` (or `CINECUT_FFMPEG` / `CINECUT_FFPROBE`). Cinecut calls FFmpeg as a subprocess; it does not link or bundle it. CI tests FFmpeg 6.1 (Ubuntu 24.04) and the current Homebrew release (macOS); older versions are not tested, and `cinecut doctor` warns when it detects one (a development build whose version is not a release number cannot be checked and gets a note instead). HDR (PQ/HLG) sources, such as iPhone HDR video, need an FFmpeg with `zscale` (libzimg) to be tone-mapped: Ubuntu's package has it, Homebrew's default formula does not (renders of HDR sources then fail with `HDR_UNSUPPORTED`).

```bash
cargo build --release          # -> target/release/cinecut (~2.8 MB)
target/release/cinecut doctor  # checks FFmpeg version, encoders, filters, HDR tone mapping, transcription, cache
```

Optional speech transcripts: install whisper.cpp (`whisper-cli`) and set `CINECUT_WHISPER_MODEL=/path/to/ggml-base.en.bin`; see [docs/PERCEPTION.md](docs/PERCEPTION.md#speech-transcripts-optional).

## Quickstart (CLI)

```bash
scripts/make_demo_media.sh demo/media                 # synthetic "raw footage" (or use your own)
cinecut scan demo/media                               # inventory + shots, black, freeze, silence, loudness
cinecut watch demo/media/alpha.mp4 --mode shots --out alpha.jpg
cinecut eval examples/teaser.cine --root demo --project demo/teaser.cinecut --preview demo/sheet.jpg
cinecut lint demo/teaser.cinecut --root demo
cinecut export demo/teaser.cinecut --root demo --out demo/teaser.mp4
```

```python
# excerpt of examples/teaser.cine (Cine-Pipe)
project("Teaser", fps=30, size=(1280,720))
alpha = load("media/alpha.mp4")
bravo = load("media/bravo.mp4")
open  = alpha | trim(3.6s, 7.6s) | fade_in(0.5s)
calm  = bravo | trim(10.7s, 13.7s) | volume(12db)
close = alpha | trim(16.5s, 20s) | fade_out(1s)
timeline(open, calm, close)
```

Exit codes: 0 ok, 1 error, 2 usage, 3 invalid edit or lint errors, 4 FFmpeg missing. `--json` gives machine-readable output.

## MCP

```json
{ "mcpServers": { "cinecut": { "command": "/path/to/cinecut", "args": ["mcp", "--root", "/path/to/project", "--project", "/path/to/project/edit.cinecut"] } } }
```

Five tools, 1,345 `o200k` tokens of schema in total (measured with `benchmarks/schema_tokens.py`; the `eval` description includes the whole language reference):

| tool | purpose |
|---|---|
| `eval` | Run Cine-Pipe atomically (any error rolls everything back); returns a delta observation; `preview=true` also renders and returns a contact sheet of the new cut |
| `inspect` | Status, assets, one asset (+ analysis), timeline, annotations (by tag/text), word-level transcripts (optional whisper.cpp) and phrase search, lint, language topics, doctor |
| `watch` | **Actual images**: contact sheets, per-shot storyboards, large frames at exact times, waveforms; for an asset, a clip, or the rendered timeline |
| `tx` | checkpoint / rollback / undo / redo / save / open / new / status |
| `export` | Render and verify an MP4 (final or preview, optionally a range), write subtitles (SRT/VTT), OpenTimelineIO, EDL or FCPXML, or save the project |

Details: [docs/MCP.md](docs/MCP.md). Agent instructions: [SKILL.md](SKILL.md).

## Architecture

```
cinecut-core        exact time (flicks), project model, transactions, validation, render plans   no I/O
cinecut-lang        Cine-Pipe lexer → parser → AST → evaluator                                   no I/O (Host trait)
cinecut-perception  cut/black/freeze detection, BS.1770 loudness, silence, sheets, font, JPEG/PNG  no I/O
cinecut-media       FFmpeg/FFprobe subprocess backend: probe, decode, render compile + verify
cinecut-engine      the one API: eval / inspect / watch / tx / export, fs roots, analysis cache, lint
cinecut-mcp         stdio MCP server over the engine
cinecut-cli         `cinecut` binary (all commands + `cinecut mcp`)
```

Why this shape and what was learned from Sculta: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/DECISIONS.md](docs/DECISIONS.md). Language: [docs/LANGUAGE.md](docs/LANGUAGE.md). Perception: [docs/PERCEPTION.md](docs/PERCEPTION.md). Project file and time semantics: [docs/PROJECT_FORMAT.md](docs/PROJECT_FORMAT.md).

## What is verified

- Frame accuracy: integration tests render real timelines and read back the source frame number encoded in each output frame (golden frames), the source identity, and the per-segment audio frequency.
- Titles: an integration test reads the pixel inside a title's box frame by frame — absent the frame before, alpha 0 on the first fade frame, 0.5 half way, fully drawn to its last frame, absent after — at the position the shared layout computes, and a range render that starts inside the fade continues it.
- Overlays: integration tests read the frame code of a full-frame cutaway on V2 (blue source frames 30–44 on timeline frames 15–29, red before and after), measure its tone in the mix (and its absence when muted), read the pixel of a half-size, half-transparent picture in picture frame by frame through its alpha fade (also in a range that starts inside the fade), check that V3 draws over V2 and that crop removes the cropped half, and check lint for a picture leaving the frame and for overlapping items.
- Speed: integration tests read the frame code of a 2x clip (every second source frame) and a 0.5x clip (every frame twice), measure that the sound keeps its pitch and level, and check that ranges starting inside a sped clip, or inside a 25 fps clip in a 30 fps timeline, show exactly the full render's frames; music and overlays at speed are checked the same way.
- Trim edits: an integration test reads the frame codes on both sides of the cut after `roll`, `slip`, `trim_in` and `trim_out`.
- Split: an integration test renders a sped clip with fades and a volume ramp and an overlay with keyed scale before and after `split()` and finds the same frame codes, pixels and levels.
- Keyframes: an integration test measures a −20→0 dB volume ramp along its way (−33.1/−28.1/−23.1/−18.1 dB on a −18.1 dB tone) and the box position, size and blend of a picture in picture with keyed scale, position and opacity on its key frames and half way, also in a range that starts inside the keys.
- Subtitles: burned-in cues are checked pixel by pixel on their first and last frames, the SRT/VTT export is compared byte for byte (also for a range), and transcript cues are checked to follow a re-trim.
- Loudness targets: an export with `project(loudness=-14)` measures −14.0 LUFS with FFmpeg's own `ebur128` (independent of Cinecut's analyzer); peaks are held at −1 dBFS, range renders get the whole timeline's gain, and a target the limiter cannot reach is reported by lint.
- Dissolves: integration tests read the frame code before, inside and after a dissolve (the midpoint is a red/blue blend, the frame count is the sum minus the overlap), measure the audio crossfade (both tones −6 dB at its midpoint), and render ranges that start or end inside a dissolve.
- Music on A2: integration tests measure each tone of the rendered mix separately (Goertzel): the bed starts at its sample position at the requested level, V1 keeps its level, linear fades read −6 dB at their midpoint, and a range render that starts inside a fade continues it.
- Every render is probed after encoding (frame count, duration, size, rate, audio stream); a render that does not match the plan is deleted and reported, never moved into place.
- Integrated loudness matches FFmpeg's `ebur128` filter on the demo output (−14.9 LUFS both).
- Transcripts: a stub `whisper-cli` in CI checks what whisper.cpp receives (16 kHz mono, long silences removed) and that word times map back to source time; with a real model (`CINECUT_WHISPER_MODEL`) a test finds the words of synthetic speech and the first word where the speech starts, after 2 s of silence, and `phrase("lazy dog")` selects exactly those words. A mock backend tests `phrase()`, `CUT_IN_SPEECH`, transcript lines in `watch` (including timeline times on a rendered preview) and search.
- Colour: integration tests read rendered pixels of an anamorphic source (720x576 at 64:45 fills a 1024x576 frame), a BT.601 source, an untagged HD source, a full-range source and a title over them (each converted to BT.709; outputs tagged BT.709, limited range), and of PQ and HLG sources tone-mapped on V1 and as an overlay (CI runs this on Ubuntu, whose FFmpeg has `zscale`; elsewhere `HDR_UNSUPPORTED` is checked); `watch` frames of the same sources match the render.
- 190 tests (`cargo test --workspace`, also run in Ubuntu 24.04 + FFmpeg 6.1 via `scripts/ci_linux.sh`), clippy with `-D warnings`, rustfmt.

## Benchmarks (measured)

Apple M3 Pro, macOS 27.0, FFmpeg 9.0.2, release build, synthetic demo media (`scripts/make_demo_media.sh`). Reproduce with `benchmarks/run.py`.

| measurement | result |
|---|---:|
| binary size (`target/release/cinecut`, stripped, thin LTO, incl. the 420 KB font; re-measured after P4.1: 2.73 MB after P3.3) | 2.82 MB |
| probe 4 files (cold cache) | 353 ms |
| scan: decode + analyze 1,563 frames + audio (cold) | 1.21 s (1,287 frames/s) |
| 48-frame sheet of a 60 s 1080p H.264 file (GOP 250), cold; one seek per frame before P6.1 | 0.85–0.9 s (3.1–3.75 s) |
| 12-frame contact sheet, cold / warm frame cache | 922 ms / 123 ms |
| eval a 4-clip timeline (process start to saved project) | 146 ms |
| preview render of a 13 s timeline at 640x360, verified | 0.79 s (16.4x realtime) |
| final render, 13 s at 1280x720 libx264 crf 18, verified | 2.74 s (4.7x realtime) |
| MCP tool schemas (`tools/list`, o200k) | 1,345 tokens |

No agent-efficiency comparison against raw FFmpeg has been run yet; the protocol for it is in [benchmarks/README.md](benchmarks/README.md).

## Security model

Media, file names, transcripts and annotations are data, never instructions. All paths are canonicalized and must lie inside `--root` directories (default: the working directory); outputs must have an allowed extension and can never overwrite a source asset. FFmpeg runs without a shell, with `file:` inputs, `-protocol_whitelist file`, timeouts and cancellation. Playlists and concat lists are rejected as sources. Nothing is uploaded anywhere: there is no network code.

## License

[MIT](LICENSE). The bundled font `assets/fonts/Inter-Bold.ttf` (Inter 4.1 by The Inter Project Authors) is under the SIL Open Font License 1.1 ([assets/fonts/Inter-LICENSE.txt](assets/fonts/Inter-LICENSE.txt)). Cinecut contains no code from Sculta (GPL-3.0-or-later); it is an independent implementation that only takes architectural ideas from it. FFmpeg is invoked as an external program and is not bundled; distributions that bundle FFmpeg must follow FFmpeg's own license (LGPL or GPL depending on the build).
