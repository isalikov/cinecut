# Development status (resume here)

_Last updated: 2026-12-15, end of the first implementation session._

## Done
- All seven crates implemented and tested (83 tests: unit, parser, timeline invariants, rounding, transactions, serialization, FFmpeg integration with golden frames and audio, MCP protocol over stdio including cancellation, CLI exit codes and paths).
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release` all pass on macOS 27 / Rust 1.100.1 / FFmpeg 9.0.2.
- Milestone 1 complete; most of Milestone 2 (see ROADMAP.md).
- Agent session over MCP recorded in docs/DEMO.md; measured benchmarks in README.md and benchmarks/README.md.

## Known limitations
- Single video track with linked audio; no transitions, speed, overlays, text, multi-track audio.
- No color management (pixel values pass through; HDR sources are not tone-mapped).
- Anamorphic (non-square pixel) sources are scaled by storage size, not display aspect.
- Undo history and checkpoints are per session (the project file and revision number persist).
- Requests to the MCP server are serialized; cancellation works for running FFmpeg work.
- Frame extraction runs one FFmpeg process per frame (parallel, cached); fine for sheets, slow for hundreds of frames.
- CI workflow written but not yet run on GitHub.

## Next steps (suggested order)
1. Music/second audio track (`music(asset, volume=, fade=)`) and crossfades — the demo showed the agent needs a continuous bed.
2. Optional whisper.cpp transcription → transcript in `watch mode=audio`, text search, `CUT_IN_SPEECH` lint.
3. Text overlays/titles rendered by the Cinecut rasterizer and composited by FFmpeg `overlay`.
4. OpenTimelineIO export.
5. Agent benchmark vs. raw FFmpeg (protocol in benchmarks/README.md).

## How to resume
```bash
cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings
scripts/make_demo_media.sh && benchmarks/run.py
```
Read docs/ARCHITECTURE.md (crate boundaries) and docs/DECISIONS.md before changing the time model, render planner or MCP surface.
