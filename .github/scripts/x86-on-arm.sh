#!/usr/bin/env bash
# x86-on-arm.sh: on an arm64 Linux machine, lets the next steps build for x86_64 with `cargo … $X86` and run
# the result (our machines translate x86_64). Elsewhere it does nothing and $X86 stays empty.
set -euo pipefail
[ "$(uname -sm)" = "Linux aarch64" ] || exit 0
bash "$(dirname "$0")/install-linux-deps.sh" gcc-x86-64-linux-gnu g++-x86-64-linux-gnu libc6-dev-amd64-cross
target=x86_64-unknown-linux-gnu
rustup target add "$target"
{
  echo "X86=--target $target"
  echo "X86_DIR=$target/"
  echo "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc"
  echo "CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc"
  echo "CXX_x86_64_unknown_linux_gnu=x86_64-linux-gnu-g++"
  # Two builds side by side: without debug info, linking the app stays small.
  echo "CARGO_PROFILE_DEV_DEBUG=0"
  echo "CARGO_PROFILE_TEST_DEBUG=0"
} >> "$GITHUB_ENV"
