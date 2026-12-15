#!/usr/bin/env bash
# Run the CI checks inside Ubuntu 24.04 with the distribution's FFmpeg (6.1), the same
# environment as GitHub's ubuntu-latest job, so Linux-only failures show up before pushing.
#
#   scripts/ci_linux.sh                 # fmt + clippy + tests
#   scripts/ci_linux.sh cargo test -p cinecut-media    # any command inside the container
#
# The image (toolchain + FFmpeg) and the cargo cache/target live in Docker volumes and are
# reused across runs. The repository is mounted read-only. Set CINECUT_CI_PLATFORM=linux/amd64
# to match the CI architecture exactly (slower under emulation on Apple Silicon).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
IMAGE=cinecut-ci:ubuntu24.04
PLATFORM_ARGS=()
if [[ -n "${CINECUT_CI_PLATFORM:-}" ]]; then
  PLATFORM_ARGS=(--platform "$CINECUT_CI_PLATFORM")
fi

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  docker build ${PLATFORM_ARGS[@]+"${PLATFORM_ARGS[@]}"} -t "$IMAGE" - <<'EOF'
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends ca-certificates curl build-essential ffmpeg procps python3 \
 && rm -rf /var/lib/apt/lists/*
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal -c clippy,rustfmt
ENV PATH=/root/.cargo/bin:$PATH
EOF
fi

if [[ $# -eq 0 ]]; then
  set -- bash -c 'cargo fmt --all -- --check \
    && cargo clippy --workspace --all-targets --locked -- -D warnings \
    && CINECUT_REQUIRE_FFMPEG=1 CINECUT_EXPECT_TONEMAP=1 cargo test --workspace --locked --no-fail-fast'
fi

docker run --rm ${PLATFORM_ARGS[@]+"${PLATFORM_ARGS[@]}"} \
  -v "$ROOT":/src:ro \
  -v cinecut-ci-registry:/root/.cargo/registry \
  -v cinecut-ci-target:/target \
  -e CARGO_TARGET_DIR=/target \
  -e CARGO_TERM_COLOR=never \
  -w /src \
  "$IMAGE" "$@"
