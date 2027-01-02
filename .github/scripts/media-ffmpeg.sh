#!/usr/bin/env bash
# One fixed ffmpeg for the disc checks, in a folder of its own with all its libraries. Our machines
# run different Ubuntu releases, and ffmpeg's listing of a file changes from version to version,
# so the answers of two machines compare only when the version is the same.
set -euo pipefail

version=6.1.1-3ubuntu5 # Ubuntu 24.04
root=${FMKV_FFMPEG_DIR:-/opt/media-ffmpeg}
command -v sudo >/dev/null 2>&1 || sudo() { "$@"; }
case $(dpkg --print-architecture) in
  arm64) archive=http://ports.ubuntu.com/ubuntu-ports loader=ld-linux-aarch64.so.1 ;;
  amd64) archive=http://archive.ubuntu.com/ubuntu loader=ld-linux-x86-64.so.2 ;;
  *) echo "::error::no fixed ffmpeg for $(dpkg --print-architecture)"; exit 1 ;;
esac

# An apt of its own that knows only Ubuntu 24.04 and no installed package, so it fetches every library.
apt=$(mktemp -d)
mkdir -p "$apt"/etc/{apt.conf.d,preferences.d,sources.list.d,trusted.gpg.d} "$apt"/state/lists/partial "$apt"/cache/archives/partial
: >"$apt/status"
echo "deb [signed-by=/usr/share/keyrings/ubuntu-archive-keyring.gpg] $archive noble main universe" >"$apt/etc/sources.list"
options=(-o "Dir::Etc=$apt/etc" -o "Dir::State=$apt/state" -o "Dir::State::status=$apt/status" -o "Dir::Cache=$apt/cache"
  -o APT::Sandbox::User= -o Acquire::Retries=3 -o Acquire::http::Timeout=30)
apt-get "${options[@]}" -qq update
apt-get "${options[@]}" -qq --no-install-recommends --download-only -y install "ffmpeg=7:$version"
sudo mkdir -p "$root"
for deb in "$apt"/cache/archives/*.deb; do sudo dpkg-deb -x "$deb" "$root"; done
rm -r "$apt"

loader=$(find "$root" -name "$loader" -type f | head -1)
libraries=$(find "$root" -name '*.so*' -printf '%h\n' | sort -u | paste -sd:)
for tool in ffmpeg ffprobe; do
  printf '#!/bin/sh\nexec "%s" --library-path "%s" "%s" "$@"\n' "$loader" "$libraries" "$root/usr/bin/$tool" |
    sudo tee "/usr/local/bin/$tool" >/dev/null
  sudo chmod 755 "/usr/local/bin/$tool"
  hash -r
  got=$("$tool" -version | awk 'NR == 1 { print $3 }')
  [ "$got" = "$version" ] || { echo "::error::$tool is $got, not $version"; exit 1; }
done
ffprobe -version | sed -n 1p
