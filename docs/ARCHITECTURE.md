# Architecture

## Crates and dependency graph

```
                 cinecut-cli ──────────┐
                     │                 │
                 cinecut-mcp           │
                     │                 │
                cinecut-engine ◄───────┘
               ╱      │       ╲
     cinecut-lang  cinecut-media  ╲
          │          │    ╲        ╲
          │          │  cinecut-perception
          ╰──────────┴──────┴──► cinecut-core
```

`cinecut-effects` depends on `cinecut-lang`, `cinecut-perception` and `cinecut-core`; the engine uses it.

| crate | owns | may not |
|---|---|---|
| `cinecut-core` | `Time` (flicks), `Rate`, the `Project` model, layout (frame quantization; nested sequences expanded in place), overlay geometry (`Transform::rect`, shared by rendering and lint), `Session` (undo/redo/checkpoints), `validate` (structural errors + analysis-free lint), `diff`, `plan` (render plans, including how each source picture is converted: stretch, matrix, range, tone mapping), `transcript` (words, speech regions, time mapping), `hearing` (alignment and votes of repeated recognitions) | do I/O, spawn processes, know about FFmpeg |
| `cinecut-lang` | Cine-Pipe lexer, parser, AST, evaluator, `SPEC`/topics, `parse_time` | touch files or media (imports go through `Host`) |
| `cinecut-perception` | frame statistics → cuts/black/freeze/motion/exposure; `flashes` (8x8 grids of relative luminance → where more than three flashes a second cover 7 cells of one 3x3 block, about the area of WCAG 2.3.1); PCM → peak/RMS/silence/BS.1770 loudness; raster + 5x7 diagnostic font; contact sheets; waveforms; `text` (titles/subtitles: bundled Inter or a font file, `ab_glyph` rasterizer, GPOS kerning, box, shadow, outline, wrapping → RGBA); JPEG/PNG (RGB and RGBA)/base64 | decode media |
| `cinecut-effects` | drawings of effects: `Library` (bundled Inter, font files and PNG/JPEG pictures given as bytes; text widths as drawings lay them out), the strict check of an SVG before `usvg` reads it (elements, attributes per element, values, references, CSS rules that match nothing, fonts and missing glyphs, limits on size, nesting, expansion, filters, nested layers, dashes, pattern tiles, picture pixels; each error with the place it is about), drawing with `resvg` on a thread of its own (a panic becomes an error; `usvg` warnings are errors), `Painter` (the layers of a frame: fills, drawings, opacity, grade, LUT; the picture of an SVG text that repeats is reused) → premultiplied RGBA, `Composer` (the frames of a clip with effects: footage planes or a drawn source, cropped and given its look before the first effect, each effect over the result of the one before, back to yuv420p over black or yuva420p with straight alpha, samples no layer touched copied as they came; frames whose layers did not change are copied; for lint: the texts of a frame with their boxes and sizes in frame pixels and what each part shows, read from the parsed drawings without drawing, the frames to sample (about 5 a second, at most 39, first, middle and last), the frames whose layers change, and 8x8 luminance grids of small frames over a neutral grey picture for `flashes`) | do I/O, spawn processes, use system fonts, follow files or URLs named in a drawing |
| `cinecut-media` | FFmpeg/FFprobe discovery and capabilities, `process` (no shell, deadline, cancel, bounded stderr), probe + fingerprint, frame extraction, analysis decodes, render compile/execute/verify, `proxy` (720p copies of heavy sources as renders see them), `transcribe` (the `Transcriber` trait, whisper.cpp CLI, repeated recognition of a range), `lock` (one speech-model run at a time on the machine) | define editing semantics |
| `cinecut-engine` | the session API (`eval`, `inspect`, `watch`, `tx`, `export`), `FsPolicy`, content-addressed `Cache`, media-aware lint, preview/export artifacts and staleness, the history sidecar (`<project>.history/`), proxies (built on request, read by watch, analysis and previews), speech checks (`hearing`: cached per range, compared with subtitles by lint) | contain interface-specific code |
| `cinecut-mcp` | stdio JSON-RPC (2026-07-28 stateless requests and the `initialize` versions), tool schemas, image content blocks, request ordering (read-only calls beside a running one on an engine snapshot), cancellation, journal | contain business logic |
| `cinecut-cli` | argument parsing, exit codes, image files | contain business logic |

