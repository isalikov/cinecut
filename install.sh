#!/bin/sh
# Install Cinecut Core and connect it to your coding agent.
#
#   curl -fsSL https://raw.githubusercontent.com/isalikov/cinecut-core/master/install.sh | sh
#
# 1. FFmpeg (Homebrew on macOS, apt on Debian/Ubuntu) if it is missing;
# 2. the `cinecut-core` binary of the latest GitHub release for this platform, checked against
#    the release's SHA256SUMS (into ~/.local/bin, or ~/.cargo/bin when an earlier source
#    install put it there); without a release for this platform it builds from source:
#    a C linker and Rust (rustup) if missing, then `cargo install` into ~/.cargo/bin;
# 3. runs `cinecut-core doctor`;
# 4. registers the MCP server `cinecut-core` with Claude Code and Codex when their CLIs are
#    installed, and installs the skill for Claude Code
#    (~/.claude/skills/cinecut-core);
# 5. removes an install under the old name (`cinecut`, up to 0.6.0): program, MCP server, skill.
#
# Re-running it updates everything. Environment:
#   CINECUT_FROM_SOURCE=1           build GitHub's master branch instead of downloading a release
#   CINECUT_SRC=/path/to/checkout   build a local checkout
#   CINECUT_RELEASE_URL=URL         where release assets are downloaded from (default: the
#                                   latest GitHub release)
#   CINECUT_NO_AGENT=1              skip steps 4 and 5
#   CINECUT_MEDIA=/a:/b             folders Cinecut may read footage from (default: your home
#                                   folder); it writes only inside the folder it runs in
#   CINECUT_SPEECH=ru               also set up transcripts: whisper.cpp (Homebrew on macOS),
#                                   the large-v3-turbo model (q8, 874 MB) and the Silero VAD model
#                                   into ~/.local/share/cinecut/models; the value is the spoken
#                                   language (ru, en, …) or 1 for automatic detection
#   CINECUT_WHISPER_MODEL=/path     with CINECUT_SPEECH: use this ggml model instead of
#                                   downloading one
#
# Settings go to ~/.config/cinecut/env (read by the CLI and the MCP server; the environment
# overrides them).
set -eu

REPO=https://github.com/isalikov/cinecut-core
RAW=https://raw.githubusercontent.com/isalikov/cinecut-core/master

say() { printf 'cinecut-core: %s\n' "$*"; }
warn() { printf 'cinecut-core: WARNING: %s\n' "$*" >&2; }
die() {
  printf 'cinecut-core: ERROR: %s\n' "$*" >&2
  exit 1
}
have() { command -v "$1" >/dev/null 2>&1; }

# Run a command as root (directly or with passwordless sudo); fails when neither is possible.
as_root() {
  if [ "$(id -u)" = 0 ]; then
    "$@"
  elif have sudo && sudo -n true 2>/dev/null; then
    sudo "$@"
  else
    return 1
  fi
}

apt_install() {
  have apt-get || return 1
  as_root env DEBIAN_FRONTEND=noninteractive apt-get update -qq </dev/null &&
    as_root env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "$@" </dev/null >/dev/null
}

# The release asset name for this machine; fails where no release binary is built.
target_triple() {
  case "$(uname -s)/$(uname -m)" in
  Darwin/arm64) echo aarch64-apple-darwin ;;
  Darwin/x86_64) echo x86_64-apple-darwin ;;
  Linux/x86_64) echo x86_64-unknown-linux-musl ;;
  Linux/aarch64 | Linux/arm64) echo aarch64-unknown-linux-musl ;;
  *) return 1 ;;
  esac
}

# Set KEY=VALUE in Cinecut's config file, keeping its other lines.
set_config() {
  config_dir=${XDG_CONFIG_HOME:-$HOME/.config}/cinecut
  mkdir -p "$config_dir"
  {
    grep -v "^$1=" "$config_dir/env" 2>/dev/null || true
    printf '%s=%s\n' "$1" "$2"
  } >"$config_dir/env.tmp"
  mv "$config_dir/env.tmp" "$config_dir/env"
}

