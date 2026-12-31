#!/usr/bin/env bash
# What CI does, on a machine or in a bare container with Ubuntu, as root or with
# sudo: install what kinetty needs, then run one of the checks. The workflows
# only say where.
#
#   scripts/ci.sh check     formatter, Clippy and all tests
#   scripts/ci.sh oldest    compile with the oldest Rust that Cargo.toml promises
set -euo pipefail
cd "$(dirname "$0")/.."

as_root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo "$@"; fi; }

export DEBIAN_FRONTEND=noninteractive
as_root apt-get update
as_root apt-get install --yes --no-install-recommends \
  build-essential ca-certificates curl pkg-config \
  libmpv-dev libegl-dev libegl-mesa0 libgl1-mesa-dri ffmpeg mpv python3 zsh fish fuse3

export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
command -v rustup || curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
  sh -s -- -y --profile minimal --default-toolchain none

case "${1:-check}" in
  check)
    rustup toolchain install stable --profile minimal --component rustfmt,clippy
    RUSTUP_TOOLCHAIN=stable make check
    ;;
  oldest)
    oldest=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml)
    rustup toolchain install "$oldest" --profile minimal
    cargo "+$oldest" check --locked --all-targets
    ;;
  *)
    echo "scripts/ci.sh check|oldest" >&2
    exit 2
    ;;
esac
