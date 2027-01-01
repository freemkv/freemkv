#!/usr/bin/env bash
# The one Rust toolchain (TC) for every media-evidence and shipped build.
#
#   exact-toolchain.sh install <Cargo.toml> [target...]
#       Reads freemkv's rust-version, which must be an exact X.Y.Z, installs it
#       with rustup, exports RUSTUP_TOOLCHAIN, and asserts rustc reports it.
#       TC_COMPONENTS="clippy,rustfmt" adds components.
#   exact-toolchain.sh rustup
#       Only brings rustup where a machine has none, for dtolnay/rust-toolchain: its own way fails on our Macs.
#   exact-toolchain.sh assert-env <target> [crate-dir]
#       Fails if the environment or a cargo config could change the compiled
#       code, then prints the C toolchain the target's C code builds with.
#
# A 2-part value is rejected: rustup resolves "1.98" to the newest 1.98.x at
# install time, so the build would silently float.
set -euo pipefail

die() { echo "::error title=$1::$2" >&2; exit 1; }

read_tc() {
  local v
  [ -f "$1" ] || die "No manifest" "$1 not found"
  v=$(sed -n -E 's/^rust-version[[:space:]]*=[[:space:]]*"([^"]*)".*/\1/p' "$1" | head -1)
  [[ "$v" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] \
    || die "Inexact toolchain" "$1: rust-version must be an exact X.Y.Z (got '$v')"
  echo "$v"
}

# The Windows tools of our Macs, where the job does not have them on PATH: cargo-xwin and LLVM, without its clang,
# which would take the place of Apple's.
mac_windows_tools() {
  [ "$(uname -s)" = Darwin ] && [ -n "${XWIN_SDK_VERSION:-}" ] && [ -n "${GITHUB_PATH:-}" ] || return 0
  ! command -v cargo-xwin >/dev/null 2>&1 || ! command -v clang-cl >/dev/null 2>&1 || return 0
  local bin="$RUNNER_TEMP/windows-tools" t
  mkdir -p "$bin"
  for t in /usr/local/bin/cargo-xwin /usr/local/share/ci-agent/llvm-*/bin/*; do
    case "${t##*/}" in clang|clang++|clang-cpp|clang-[0-9]*|"*") continue ;; esac
    ln -sf "$t" "$bin/"
  done
  export PATH="$bin:$PATH"
  echo "$bin" >> "$GITHUB_PATH"
}

# A self-hosted runner image without rustup gets it here, as rust-toolchain does.
need_rustup() {
  mac_windows_tools
  # Some of our Linux machines have no C compiler, which Rust links with.
  if [ "$(uname -s)" = Linux ] && ! command -v cc >/dev/null 2>&1; then
    bash "$(dirname "$0")/install-linux-deps.sh" build-essential
  fi
  command -v rustup >/dev/null 2>&1 && return 0
  local bin="${CARGO_HOME:-$HOME/.cargo}/bin"
  if [ ! -x "$bin/rustup" ]; then
    # Our Macs name a mirror in RUSTUP_UPDATE_ROOT, by http, which the installer refuses for its own download.
    # The installer runs from TMPDIR, and some of our machines run nothing from /tmp.
    curl --proto '=https' --tlsv1.2 --retry 10 --retry-connrefused -fsSL https://sh.rustup.rs \
      | env -u RUSTUP_UPDATE_ROOT TMPDIR="${RUNNER_TEMP:-${TMPDIR:-/tmp}}" sh -s -- --default-toolchain none --no-modify-path -y
  fi
  export PATH="$bin:$PATH"
  if [ -n "${GITHUB_PATH:-}" ]; then echo "$bin" >> "$GITHUB_PATH"; fi
}

install() {
  local manifest="$1" v got comps=()
  shift
  v=$(read_tc "$manifest")
  need_rustup
  local args=()
  for t in "$@"; do args+=(--target "$t"); done
  [ -z "${TC_COMPONENTS:-}" ] || comps=(--component "$TC_COMPONENTS")
  rustup toolchain install "$v" --profile minimal --no-self-update \
    ${args[@]+"${args[@]}"} ${comps[@]+"${comps[@]}"}
  got=$(RUSTUP_TOOLCHAIN="$v" rustc -Vv | sed -n 's/^release: //p' | tr -d '\r')
  [ "$got" = "$v" ] || die "Wrong rustc" "RUSTUP_TOOLCHAIN=$v runs rustc release '$got'"
  if [ -n "${GITHUB_ENV:-}" ]; then echo "RUSTUP_TOOLCHAIN=$v" >> "$GITHUB_ENV"; fi
  if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "version=$v" >> "$GITHUB_OUTPUT"; fi
  RUSTUP_TOOLCHAIN="$v" rustc -Vv
  RUSTUP_TOOLCHAIN="$v" cargo -V
}

