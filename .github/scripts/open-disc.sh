#!/usr/bin/env bash
# open-disc.sh <image> <address file>: shows an image in object storage as an ordinary file, read over HTTPS.
# The suite patches a few units of bd.iso and puts them back: writes stay in a local overlay, never in the store.
set -euo pipefail
image="$1" dir=$(dirname "$1") log="$RUNNER_TEMP/open-disc.log"
mkdir -p "$dir"
setsid nbdfuse "$image" [ nbdkit --exit-with-parent -t 64 --filter=cow curl "$(cat "$2")" connections=64 timeout=300 ] \
  >"$log" 2>&1 </dev/null &
for _ in $(seq 60); do [ -s "$image" ] && break; sleep 1; done
[ -s "$image" ] || { sed -E 's#https?://[^ ]*#<address>#g' "$log"; echo "::error title=Disc not opened::$(basename "$image")"; exit 1; }
# One request takes some 60 ms to the store and back, so a sequential read needs many under way at once.
dev=$(mountpoint -d "$dir")
echo 65536 | sudo tee "/sys/class/bdi/$dev/read_ahead_kb" >/dev/null
echo 512 | sudo tee "/sys/fs/fuse/connections/${dev#*:}/max_background" >/dev/null || true
echo "$(basename "$image"): $(stat -c %s "$image") bytes; reading 2 GiB: $(dd if="$image" of=/dev/null bs=4M count=512 2>&1 | tail -1)"