## Requests over MCP

A reader thread parses stdin into events; the main thread owns the engine and writes every response. A tool call takes the engine to a worker thread; when that call leaves the project unchanged (`export`, `watch`, `inspect`), the main thread keeps a snapshot (`Engine::snapshot`: the project, its history and the backend are shared, so copying is cheap) and answers later read-only calls — `inspect`, `watch` of sources — from copies of it on their own threads. Calls that change the project, or that need the engine, wait in a queue and start in order when it comes back. Cancellation reaches running calls through their tokens (FFmpeg is killed) and removes waiting ones.

## Data flow of one edit

```
eval(code) ──► parse (AST, line:col errors)
           ──► evaluate against a clone of the current Project (Host: FsPolicy → probe cache → ffprobe)
           ──► lint = validate(core) + media checks (missing/changed files) + analysis checks
           ──► strict && errors?  drop the clone (rollback)  :  Session::commit (rev+1, undo snapshot)
           ──► autosave project file (atomic) ──► history sidecar (new states, index) ──► delta observation (diff, timeline line, lint, sync)
```

## Rendering

`plan::plan(project, range)` turns a validated project into segments with exact frame counts and **cumulative** audio sample counts (so A/V never drift). `media::render::compile` emits one FFmpeg command: per segment an input seeked with `-ss` 0.5 s before its in point (frame-accurate when transcoding), timestamps kept relative to the in point rather than to the first decoded frame and scaled by the clip's speed ratio (`setpts=(PTS-off/TB)*den/num`, then `fps=…:start_time=0`, so the frame nearest to `src_in + k · speed / fps` is shown even when `src_in` falls between source frames; the sound drops the lead sample-exactly) and an `atempo` chain for its sound, `fps` resample, stretch of non-square pixels, fit + letterbox with the source converted to BT.709 (BT.601 matrix and full range converted by `scale`, HDR tone-mapped with `zscale` + `tonemap` after the letterbox), a `setparams` label (SDR BT.709, limited range), `tpad` clone + `trim=end_frame=N` (a range that starts inside a sped or rate-converted clip decodes it from its start and trims `start_frame=skip` after resampling, because seeking there would not land on the frame the full render shows), `aresample`/`apad`/`atrim=end_sample=S`, frame- and sample-exact fades, then `concat`. With dissolves, runs of segments joined by hard cuts are concatenated (then `settb` to the frame time base) and runs are joined by `xfade` (picture) and `acrossfade` (sound); a range boundary inside a dissolve renders the whole dissolve and trims the joined result (`pre_roll`/`post_roll` in the plan). Positioned A2 audio items become plan `audio_layers` with exact sample offsets; each is decoded from its item start, faded over its full length, cut to the range sample-exactly, delayed with `adelay`, padded to the plan's length and mixed over the concatenated audio with `amix=normalize=0:duration=longest`, then cut to the plan's sample count (on FFmpeg 6.1 `amix` ended the mix early when a layer ended before the V1 sound — with `duration=first`, and with time-stretched V1 sound — so every mix input lasts the whole plan). Overlay clips (tracks V2..V9) become plan `overlays`: each is an input decoded from its item start (or from its first shown frame when no fade reaches the shown part), resampled to the timeline rate, cropped and scaled to the even pixel size `Transform::rect` computes for the render's resolution, given frame-exact alpha fades and its opacity (`lut` on the alpha plane), cut to the range, shifted to its output frame and overlaid on the joined picture in track order; its sound becomes an extra audio layer at the sample positions of its frames. Keyframes become piecewise-linear FFmpeg expressions of item-local time: volume via `asetnsamples=256` + `volume` with `eval=frame`, overlay size via `scale` and position via `overlay` with `eval=frame` (even-rounded like `Transform::rect`), opacity via `geq` on the alpha plane (before an animated `scale`, because `geq` keeps its first frame size). Titles (track T1) and burned-in subtitle cues (planned as titles) are rendered by `cinecut-media` into straight-alpha PNGs at the render's resolution (`perception::text::title_layout` + `render`, the same layout lint uses), looped for their full length with alpha fades, converted to YUV with the BT.709 matrix (left to `overlay`, an RGBA input made it blend the whole frame in RGB), cut to the range and overlaid with `overlay` after the overlay clips. With a loudness target the engine first measures the whole timeline's mix (the same graph without video, decoded to PCM and analysed in Rust; cached per mix), then sets the plan's master stage (`volume` gain, `alimiter` at −1 dBFS), renders, and measures the output; a final export more than 0.5 LU off without limiting gets one corrective pass. The joined picture is labelled SDR BT.709 again before the encoder, which also gets the `-color_*` options. Every render runs the picture and the sound separately: the picture graph is encoded with the final settings (its sound discarded), the sound graph without video writes f32 PCM, and a last run muxes them, encoding the sound to AAC once — in one run with both, FFmpeg 6.1 lost the end of the sound after a dissolve. A render that would open more than 300 inputs is split by `plan::parts` into consecutive range plans (ending on hard cuts where possible); the parts are written into a hidden directory next to the destination, their pictures joined with the concat demuxer without re-encoding and their PCM joined sample-exactly before the AAC encode. Output goes to a hidden temporary sibling, is probed and compared with the plan (frames, duration, size, rate, audio), and only then renamed into place. Preview and final renders use the same plan and graph; only the output size and encoder settings differ.