# Download $1 to $2 (atomically).
fetch() {
  curl -fL --retry 3 --progress-bar -o "$2.part" "$1" </dev/null && mv "$2.part" "$2"
}

# Transcripts: whisper.cpp, a speech model and the VAD model; $1 is the language.
setup_speech() {
  if ! have whisper-cli; then
    if [ "$os" = Darwin ] && have brew; then
      say "installing whisper.cpp (Homebrew)"
      brew install whisper-cpp </dev/null >/dev/null || warn "speech: 'brew install whisper-cpp' failed"
    fi
  fi
  if ! have whisper-cli; then
    warn "speech: whisper-cli not found; install whisper.cpp and re-run with CINECUT_SPEECH"
    return 0
  fi
  hf=https://huggingface.co
  models=${XDG_DATA_HOME:-$HOME/.local/share}/cinecut/models
  mkdir -p "$models"
  model=${CINECUT_WHISPER_MODEL:-}
  if [ -z "$model" ]; then
    model=$models/ggml-large-v3-turbo-q8_0.bin
    if [ ! -s "$model" ]; then
      say "downloading the speech model (874 MB) to $model"
      fetch "$hf/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q8_0.bin" "$model" ||
        { warn "speech: model download failed"; return 0; }
    fi
  fi
  [ -s "$model" ] || { warn "speech: no model at $model"; return 0; }
  vad=$(dirname "$model")/ggml-silero-v5.1.2.bin
  if [ ! -s "$vad" ]; then
    vad=$models/ggml-silero-v5.1.2.bin
    [ -s "$vad" ] || fetch "$hf/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin" "$vad" ||
      warn "speech: VAD model download failed (transcripts work without it)"
  fi
  set_config CINECUT_WHISPER_MODEL "$model"
  [ -s "$vad" ] && set_config CINECUT_WHISPER_VAD_MODEL "$vad"
  case "$1" in
  1 | yes | auto) set_config CINECUT_WHISPER_LANG auto ;;
  *) set_config CINECUT_WHISPER_LANG "$1" ;;
  esac
  say "speech: transcripts with $(basename "$model") (language: $1)"
}

