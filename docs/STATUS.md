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
- P0.2: minimum supported FFmpeg is 6.0 (README); `cinecut doctor` / `inspect q=doctor` warn below it and note development builds that cannot be checked. 90 tests green locally (FFmpeg 9.0.2) and in `scripts/ci_linux.sh` (Ubuntu 24.04, FFmpeg 6.1).

## Next
- Continue with docs/PLAN.md from P1.1 (second audio track / music bed), then P1.2 (crossfades), P1.3 (loudness target).

## Known limitations
- Single video track with linked audio; no transitions, speed, overlays, text, multi-track audio.
- No color management (pixel values pass through; HDR sources are not tone-mapped).
- Anamorphic (non-square pixel) sources are scaled by storage size, not display aspect.
- Undo history and checkpoints are per session (the project file and revision number persist).
- Requests to the MCP server are serialized; cancellation works for running FFmpeg work.
- Frame extraction runs one FFmpeg process per frame (parallel, cached); fine for sheets, slow for hundreds of frames.
