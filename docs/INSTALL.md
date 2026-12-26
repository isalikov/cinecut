# Installing Cinecut Core

## One command

```bash
curl -fsSL https://raw.githubusercontent.com/isalikov/cinecut-core/master/install.sh | sh
```

Give it to your agent or run it yourself; run it again to update. It works on macOS and Linux (Windows is not supported natively; WSL has not been tested). Steps ([install.sh](../install.sh)):

1. **FFmpeg**: installed with Homebrew (macOS) or apt (Debian/Ubuntu, as root or with passwordless sudo) when `ffmpeg`/`ffprobe` are missing; otherwise it tells you what to install.
2. **Cinecut Core**: the binary of the latest [GitHub release](https://github.com/isalikov/cinecut-core/releases) for macOS (Apple silicon, Intel) or Linux (x86_64, aarch64; static musl builds), checked against the release's `SHA256SUMS` — a mismatch stops the installer — and put into `~/.local/bin` (or `~/.cargo/bin` when an earlier source install is there). Where there is no release binary, it builds from source: a C linker (`build-essential` via apt) on Linux when `cc` is missing, the Xcode command line tools on macOS (`xcode-select --install`), Rust with rustup (minimal profile) when `cargo` is missing or older than 1.89, then `cargo install --locked --git https://github.com/isalikov/cinecut-core cinecut-cli` into `~/.cargo/bin`.
3. **Check**: `cinecut-core doctor` (Cinecut's own version, FFmpeg version, encoders, filters, HDR tone mapping, transcription, cache).
4. **Agents**: when the `claude` CLI is installed, `claude mcp add --scope user cinecut-core -- <path to cinecut-core> mcp` and the skill in `~/.claude/skills/cinecut-core/SKILL.md`; when the `codex` CLI is installed, `codex mcp add cinecut-core -- <path to cinecut-core> mcp`. Otherwise it prints the configuration for any MCP client.

Environment: `CINECUT_FROM_SOURCE=1` builds GitHub's `master` instead of downloading a release; `CINECUT_SRC=/path/to/checkout` builds a local checkout; `CINECUT_RELEASE_URL` changes where release assets come from; `CINECUT_NO_AGENT=1` skips step 4; `CINECUT_MEDIA=/path/one:/path/two` sets the folders the MCP server may read footage from (default: your home folder).

The MCP server writes only inside the folder the agent runs in (its working directory) and reads footage from the media folders given at install time (`--read-root`, default: your home folder), so footage elsewhere on the disk can be edited without copying it; other places: `--read-root DIR` or `--root DIR` (below).

**Updating.** Run the same command again. It replaces the binary with the latest release, registers the MCP server again and refreshes the Claude Code skill. Then restart the agent: until then it keeps running the old server. `cinecut-core --version` prints the installed version (`cinecut-core 0.6.0`). `cinecut-core doctor` and `inspect q=doctor` begin with it (and `--json` gives it as `data.version`), so an agent can check what its server can do; MCP clients also get it in the server's `serverInfo`.

**From `cinecut` to `cinecut-core`.** Up to 0.6.0 the program, the MCP server and the skill were called `cinecut`. The installer removes that program (after `cinecut --version` has answered with such a version), its registrations and its skill, and installs `cinecut-core`. Scripts and permission rules that name `cinecut` or `mcp__cinecut__*` need the new name. Project files, `~/.config/cinecut`, `~/.local/share/cinecut`, `CINECUT_*` variables and caches keep theirs.

## Requirements

- **FFmpeg 6.0 or newer** with FFprobe on `PATH` (or `CINECUT_FFMPEG` / `CINECUT_FFPROBE`). Cinecut runs FFmpeg as a separate program; it does not link or bundle it. CI tests FFmpeg 6.1 (Ubuntu 24.04) and the current Homebrew release (macOS); older versions are not tested, and `cinecut-core doctor` warns when it finds one (a development build whose version is not a release number cannot be checked and gets a note instead).
- **HDR sources** (PQ/HLG, such as iPhone HDR video) need an FFmpeg with `zscale` (libzimg) to be tone-mapped: Ubuntu's package has it, Homebrew's default formula does not (renders of HDR sources then fail with `HDR_UNSUPPORTED`; `cinecut-core doctor` says which you have).
- **Building**: Rust 1.89 or newer.

## Manual install

Download the archive for your platform from the [releases](https://github.com/isalikov/cinecut-core/releases) (`cinecut-core-<target>.tar.gz`, or `.zip` for Windows, `x86_64-pc-windows-msvc`), check it against `SHA256SUMS`, and put `cinecut-core` on your `PATH`. Windows binaries are built and smoke-tested in CI but the rest of Cinecut has not been tested on Windows. Or build it:

```bash
cargo install --locked --git https://github.com/isalikov/cinecut-core cinecut-cli   # or, in a checkout:
cargo build --release                                                          # -> target/release/cinecut-core
cinecut-core doctor
```

## Connecting an agent

Claude Code (all projects) and Codex:

```bash
claude mcp add --scope user cinecut-core -- /path/to/cinecut-core mcp
codex mcp add cinecut-core -- /path/to/cinecut-core mcp
```

Any MCP client (stdio):

```json
{ "mcpServers": { "cinecut-core": { "command": "/path/to/cinecut-core", "args": ["mcp", "--root", "/abs/project/dir", "--project", "/abs/project/dir/edit.cinecut"] } } }
```

`--root` (repeatable; also `CINECUT_ROOTS`, a path list) sets the folders media may come from and outputs may go to (default: the working directory); `--read-root` (repeatable; also `CINECUT_READ_ROOTS`) adds folders that are only read, such as a footage drive; `--project` opens or creates a project file that every change is saved to. All options: [MCP.md](MCP.md). Agent instructions: [SKILL.md](../SKILL.md) — for Claude Code, copy it to `~/.claude/skills/cinecut-core/SKILL.md`.

## Speech transcripts (optional)

The installer sets them up with `CINECUT_SPEECH` (the spoken language, or `1` for automatic detection):

```bash
curl -fsSL https://raw.githubusercontent.com/isalikov/cinecut-core/master/install.sh | CINECUT_SPEECH=ru sh
```

It installs whisper.cpp (Homebrew on macOS; elsewhere install `whisper-cli` yourself), downloads the large-v3-turbo model (q8, 874 MB; `CINECUT_WHISPER_MODEL=/path` uses one you have) and the Silero VAD model into `~/.local/share/cinecut/models`, and writes the settings to Cinecut's config file.

**Config file.** `~/.config/cinecut/env` (or `$XDG_CONFIG_HOME/cinecut/env`, or `$CINECUT_CONFIG`) holds `CINECUT_*` settings as `KEY=VALUE` lines; the CLI and the MCP server read it, and the environment overrides it. The installer writes `CINECUT_READ_ROOTS` (the footage folders, default your home folder) and, with speech, `CINECUT_WHISPER_MODEL`, `CINECUT_WHISPER_VAD_MODEL` and `CINECUT_WHISPER_LANG`. `cinecut-core doctor` shows the file it read. By hand:

```
CINECUT_WHISPER_MODEL=/path/to/ggml-large-v3-turbo-q8_0.bin
CINECUT_WHISPER_LANG=ru
CINECUT_READ_ROOTS=/Users/me:/Volumes/Footage
```

Details: [PERCEPTION.md](PERCEPTION.md#speech-transcripts-optional).

## Command line

```bash
# from a checkout of this repository
scripts/make_demo_media.sh demo/media                 # synthetic "raw footage" (or use your own)
cinecut-core scan demo/media                               # inventory + shots, black, freeze, silence, loudness
cinecut-core watch demo/media/alpha.mp4 --mode shots --out alpha.jpg
cinecut-core eval examples/teaser.cine --root demo --project demo/teaser.cinecut --preview demo/sheet.jpg
cinecut-core lint demo/teaser.cinecut --root demo
cinecut-core export demo/teaser.cinecut --root demo --out demo/teaser.mp4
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

## Uninstalling

```bash
cargo uninstall cinecut-cli
claude mcp remove --scope user cinecut-core; rm -r ~/.claude/skills/cinecut-core
codex mcp remove cinecut-core
```

Analysis caches live in `.cinecut-cache` inside the folders Cinecut worked in.
