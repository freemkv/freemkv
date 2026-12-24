#!/usr/bin/env bash
# disk-watch.sh <limit in GiB> <peak file>: a leg shares its machine's disk with other work, so it ends
# itself before it adds more than the limit, and records the most it added.
used() { df --output=used -BG / | tail -1 | tr -dc 0-9; }
start=$(used) peak=0
while sleep 5; do
  more=$(($(used) - start))
  if [ "$more" -gt "$peak" ]; then peak=$more; echo "$peak" >"$2"; fi
  if [ "$more" -gt "$1" ]; then
    echo "::error title=Too much disk::this leg added $more GiB, its limit is $1 GiB"
    pkill -f cli-acceptance.sh; pkill -x freemkv; exit 1
  fi
done