# Variables that change what rustc or the C compilers (cc-rs) emit.
DIRTY_RE='^(FREEMKV_BUILD_LABEL|FREEMKV_GH_TOKEN|RUSTFLAGS|CARGO_ENCODED_RUSTFLAGS|CARGO_BUILD_RUSTFLAGS|RUSTC|RUSTC_WRAPPER|RUSTC_WORKSPACE_WRAPPER|RUSTC_BOOTSTRAP|RUSTC_LINKER|CRATE_CC_NO_DEFAULTS|CL|_CL_|LINK|_LINK_|CARGO_BUILD_RUSTC|CARGO_BUILD_RUSTC_WRAPPER|CARGO_PROFILE_RELEASE_[A-Z0-9_]+|CARGO_TARGET_[A-Z0-9_]+_(RUSTFLAGS|LINKER|RUNNER)|(TARGET_|HOST_)?(CC|CFLAGS|CXX|CXXFLAGS|AR|ARFLAGS|RANLIB)|(CC|CFLAGS|CXX|CXXFLAGS|AR|ARFLAGS|RANLIB)_[A-Za-z0-9_.-]+)$'

# Cargo config that changes the compiled code, in any TOML spelling: a table header
# ([build], [[target…]]), a dotted or inline key (build.rustflags =, env = {…}), an
# include, or a code-changing key under any table ([host] linker = …).
CONFIG_RE='^[[:space:]]*(\[+[[:space:]]*["'"'"']?(build|env|profile|target|host)\b|["'"'"']?(build|env|profile|target|host|include)["'"'"']?[[:space:]]*[.=])|(^|[.{,[:space:]])["'"'"']?(rustflags|rustdocflags|linker|rustc|rustc-wrapper|rustc-workspace-wrapper|ar)["'"'"']?[[:space:]]*='

# The C compiler cc-rs resolves for the target, and its version.
c_toolchain() {
  local target="$1" c vswhere inst ver comp cross
  cross="CROSS_TARGET_$(tr 'a-z-' 'A-Z_' <<<"$target")_IMAGE"
  case "$target" in
    *-linux-musl*)
      # A foreign arch is built through `cross`: the compiler is the pinned image's.
      if [ -n "${!cross:-}" ] || [ "${target%%-*}" != "${HOSTTYPE:-}" ]; then
        [[ "${!cross:-}" == *@sha256:* ]] || return 1
        echo "cross image ${!cross}"
        return 0
      fi
      # A native one: cc-rs compiles x86_64 musl C with musl-gcc (the musl-tools
      # wrapper), and any other arch's with <arch>-linux-musl-gcc.
      c=musl-gcc
      [ "${target%%-*}" = x86_64 ] || c="${target%%-*}-linux-musl-gcc"
      command -v "$c" >/dev/null 2>&1 || return 1
      echo "$c: $("$c" --version | head -1)"
      if command -v dpkg-query >/dev/null 2>&1; then
        echo "musl-tools: $(dpkg-query -W -f='${Version}' musl-tools 2>/dev/null || echo unknown)"
      fi ;;
    *-windows-msvc)
      vswhere="/c/Program Files (x86)/Microsoft Visual Studio/Installer/vswhere.exe"
      # Our Macs have clang-cl and cargo-xwin, and name the SDK it builds with.
      if [ ! -x "$vswhere" ] && [ -n "${XWIN_SDK_VERSION:-}" ] && [ -n "${XWIN_CRT_VERSION:-}" ]; then
        command -v clang-cl >/dev/null 2>&1 && command -v lld-link >/dev/null 2>&1 || return 1
        echo "clang-cl: $(clang-cl --version | head -1)"
        echo "msvc: C runtime $XWIN_CRT_VERSION, SDK $XWIN_SDK_VERSION"
        return 0
      fi
      [ -x "$vswhere" ] || return 1
      comp=Microsoft.VisualStudio.Component.VC.Tools.x86.x64
      [[ "$target" != aarch64-* ]] || comp=Microsoft.VisualStudio.Component.VC.Tools.ARM64
      inst=$("$vswhere" -latest -products '*' -requires "$comp" -property installationPath | tr -d '\r')
      [ -n "$inst" ] || return 1
      ver=$(tr -d '\r' < "$(cygpath -u "$inst")/VC/Auxiliary/Build/Microsoft.VCToolsVersion.default.txt")
      echo "msvc: VC tools $ver ($inst)"
      # ring compiles its C with clang on Windows ARM64, whatever cc-rs picks.
      if [[ "$target" == aarch64-* ]]; then
        command -v clang >/dev/null 2>&1 || return 1
        echo "clang: $(clang --version | head -1 | tr -d '\r')"
      fi ;;
    *)
      command -v cc >/dev/null 2>&1 || return 1
      echo "cc: $(cc --version | head -1)" ;;
  esac
}

