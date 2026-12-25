#!/usr/bin/env bash
# windows-arm64-here.sh: our Macs build the x86_64 Windows app with the cargo-xwin that is on them. The arm64 one needs
# two more things.
set -euo pipefail
bin="$RUNNER_TEMP/windows-arm64"
mkdir -p "$bin"
# ring compiles its arm64 C with plain clang, but gets the include paths in clang-cl's spelling.
cat > "$bin/clang" <<'W'
#!/usr/bin/env bash
args=()
for a in "$@"; do [ "$a" = /imsvc ] && a=-isystem; args+=("$a"); done
exec clang-cl --driver-mode=gcc "${args[@]}"
W
chmod +x "$bin/clang"
echo "$bin" >> "$GITHUB_PATH"
# The SDK for arm64 has kernel32.Lib where the linker asks for kernel32.lib; cargo-xwin adds those names for x86_64 only.
export XWIN_ARCH=aarch64 XWIN_CACHE_DIR="$RUNNER_TEMP/xwin-arm64"
printf 'XWIN_ARCH=%s\nXWIN_CACHE_DIR=%s\n' "$XWIN_ARCH" "$XWIN_CACHE_DIR" >> "$GITHUB_ENV"
cargo xwin cache xwin >/dev/null
for d in crt/lib sdk/lib/um sdk/lib/ucrt; do
  cd "$XWIN_CACHE_DIR/xwin/$d/aarch64"
  for f in *.[Ll][Ii][Bb]; do
    low=$(tr '[:upper:]' '[:lower:]' <<<"$f")
    [ -e "$low" ] || ln -s "$f" "$low"
  done
done
