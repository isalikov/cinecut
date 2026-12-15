# Implementation plan (v0.1)

The plan this release followed, in order. Each step ended with tests passing.

1. **Kernel** (`cinecut-core`): flicks + rational rates with ties-to-even rounding; project model with stable ids; magnetic V1 layout with frame quantization; structural validation and analysis-free lint; `Session` with `Arc` snapshots; diffs; render plans with cumulative sample counts.
2. **Language** (`cinecut-lang`): lexer with spans and pipe continuation; recursive-descent parser to an AST; evaluator over a working copy with a `Host` trait for imports and indexed analysis; error messages with carets and suggestions; compact `SPEC` + topics.
3. **Perception algorithms** (`cinecut-perception`): raster + bitmap font; contact sheets; JPEG/PNG; cut/black/freeze detection from frame statistics; audio windows, silence, clipping, BS.1770 loudness; waveforms.
4. **Media backend** (`cinecut-media`): safe process runner (deadline, cancel, stderr tail); capability detection; probe + fingerprint; frame extraction; analysis decodes; render compiler; post-render verification with atomic placement.
5. **Engine** (`cinecut-engine`): `eval/inspect/watch/tx/export`; filesystem roots; content-addressed cache; media-aware lint; preview/export staleness; autosave.
6. **Interfaces**: MCP server (stdio, 5 tools, images, cancellation, journal) and CLI (all commands, exit codes, JSON).
7. **Verification**: synthetic fixtures with frame codes, identity colors and tones; golden-frame, audio-frequency, rollback, persistence, perception and MCP protocol tests.
8. **Demonstration**: synthetic raw footage; an agent edits it over MCP from what it sees; independent check of the output.
9. **Docs, benchmarks, CI.**

Next plan: see docs/STATUS.md.