sha256() {
  if have sha256sum; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# Download and install the release binary; sets $bin. Fails (returns 1) when there is no
# release asset for this platform; a checksum mismatch stops the installer.
install_release() {
  target=$(target_triple) || return 1
  base=${CINECUT_RELEASE_URL:-$REPO/releases/latest/download}
  # Releases up to 0.6.0 carry the old name; their program is installed under the new one.
  name=cinecut-core
  curl -fsSL --retry 2 -o "$tmp/$name-$target.tar.gz" "$base/$name-$target.tar.gz" 2>/dev/null </dev/null || {
    name=cinecut
    curl -fsSL --retry 2 -o "$tmp/$name-$target.tar.gz" "$base/$name-$target.tar.gz" 2>/dev/null </dev/null || return 1
  }
  asset="$name-$target.tar.gz"
  curl -fsSL --retry 2 -o "$tmp/SHA256SUMS" "$base/SHA256SUMS" </dev/null ||
    die "the release has $asset but no SHA256SUMS"
  want=$(awk -v f="$asset" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS")
  got=$(sha256 "$tmp/$asset")
  [ -n "$want" ] && [ "$want" = "$got" ] ||
    die "checksum mismatch for $asset (SHA256SUMS: '$want', downloaded: '$got'); nothing installed"
  # Called as a condition, so `set -e` does not apply here: every step checks itself.
  tar -xzf "$tmp/$asset" -C "$tmp" || die "cannot unpack $asset"
  dir="$HOME/.local/bin"
  if [ -x "${CARGO_HOME:-$HOME/.cargo}/bin/cinecut-core" ]; then
    dir="${CARGO_HOME:-$HOME/.cargo}/bin"
  fi
  if ! { mkdir -p "$dir" &&
    cp "$tmp/$name-$target/$name" "$dir/.cinecut-core.new" &&
    chmod +x "$dir/.cinecut-core.new" &&
    mv "$dir/.cinecut-core.new" "$dir/cinecut-core"; }; then
    die "cannot install the binary into $dir"
  fi
  bin="$dir/cinecut-core"
  "$bin" --version >/dev/null </dev/null || die "the downloaded binary does not run on this machine"
}

# Build from source (a local checkout with CINECUT_SRC); sets $bin.
build_from_source() {
  if [ "$os" = Darwin ]; then
    xcode-select -p >/dev/null 2>&1 ||
      die "the Xcode command line tools are needed to build: run 'xcode-select --install', then this installer again"
  elif ! have cc; then
    say "installing a C toolchain (build-essential)"
    apt_install build-essential ||
      die "a C linker (cc) is needed to build: install your distribution's build tools (for example 'sudo apt-get install build-essential'), then run this installer again"
  fi
  export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
  cargo_cmd=cargo
  if ! have cargo; then
    say "installing Rust with rustup (minimal profile)"
    curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal >/dev/null
  elif [ "$(rust_minor)" -lt 89 ] 2>/dev/null; then
    have rustup || die "Rust $(rustc --version | cut -d' ' -f2) is too old (1.89 or newer is needed) and rustup is not installed"
    say "installing the stable Rust toolchain (the default one is older than 1.89)"
    rustup toolchain install stable --profile minimal >/dev/null </dev/null
    cargo_cmd="cargo +stable"
  fi
  have cargo || die "cargo is not on PATH after installing Rust"
  say "building cinecut-core (release build; the first one takes a few minutes)"
  if [ -n "${CINECUT_SRC:-}" ]; then
    $cargo_cmd install --locked --force --quiet --path "$CINECUT_SRC/crates/cinecut-cli" </dev/null
  else
    $cargo_cmd install --locked --force --quiet --git "$REPO" --branch master cinecut-cli </dev/null
  fi
  bin="${CARGO_HOME:-$HOME/.cargo}/bin/cinecut-core"
  [ -x "$bin" ] || die "the build finished but $bin is missing"
}

# Up to 0.6.0 this program was called `cinecut`. Remove such an install, or an agent would see
# the engine twice. Only what is recognised as this program is touched: another application may
# own the name by now.
retire_old_name() {
  for dir in "$HOME/.local/bin" "${CARGO_HOME:-$HOME/.cargo}/bin"; do
    old="$dir/cinecut"
    [ -x "$old" ] || continue
    case "$("$old" --version </dev/null 2>/dev/null)" in
    "cinecut 0."[1-6].*) ;;
    *) continue ;;
    esac
    if have claude && claude mcp get cinecut </dev/null 2>/dev/null | grep -qF "$old"; then
      claude mcp remove --scope user cinecut </dev/null >/dev/null 2>&1 || true
    fi
    if have codex && codex mcp get cinecut </dev/null 2>/dev/null | grep -qF "$old"; then
      codex mcp remove cinecut </dev/null >/dev/null 2>&1 || true
    fi
    rm -f "$old"
    say "removed the old install 'cinecut' ($old); its name is cinecut-core now"
  done
  skill="$HOME/.claude/skills/cinecut"
  if grep -q 'with Cinecut .*Cine-Pipe' "$skill/SKILL.md" 2>/dev/null; then
    rm -f "$skill/SKILL.md"
    rmdir "$skill" 2>/dev/null || true
  fi
}

rust_minor() { rustc --version 2>/dev/null | sed -n 's/^rustc 1\.\([0-9][0-9]*\).*/\1/p'; }

# Everything runs from main(), called on the last line: the shell reads the whole script
# before running anything, so commands that read stdin cannot eat the rest of a piped script.
main() {
os=$(uname -s)
case "$os" in
Darwin | Linux) ;;
*) die "unsupported system '$os' (macOS and Linux are supported; on Windows use WSL)" ;;
esac

