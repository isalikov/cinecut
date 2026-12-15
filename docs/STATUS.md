# Development status

_Last updated: 2026-12-15._ The forward plan with every remaining item, its design and its
acceptance criteria is **[docs/PLAN.md](PLAN.md)** — start there.

## Done
- All seven crates implemented and tested (unit, parser, timeline invariants, rounding, transactions, serialization, FFmpeg integration with golden frames and audio, MCP protocol over stdio including cancellation, CLI exit codes and paths).
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release` pass on macOS 27 / Rust 1.100.1 / FFmpeg 9.0.2 and in Ubuntu 24.04 / FFmpeg 6.1 (`scripts/ci_linux.sh`).
- Milestone 1 complete; most of Milestone 2 (see ROADMAP.md).
- Agent session over MCP recorded in docs/DEMO.md; measured benchmarks in README.md and benchmarks/README.md.
- Repository: branch `master`, MIT license.

## Recently done
- P0.1: the process runner kills the whole process group and never blocks on pipes held by grandchildren (Linux CI failure: dash forks the last command of `sh -c`).
- P0.2: minimum supported FFmpeg is 6.0 (README); `cinecut doctor` / `inspect q=doctor` warn below it and note development builds that cannot be checked.
- P1.1: music/ambience bed on track A2 — `music(source, at=, volume=-18db, fade_in=, fade_out=)`, `remove_music()`; positioned, sample-accurate, mixed under V1 with `amix` (no normalization); fades keep their shape in range renders. Integration tests measure the tones of the rendered mix (Goertzel). MCP schema 1,089 o200k tokens (`benchmarks/schema_tokens.py`). On FFmpeg 6.1 `amix duration=first` truncated the mix, so the graph uses `duration=longest` + `atrim`.
- P1.2: `dissolve(d)` between V1 clips — the clips overlap by d (timeline d shorter), picture `xfade`, sound `acrossfade`, both exact; range renders never cut a dissolve (whole dissolve rendered, then trimmed). Rules `BAD_TRANSITION`, `TRANSITION_TOO_LONG` (no handles needed in the overlap model, D12). MCP schema 1,110 o200k tokens.
- P1.3: `project(loudness=-14)` — one gain from the measured mix of the whole timeline (cached), `alimiter` at −1 dBFS, applied to every render; exports are measured and reported (FFmpeg `ebur128` agrees within ±0.5 LU); one corrective pass when the encode misses without limiting; `LOUDNESS_OFF_TARGET` when the limiter caps the mix. MCP schema 1,115 o200k tokens.
- P2.1: optional transcription — `Transcriber` trait, whisper.cpp CLI backend (`CINECUT_WHISPER_MODEL`), measured silence ≥ 1 s removed before transcription (whisper otherwise anchored the first word at 0 after silence), cache per source + model, `doctor` line, `inspect q=transcript id= from= to=`. Real test with whisper.cpp 1.9.6 / `ggml-tiny.en` passes locally (gated); CI uses a stub `whisper-cli`. MCP schema 1,153 o200k tokens.
- P2.2: `phrase("text", n=, pad=)` clips from spoken words, `inspect q=search` (transcripts with V1 places + annotations), transcript lines in `watch mode=audio` (source and timeline time), lint `CUT_IN_SPEECH`; all read cached transcripts only. MCP schema 1,198 o200k tokens.
- P3.1: text rasterizer in `cinecut-perception::text` — bundled Inter 4.1 Bold (OFL, `assets/fonts/`), `ab_glyph` + GPOS pair kerning via `ttf-parser`, outline, box, alignment, wrapping, missing-glyph report, RGBA PNG (`encode::png_rgba`). Release binary re-measured: 2.00 MB (the rasterizer is not linked until titles use it).
- P3.2: titles on track T1 — `title(...)`/`remove_title()`, rendered per render size with the bundled font and overlaid after the join with frame-exact alpha fades (ranges continue them); lint `TEXT_OUTSIDE_SAFE_AREA`, `TEXT_TOO_SMALL`, `TEXT_MISSING_GLYPHS`. MCP schema 1,243 o200k tokens; release binary 2.63 MB.
- P3.3: subtitles — from `.srt`/`.vtt` files or transcripts (rebuilt after every eval, so they follow the cut), burned in through the title path or exported (`export kind=subtitles`, SRT/VTT, ranges), lint `SUBTITLE_OVERFLOW`. `SPEC` consolidated to 1,665 of 1,700 bytes. MCP schema 1,252 o200k tokens.
- P4.1: overlay video tracks V2–V9 — `place(source, at=, track=)`, `| transform(scale=, pos=, opacity=, crop=)` (geometry relative to the fitted source, even pixels per render size, one function for render and lint), alpha fades, the clip's sound mixed (`| mute` for a silent cutaway), `remove(c)` for overlays; lint `VIDEO_OVERLAP`, `BAD_TRANSFORM`, `OVERLAY_OUTSIDE_FRAME`, `VIDEO_PAST_END`; observations, `inspect q=timeline` and `watch` labels show overlays. Decision D19. `SPEC` 1,691 of 1,700 bytes; MCP schema 1,293 o200k tokens; release binary 2.82 MB (2.73 MB after P3.3). 148 tests.
- P4.2: clip speed — `| speed(f)` as an exact ratio (0.1..10), frame count `round(src_len / speed · fps)` in integers, picture through `setpts` + `fps` (2x: every second frame; 0.5x: every frame twice), pitch-preserving `atempo` chain, on V1, overlays and A2; source↔timeline mapping scaled everywhere. Ranges that start inside a sped or rate-converted clip decode it from its start, which also fixed a v0.1 bug (ranges inside a 25 fps clip in a 30 fps timeline started one source frame late). Decision D20. `SPEC` 1,682 bytes; MCP schema 1,289 o200k tokens. 155 tests.
- P4.3: linear keyframes — `volume(keys=[(t, db)...])` on any clip, `transform(scale=/pos=/opacity=[(t, v)...])` on overlays; clip-local times; rendered as per-frame FFmpeg expressions (volume every 256 samples, `scale`/`overlay` `eval=frame`, opacity by `geq`); `BAD_KEYS`, `OVERLAY_OUTSIDE_FRAME` at key times. Decision D21. P4 is complete. `SPEC` 1,685 bytes; MCP schema 1,296 o200k tokens. 161 tests.
- P5.1: `split(c, at=)` into `c_a`/`c_b` on every track (fades to the outer ends, keyframes split), render-identical; inputs now seek 0.5 s early and are timed from the in point, so clips starting between source frames (sped or rate-converted) show the frames of the documented mapping. Topic `editing`, decision D22. `SPEC` 1,678 bytes; MCP schema 1,296 o200k tokens. 164 tests.
- P5.2: edits relative to the cut — `| trim_in(+d)`, `| trim_out(-d)` (timeline time; V1 ripples; keyframes stay with the material on head trims), `roll(a, b, d)`, `slip(c, d)`; unary `+` in the grammar. `SPEC` 1,688 bytes; MCP schema 1,307 o200k tokens. 167 tests.
- P5.3: timeline markers — `marker(t, "label")`, `marker("label", n=)` as a time anywhere, `remove_markers()`; shown in observations and `inspect q=timeline`, saved in the project; `BAD_MARKER`, `MARKER_PAST_END`. OTIO export comes with P7.1. `SPEC` 1,674 bytes; MCP schema 1,303 o200k tokens. 169 tests.
- P5.4: nested sequences — `s = sequence(...)` plays in place wherever V1 uses it, re-assigning changes every use, nesting up to 8 deep; layout and validation work on the expanded V1. Decision D23. P5 is complete. `SPEC` 1,688 bytes; MCP schema 1,310 o200k tokens. 172 tests green locally (FFmpeg 9.0.2) and in `scripts/ci_linux.sh` (Ubuntu 24.04, FFmpeg 6.1).

## Next
- Continue with docs/PLAN.md from P6.1 (one FFmpeg process per sheet: faster frame extraction, matters for real footage), then P6.2–P6.5. `SPEC` has 12 bytes left: consolidate before adding lines (move examples into topics).
- For the real whisper test: `brew install whisper-cpp`, download `ggml-tiny.en.bin`, set `CINECUT_WHISPER_MODEL`.

## Known limitations
- One magnetic video track with linked audio, overlay video tracks V2–V9 (no transform on V1 clips, no rotation or blend modes, no keyframed motion; each overlay is a render input) and one music track (A2: no overlapping beds, no ducking; the summed mix is limited only when a loudness target is set); dissolves only (no other transitions); titles and subtitles (one set; each cue is a render input, so very many cues need range renders); constant speed only (no ramps, no reverse); linear keyframes only (no easing, crop not animated); a range that starts inside a sped or rate-converted clip decodes that clip from its start.
- No color management (pixel values pass through; HDR sources are not tone-mapped).
- Anamorphic (non-square pixel) sources are scaled by storage size, not display aspect.
- Undo history and checkpoints are per session (the project file and revision number persist).
- Requests to the MCP server are serialized; cancellation works for running FFmpeg work.
- Frame extraction runs one FFmpeg process per frame (parallel, cached); fine for sheets, slow for hundreds of frames.