# Drops CARGO_TARGET_<T>_LINKER from the names in $2 if T's processor is neither the
# target's nor this machine's: nothing is linked for it then. Our own arm64 machines
# preset one for x86_64.
drop_foreign_linkers() {
  local v arch host="${HOSTTYPE:-}"
  [ "$host" != arm64 ] || host=aarch64
  for v in $2; do
    if [[ "$v" =~ ^CARGO_TARGET_(X86_64|AARCH64)_[A-Z0-9_]+_LINKER$ ]]; then
      arch=$(tr 'A-Z' 'a-z' <<<"${BASH_REMATCH[1]}")
      if [ -n "$host" ] && [ "$arch" != "${1%%-*}" ] && [ "$arch" != "$host" ]; then continue; fi
    fi
    echo "$v"
  done
}

assert_env() {
  local target="$1" dir="${2:-.}" bad d f hits c
  bad=$(env | sed -n 's/^\([A-Za-z_][A-Za-z0-9_.-]*\)=.*/\1/p' | grep -E "$DIRTY_RE" | sort -u || true)
  bad=$(drop_foreign_linkers "$target" "$bad")
  [ -z "$bad" ] || die "Build environment not clean" "these variables change the compiled code: $(tr "\n" " " <<<"$bad")"
  # Config files cargo reads for a build in $dir: its ancestors and CARGO_HOME.
  # Only [patch] (the sibling redirect) and [net]/[http]-style tables may appear.
  local files=() home="${CARGO_HOME:-$HOME/.cargo}"
  d=$(cd "$dir" && pwd)
  while :; do
    files+=("$d/.cargo/config" "$d/.cargo/config.toml")
    [ "$d" != "$(dirname "$d")" ] || break
    d=$(dirname "$d")
  done
  files+=("$home/config" "$home/config.toml")
  for f in "${files[@]}"; do
    [ -f "$f" ] || continue
    hits=$(grep -nE "$CONFIG_RE" "$f" || true)
    [ -z "$hits" ] || die "Cargo config changes the build" "$f: $(tr "\n" " " <<<"$hits")"
  done
  c=$(c_toolchain "$target") || die "No C toolchain" "no C compiler found for $target"
  echo "$c"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    { echo "c_toolchain<<EOF_C"; echo "$c"; echo "EOF_C"; } >> "$GITHUB_OUTPUT"
  fi
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    { echo "**$target** C toolchain:"; echo '```'; echo "$c"; echo '```'; } >> "$GITHUB_STEP_SUMMARY"
  fi
}

case "${1:-}" in
  install)    shift; [ $# -ge 1 ] || die "Usage" "install <Cargo.toml> [target...]"; install "$@" ;;
  rustup)     need_rustup; rustup --version ;;
  assert-env) shift; [ $# -ge 1 ] || die "Usage" "assert-env <target> [crate-dir]"; assert_env "$@" ;;
  version)    shift; [ $# -ge 1 ] || die "Usage" "version <Cargo.toml>"; read_tc "$1" ;;
  *) die "Usage" "exact-toolchain.sh install|rustup|assert-env|version ..." ;;
esac