# 1. FFmpeg ------------------------------------------------------------------------------
if have ffmpeg && have ffprobe; then
  say "found $(ffmpeg -version | head -n 1)"
else
  say "installing FFmpeg"
  if [ "$os" = Darwin ] && have brew; then
    brew install ffmpeg </dev/null
  elif apt_install ffmpeg; then
    :
  else
    warn "could not install FFmpeg here: install FFmpeg 6.0 or newer with ffprobe (for example 'sudo apt-get install ffmpeg' or 'brew install ffmpeg'), then run 'cinecut-core doctor'"
  fi
fi

# 2. Cinecut Core ------------------------------------------------------------------------
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if [ -z "${CINECUT_SRC:-}" ] && [ "${CINECUT_FROM_SOURCE:-}" != 1 ] && install_release; then
  say "installed $bin ($("$bin" --version </dev/null))"
else
  [ -z "${CINECUT_SRC:-}" ] && [ "${CINECUT_FROM_SOURCE:-}" != 1 ] &&
    say "no release binary for this platform; building from source"
  build_from_source
  say "installed $bin"
fi

# 3. Settings, speech and a check ----------------------------------------------------------
media=${CINECUT_MEDIA:-$HOME}
set_config CINECUT_READ_ROOTS "$media"
[ -n "${CINECUT_SPEECH:-}" ] && setup_speech "$CINECUT_SPEECH"
"$bin" doctor </dev/null || warn "'cinecut-core doctor' reported a problem (see above)"

# 4. Agents ------------------------------------------------------------------------------
# The server reads footage from the media folders and writes only where the agent runs.
set -- mcp
old_ifs=$IFS
IFS=:
for dir in $media; do
  [ -n "$dir" ] && [ -d "$dir" ] && set -- "$@" --read-root "$dir"
done
IFS=$old_ifs
agents=""
if [ "${CINECUT_NO_AGENT:-}" != 1 ]; then
  if have claude; then
    claude mcp remove --scope user cinecut-core </dev/null >/dev/null 2>&1 || true
    if claude mcp add --scope user cinecut-core -- "$bin" "$@" </dev/null >/dev/null; then
      agents="Claude Code"
      skill="$HOME/.claude/skills/cinecut-core"
      mkdir -p "$skill"
      if [ -n "${CINECUT_SRC:-}" ]; then
        cp "$CINECUT_SRC/SKILL.md" "$skill/SKILL.md"
      else
        curl -fsSL "$RAW/SKILL.md" -o "$skill/SKILL.md"
      fi
      say "Claude Code: MCP server 'cinecut-core' registered for all projects, skill in $skill"
    else
      warn "Claude Code: 'claude mcp add' failed"
    fi
  fi
  if have codex; then
    codex mcp remove cinecut-core </dev/null >/dev/null 2>&1 || true
    if codex mcp add cinecut-core -- "$bin" "$@" </dev/null >/dev/null; then
      agents="${agents:+$agents and }Codex"
      say "Codex: MCP server 'cinecut-core' registered"
    else
      warn "Codex: 'codex mcp add' failed"
    fi
  fi
  # 5. The old name ------------------------------------------------------------------------
  retire_old_name
fi

echo
if [ -n "$agents" ]; then
  say "done. Restart $agents, open the folder with your footage and ask, for example:"
  say "  \"Look at the clips in this folder and cut a 30-second teaser.\""
  say "The MCP server writes inside the folder the agent runs in and reads footage from: $media"
  say "(other places: re-run with CINECUT_MEDIA=/path/one:/path/two)"
else
  say "done. To use it from an MCP client, add this server to its configuration:"
  printf '  { "mcpServers": { "cinecut-core": { "command": "%s", "args": ["mcp", "--read-root", "%s"] } } }\n' "$bin" "$HOME"
  say "or use the CLI: cinecut-core --help. Agent instructions: $RAW/SKILL.md"
fi
have cinecut-core || say "add $(dirname "$bin") to PATH (or open a new terminal) to run 'cinecut-core' by name"
}

main "$@"