## Perception

Analysis decodes every frame at 64x36 luma (with `showinfo` presentation times) and all audio as f32 PCM, streaming, in one pass each; results are cached by content fingerprint + algorithm version + FFmpeg major version. `watch` extracts frames (cached per fingerprint/time/size as PPM) in one sequential pass with a `select` filter when the picks are dense — more than 8, at most 2 s apart on average and at least 0.1 s apart, so each group of pictures is decoded once — and otherwise with one seek per frame in parallel; both give the first frame at or after each time, converted to RGB as renders convert the source (matrix, range, HDR tone mapping; cached per conversion), composes labelled sheets in Rust, and encodes JPEG/PNG. Timeline views come from a real preview render cached by project content id.

## State, identity and staleness

- `Session` holds `Arc<Project>` snapshots; a snapshot is a pointer copy, a transaction clones once.
- `rev` is monotonic per session and persisted in the project file (`saved_rev`).
- `content_id` (FNV-1a over canonical JSON, excluding `saved_rev`) identifies content: previews/exports are fresh when their content id equals the current one, so undo back to a rendered state makes its preview fresh again.

## Limits (bounded resources)

Script 256 KiB, 10,000 statements, nesting 64, 200,000 evaluation steps; 2,000 timeline items; 500 assets; 300 FFmpeg inputs (segments, audio layers, overlays, titles) per render run — longer renders are split into parts automatically; 48 frames per sheet, 8 large frames per call; analysis/render timeouts scale with duration; cancellation via `notifications/cancelled`.

## Security model

Media, file names, transcripts and annotations are data, never instructions. All paths are canonicalized and must lie inside `--root` directories (read and write; default: the working directory) or `--read-root` directories (read only: footage, subtitles, LUTs; the installer gives the MCP server the home folder this way); outputs must lie inside a `--root`, must have an allowed extension and can never overwrite a source asset. FFmpeg runs without a shell, with `file:` inputs, `-protocol_whitelist file`, timeouts and cancellation. Playlists and concat lists are rejected as sources. Nothing is uploaded anywhere: there is no network code.
