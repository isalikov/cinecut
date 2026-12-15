#!/bin/sh
# Install Cinecut and connect it to your coding agent.
#
#   curl -fsSL https://raw.githubusercontent.com/isalikov/cinecut/master/install.sh | sh
#
# 1. FFmpeg (Homebrew on macOS, apt on Debian/Ubuntu) if it is missing;
# 2. Rust (rustup, minimal profile) if cargo is missing or older than 1.87;
# 3. builds and installs the `cinecut` binary with `cargo install` (into ~/.cargo/bin);
# 4. runs `cinecut doctor`;
# 5. registers the MCP server `cinecut` with Claude Code and Codex when their CLIs are
#    installed, and installs the Cinecut skill for Claude Code (~/.claude/skills/cinecut).
#
# Re-running it updates everything. Environment:
#   CINECUT_SRC=/path/to/checkout   build a local checkout instead of GitHub's master branch
#   CINECUT_NO_AGENT=1              skip step 5
set -eu

REPO=https://github.com/isalikov/cinecut
RAW=https://raw.githubusercontent.com/isalikov/cinecut/master

say() { printf 'cinecut: %s\n' "$*"; }
warn() { printf 'cinecut: WARNING: %s\n' "$*" >&2; }
die() {
  printf 'cinecut: ERROR: %s\n' "$*" >&2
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
    warn "could not install FFmpeg here: install FFmpeg 6.0 or newer with ffprobe (for example 'sudo apt-get install ffmpeg' or 'brew install ffmpeg'), then run 'cinecut doctor'"
  fi
fi

# 2. A C linker and Rust ------------------------------------------------------------------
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
rust_minor() { rustc --version 2>/dev/null | sed -n 's/^rustc 1\.\([0-9][0-9]*\).*/\1/p'; }
if ! have cargo; then
  say "installing Rust with rustup (minimal profile)"
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal >/dev/null
elif [ "$(rust_minor)" -lt 87 ] 2>/dev/null; then
  have rustup || die "Rust $(rustc --version | cut -d' ' -f2) is too old (1.87 or newer is needed) and rustup is not installed"
  say "installing the stable Rust toolchain (the default one is older than 1.87)"
  rustup toolchain install stable --profile minimal >/dev/null </dev/null
  cargo_cmd="cargo +stable"
fi
have cargo || die "cargo is not on PATH after installing Rust"

# 3. Build and install -------------------------------------------------------------------
say "building cinecut (release build; the first one takes a few minutes)"
if [ -n "${CINECUT_SRC:-}" ]; then
  $cargo_cmd install --locked --force --quiet --path "$CINECUT_SRC/crates/cinecut-cli" </dev/null
else
  $cargo_cmd install --locked --force --quiet --git "$REPO" --branch master cinecut-cli </dev/null
fi
bin="${CARGO_HOME:-$HOME/.cargo}/bin/cinecut"
[ -x "$bin" ] || die "the build finished but $bin is missing"
say "installed $bin"

# 4. Check -------------------------------------------------------------------------------
"$bin" doctor </dev/null || warn "'cinecut doctor' reported a problem (see above)"

# 5. Agents ------------------------------------------------------------------------------
agents=""
if [ "${CINECUT_NO_AGENT:-}" != 1 ]; then
  if have claude; then
    claude mcp remove --scope user cinecut </dev/null >/dev/null 2>&1 || true
    if claude mcp add --scope user cinecut -- "$bin" mcp </dev/null >/dev/null; then
      agents="Claude Code"
      skill="$HOME/.claude/skills/cinecut"
      mkdir -p "$skill"
      if [ -n "${CINECUT_SRC:-}" ]; then
        cp "$CINECUT_SRC/SKILL.md" "$skill/SKILL.md"
      else
        curl -fsSL "$RAW/SKILL.md" -o "$skill/SKILL.md"
      fi
      say "Claude Code: MCP server 'cinecut' registered for all projects, skill in $skill"
    else
      warn "Claude Code: 'claude mcp add' failed"
    fi
  fi
  if have codex; then
    codex mcp remove cinecut </dev/null >/dev/null 2>&1 || true
    if codex mcp add cinecut -- "$bin" mcp </dev/null >/dev/null; then
      agents="${agents:+$agents and }Codex"
      say "Codex: MCP server 'cinecut' registered"
    else
      warn "Codex: 'codex mcp add' failed"
    fi
  fi
fi

echo
if [ -n "$agents" ]; then
  say "done. Restart $agents, open the folder with your footage and ask, for example:"
  say "  \"Look at the clips in this folder and cut a 30-second teaser.\""
  say "The MCP server works inside the folder the agent runs in; media outside it is refused."
else
  say "done. To use it from an MCP client, add this server to its configuration:"
  printf '  { "mcpServers": { "cinecut": { "command": "%s", "args": ["mcp"] } } }\n' "$bin"
  say "or use the CLI: cinecut --help. Agent instructions: $RAW/SKILL.md"
fi
have cinecut || say "open a new terminal (or add ${CARGO_HOME:-$HOME/.cargo}/bin to PATH) to run 'cinecut' by name"
}

main "$@"
