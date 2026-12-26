# AGENTS.md — working on and with Cinecut Core

Cinecut Core is an engine that other applications are built on (this repository, `cinecut-core`). Here and in the code "Cinecut" is short for it. Project files (`.cinecut`), settings (`CINECUT_*`, `~/.config/cinecut`) and caches keep the short name: they belong to users' films, not to the program (D48).

## Using Cinecut Core as an agent

Register the MCP server (stdio):

```json
{ "mcpServers": { "cinecut-core": { "command": "cinecut-core", "args": ["mcp", "--root", "/abs/project/dir", "--read-root", "/abs/footage", "--project", "/abs/project/dir/edit.cinecut"] } } }
```

Then follow [SKILL.md](SKILL.md). The CLI exposes the same engine (`cinecut-core --help`). `scripts/mcp_call.py` is a dependency-free MCP client for driving the server from a shell and saving returned images.

## Developing Cinecut Core

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                     # FFmpeg-backed tests skip with a message if ffmpeg is missing
CINECUT_REQUIRE_FFMPEG=1 cargo test --workspace   # CI mode: missing FFmpeg is a failure
scripts/ci_linux.sh                        # the same checks in Ubuntu 24.04 + FFmpeg 6.1 (Docker), like CI; HDR tone mapping required there (CINECUT_EXPECT_TONEMAP=1)
CINECUT_WHISPER_MODEL=/path/ggml-tiny.en.bin cargo test -p cinecut-engine --test transcripts   # real whisper.cpp (macOS `say`)
cargo build --release
scripts/make_demo_media.sh && benchmarks/run.py   # synthetic media + measured benchmark
```

Layout and dependency rules (acyclic; enforced by Cargo):

- `cinecut-model` — time, project model, history, validation, render plans. No I/O, no processes.
- `cinecut-lang` — Cine-Pipe. Depends on the model only; media access goes through the `Host` trait.
- `cinecut-perception` — pure analysis/imaging algorithms. Depends on the model only.
- `cinecut-effects` — drawings of effects: strict SVG check, `resvg` rendering, layers of a frame over the clip's picture, what lint reads from frames (texts, what they show, brightness for flashes). Pure (no I/O, no processes, no system fonts); depends on model, lang and perception.
- `cinecut-media` — the only crate that spawns FFmpeg/FFprobe and the optional whisper.cpp CLI (`process.rs`: no shell, timeouts, cancellation).
- `cinecut-engine` — the single API used by every interface. Business logic lives here or below, never in CLI/MCP.
- `cinecut-mcp`, `cinecut-cli` — argument/response translation only.

Non-negotiables:

1. Canonical time is integer flicks; never store float seconds. Ranges are half-open.
2. Every mutation is a transaction; strict mode rejects states with `ERROR` diagnostics.
3. Never report success without verifying output (renders are probed against the plan).
4. No fake perception: semantic information comes from the agent (`annotate`) or a named, optional model — never invented.
5. Paths go through `FsPolicy`; FFmpeg arguments are vectors with `file:` inputs.
6. Keep the MCP schema compact (currently 1,462 o200k tokens, `benchmarks/schema_tokens.py`); put detail in `inspect q=spec topic=...`.
7. Document only what exists; mark planned features as planned (ROADMAP.md, docs/STATUS.md).

The remaining work, with designs and acceptance criteria, is in [docs/PLAN.md](docs/PLAN.md). Before ending a session, tick the item there and update [docs/STATUS.md](docs/STATUS.md) so the next session can resume.
