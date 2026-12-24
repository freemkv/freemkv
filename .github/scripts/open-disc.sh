#!/usr/bin/env bash
# open-disc.sh <bucket/key> <image>: shows an image in the store as an ordinary file, read over the network
# with many requests under way at once. The suite patches a few units of bd.iso and puts them back: writes
# stay in a local overlay, never in the store. An image below 20 GB is copied instead. The store's settings come
# as RCLONE_CONFIG_DISCS_*, the speed limit of the line as RCLONE_BWLIMIT.
set -euo pipefail
version=v1.76.1 arch=$(dpkg --print-architecture) store="$RUNNER_TEMP/store" log="$RUNNER_TEMP/open-disc.log"
case "$arch" in
  amd64) sum=4518e2fe43af85d241153f03e85e0fc16f52d89c07425fc500cfa23b8b59d108 ;;
  arm64) sum=9265560cfed1f2aad3f1db645cc807df1d635e7d0db276343f1f5d3dd94b9163 ;;
esac
curl -fsS --retry 3 -o "$RUNNER_TEMP/rclone.deb" "https://downloads.rclone.org/$version/rclone-$version-linux-$arch.deb"
echo "$sum  $RUNNER_TEMP/rclone.deb" | sha256sum -c -
sudo apt-get install -y -qq "$RUNNER_TEMP/rclone.deb" fuse3 nbdkit libnbd-bin >/dev/null
mkdir -p "$store" "$(dirname "$2")"
rclone mount "discs:$(dirname "$1")" "$store" --read-only --vfs-cache-mode off --vfs-read-chunk-size 8M \
  --vfs-read-chunk-size-limit 8M --vfs-read-chunk-streams 16 --buffer-size 0 --no-modtime --daemon --log-file "$log"
name=$(basename "$1"); for _ in $(seq 30); do [ -s "$store/$name" ] && break; sleep 1; done
if [ "$(stat -c %s "$store/$name")" -lt 20000000000 ]; then cp "$store/$name" "$2"; ls -l "$2"; exit 0; fi
setsid nbdfuse "$2" [ nbdkit --exit-with-parent --filter=cow file "$store/$name" ] >>"$log" 2>&1 </dev/null &
for _ in $(seq 60); do [ -s "$2" ] && break; sleep 1; done
[ -s "$2" ] || { tail -5 "$log"; echo "::error title=Disc not opened::$(basename "$2")"; exit 1; }
echo "$name: $(stat -c %s "$2") bytes; reading 1 GiB: $(dd if="$2" of=/dev/null bs=4M skip=256 count=256 2>&1 | tail -1)"
