#!/usr/bin/env bash
# What a user notices of two versions, measured in turn on one machine (app-bench.yml).
#
#   app-bench.sh fetch SIDE TAG cli|server|app   put a version into $BENCH/SIDE; no TAG: its files are there
#   app-bench.sh image bluray|dvd MIB            make $SHM/<kind>.iso, and the keydb of the Blu-ray
#   app-bench.sh cli | server | app              measure both versions
#   app-bench.sh sizes OLD-TAG NEW-TAG           what there is to download; no NEW-TAG: $BENCH/new
#   app-bench.sh report DIR                      the Markdown table of every data.tsv below DIR
#
# A number is one line of $OUT/data.tsv: section, measure, unit, side, round, value.
# 1 MB is 1,000,000 bytes. Less is better in every measure.
set -euo pipefail

BENCH=${BENCH:-$PWD/bench} SHM=${SHM:-/mnt/bench} ROUNDS=${ROUNDS:-3}
OUT=${OUT:-$PWD/results}

die() { echo "::error::$*" >&2; exit 1; }
rec() { (IFS=$'\t'; printf '%s\n' "$*") >> "$OUT/data.tsv"; }
calc() { awk "BEGIN { printf \"%.6f\", $* }"; }
now() { NOW=${EPOCHREALTIME/[.,]/}; }

# A wait that starts no process, which would count as load on the machine.
exec {NAP}<> <(:)
nap() { read -rt "$1" -u "$NAP" _ || true; }

# The order swaps each round, so a machine that slows down favours neither.
sides() { if (($1 % 2)); then echo old new; else echo new old; fi; }

empty() { mkdir -p "$1" && find "$1" -mindepth 1 -delete; }

fetch() {
  local side=$1 tag=$2 what=$3 to=$BENCH/$1 image
  mkdir -p "$to"
  case $what in
    cli)
      [ -z "$tag" ] || gh release download "$tag" -p freemkv-cli-x86_64-linux -D "$to"
      mv "$to/freemkv-cli-x86_64-linux" "$to/freemkv"
      chmod +x "$to/freemkv"; "$to/freemkv" --version ;;
    app)
      [ -z "$tag" ] || gh release download "$tag" -p freemkv-x86_64-linux.AppImage -D "$to"
      chmod +x "$to/freemkv-x86_64-linux.AppImage"
      (cd "$to" && ./freemkv-x86_64-linux.AppImage --appimage-extract > /dev/null && mv squashfs-root app)
      unpacked "Linux app (AppImage)" "$side" "$(du -sb "$to/app" | cut -f1)"
      (cd "$to/app" && find . -type f -printf "%s %P\n" | sort -k2) > "$OUT/app files, $side.txt" ;;
    server)
      if [ -n "$tag" ]; then
        image=ghcr.io/freemkv/freemkv-library:$tag
        docker pull -q "$image"
        from_image "$side" "$image"
      else
        cat "$to/image.tsv" >> "$OUT/data.tsv"
      fi
      chmod +x "$to/freemkv-server" ;;
  esac
}

# The server's program and the size of its image. Both images are packed here in the same way,
# since the registry's packing is not that of an image just built.
from_image() {
  local side=$1 c
  mkdir -p "$BENCH/$side"
  c=$(docker create "$2")
  docker cp "$c:/usr/local/bin/freemkv" "$BENCH/$side/freemkv-server"
  unpacked "Server image" "$side" "$(docker export "$c" | wc -c)"
  rec "Download size" "Server image, as gzip packs it" MB "$side" 1 "$(calc "$(docker export "$c" | gzip -6 | wc -c) / 1e6")"
  docker rm "$c" > /dev/null
}

unpacked() { rec "Unpacked size" "$1" MB "$2" 1 "$(calc "$3 / 1e6")"; }

sizes() {
  local side tag name size zip a b
  for side in old new; do
    tag=$1; [ "$side" = old ] || tag=$2
    mkdir -p "$BENCH/$side"
    if [ -n "$tag" ]; then
      gh release download "$tag" -p '*-macos.zip' -p '*-windows.zip' -D "$BENCH/$side"
      gh release view "$tag" --json assets -q '.assets[] | [.name, .size] | @tsv'
    else
      find "$BENCH/$side" -type f -name 'freemkv-*' -printf '%f\t%s\n'
    fi | grep -v -e sha256 -e '^freemkv-server' | sort > "$OUT/$side.sizes"
    for zip in aarch64-macos:"Mac app, Apple silicon" x86_64-windows:"Windows app"; do
      unpacked "${zip#*:}" "$side" "$(unzip -Zt "$BENCH/$side/freemkv-${zip%%:*}.zip" | awk '{ print $3 }')"
    done
  done
  join -t $'\t' "$OUT/old.sizes" "$OUT/new.sizes" > "$OUT/both.sizes"
  for side in old new; do
    while IFS=$'\t' read -r name a b; do
      size=$a; [ "$side" = old ] || size=$b
      rec "Download size" "$name" MB "$side" 1 "$(calc "$size / 1e6")"
    done < "$OUT/both.sizes"
  done
}

# The machine, and how much of the time it was taken away from it (steal).
machine() {
  local model steal
  model=$(awk -F': ' '/^model name/ { print $2; exit }' /proc/cpuinfo)
  steal=$(awk '/^cpu / { for (i = 2; i <= 9; i++) n += $i; printf "%.2f", $9 * 100 / n }' /proc/stat)
  echo "- $1: $model, $(nproc) threads, $(free -g | awk '/^Mem/ { print $2 }') GB, steal $steal%, load $(cut -d' ' -f1-3 /proc/loadavg) at the end" > "$OUT/machine.md"
}

# In memory, as both versions tell the system to drop a file from the page cache once read.
image() {
  local kind=$1 mib=$2 folder=$RUNNER_TEMP/BENCH_${1^^} key hash
  key=$("$BENCH/bench-image" "$kind" "$mib" "$SHM/$kind.iso" "$folder")
  if [ "$kind" = bluray ]; then
    hash=$(sha1sum < "$folder/AACS/Unit_Key_RO.inf" | cut -d' ' -f1)
    echo "0x${hash^^} = BENCH | U | 1-0x$key" > "$SHM/keydb.cfg"
  fi
  find "$folder" -delete
  ls -l "$SHM"
}

# ── One process ─────────────────────────────────────────────────────────────

# CPU time of a process so far, ended threads included, in ms.
cpu_ms() { sed 's/.*) //' "/proc/$1/stat" | awk -v hz="$(getconf CLK_TCK)" '{ print ($12 + $13) * 1000 / hz }'; }

status_kb() { awk -v k="$2:" '$1 == k { print $2 }' "/proc/$1/status"; }

# RSS counts the pages of shared libraries in full, PSS by share, "own" not at all.
memory() {
  local pid=$1 section=$2 side=$3 round=$4 when=$5
  awk '/^Rss:/ { r = $2 } /^Pss:/ { p = $2 } /^Private_(Clean|Dirty):/ { u += $2 }
       END { print r, p, u }' "/proc/$pid/smaps_rollup" > "$OUT/mem"
  read -r r p u < "$OUT/mem"
  rec "$section" "Memory $when (RSS)" MB "$side" "$round" "$(calc "$r * 1024 / 1e6")"
  rec "$section" "Memory $when (PSS)" MB "$side" "$round" "$(calc "$p * 1024 / 1e6")"
  rec "$section" "Memory $when (own)" MB "$side" "$round" "$(calc "$u * 1024 / 1e6")"
}

# Every thread: its name, how often it has waited for something, and its CPU time in ns.
threads() {
  local t
  for t in "/proc/$1"/task/*; do
    awk -v id="${t##*/}" '/^Name:/ { name = $2 } /^voluntary/ { waits = $2 }
      FILENAME ~ /schedstat$/ { print id, name, waits, $1 }' "$t/status" "$t/schedstat" 2>/dev/null || true
  done
}

# CPU, wakeups and threads of a process that has nothing to do, over `secs`. A thread that
# ends in that time is not counted.
idle() {
  local pid=$1 section=$2 side=$3 round=$4 when=$5 secs=$6 list
  list="$OUT/threads/${section//:/}, $when, $side.txt"
  threads "$pid" > "$OUT/before"
  sleep "$secs"
  threads "$pid" > "$OUT/after"
  awk -v s="$secs" 'NR == FNR { w[$1] = $3; c[$1] = $4; next }
    { printf "%8.1f waits/s %8.2f ms/min  %s\n", ($3 - w[$1]) / s, ($4 - c[$1]) * 60 / s / 1e6, $2 }' \
    "$OUT/before" "$OUT/after" | sort -rn > "$list"
  rec "$section" "CPU $when" "ms per minute" "$side" "$round" "$(awk '{ n += $3 } END { print n + 0 }' "$list")"
  rec "$section" "Wakeups $when" "per second" "$side" "$round" "$(awk '{ n += $1 } END { print n + 0 }' "$list")"
  rec "$section" "Threads $when" "" "$side" "$round" "$(wc -l < "$list")"
}

stop() { kill -TERM "$1" 2>/dev/null || true; wait "$1" 2>/dev/null || true; }

# ── Command line ────────────────────────────────────────────────────────────

# One run under GNU time. Round 0 warms up and is not recorded.
timed() {
  local section=$1 side=$2 round=$3 gib=$4; shift 4
  local log="$OUT/logs/${section//:/}, $side.txt" wall user sys peak
  /usr/bin/time -o "$OUT/time" -f '%e %U %S %M' "$@" > "$log" 2>&1 ||
    { tail -n 30 "$log" >&2; die "$section, $side: failed"; }
  read -r wall user sys peak < <(tail -n 1 "$OUT/time")
  [ "$round" -gt 0 ] || return 0
  rec "$section" "Time" s "$side" "$round" "$wall"
  rec "$section" "CPU time" s "$side" "$round" "$(calc "$user + $sys")"
  rec "$section" "CPU time per GiB read" s "$side" "$round" "$(calc "($user + $sys) / $gib")"
  rec "$section" "Peak memory (RSS)" MB "$side" "$round" "$(calc "$peak * 1024 / 1e6")"
}

# A run apart from the timed ones, looked at every 10 ms.
watched() {
  local section=$1 side=$2 round=$3 threads=0 anon=0 file=0 k v pid; shift 3
  "$@" > /dev/null 2>&1 & pid=$!
  while :; do
    while read -r k v _; do
      case $k in
        State:) [ "$v" != Z ] || break 2 ;;
        RssAnon:) ((v <= anon)) || anon=$v ;;
        RssFile:) ((v <= file)) || file=$v ;;
        Threads:) ((v <= threads)) || threads=$v ;;
      esac
    done < "/proc/$pid/status" || break
    nap 0.01
  done 2>/dev/null
  wait "$pid"
  rec "$section" "Peak memory without the program file" MB "$side" "$round" "$(calc "$anon * 1024 / 1e6")"
  rec "$section" "Most of the program file in memory" MB "$side" "$round" "$(calc "$file * 1024 / 1e6")"
  rec "$section" "Threads at most" "" "$side" "$round" "$threads"
}

# Size and checksum of an output, and for a film every packet with its times.
keep() {
  local name=$1 side=$2 file=$3
  echo "$(stat -c %s "$file") $(sha256sum < "$file" | cut -d' ' -f1)" > "$OUT/outputs/${name//:/}, $side.sum"
  case $file in
    *.mkv) ffmpeg -v fatal -i "$file" -map 0 -c copy -f framecrc - > "$OUT/outputs/${name//:/}, $side.packets" ;;
  esac
}

compare() {
  local name=$1 a b verdict n
  local o="$OUT/outputs/${name//:/}, old" w="$OUT/outputs/${name//:/}, new"
  read -r a _ < "$o.sum"; read -r b _ < "$w.sum"
  if cmp -s "$o.sum" "$w.sum"; then
    verdict="the same file"
  elif [ ! -s "$o.packets" ]; then
    verdict="**different files**"
  else
    n=$(grep -vc '^#' "$o.packets" || true)
    if cmp -s "$o.packets" "$w.packets"; then
      verdict="the same $n packets with the same times; the files differ around them"
    elif cmp -s <(awk -F, '!/^#/ { print $1 $5 $6 }' "$o.packets" | sort) \
                <(awk -F, '!/^#/ { print $1 $5 $6 }' "$w.packets" | sort); then
      verdict="the same $n packets, **other times or another order**"
    else
      verdict="**different packets** ($n and $(grep -vc '^#' "$w.packets" || true))"
    fi
  fi
  printf '| %s | %s | %s | %s |\n' "$name" "$a" "$b" "$verdict" >> "$OUT/outputs.md"
}

cli() {
  local round side kind name gib bin out
  for kind in bluray dvd; do
    gib=$(calc "$(stat -c %s "$SHM/$kind.iso") / 2^30")
    name=Blu-ray; [ "$kind" = bluray ] || name=DVD
    for round in $(seq 0 "$ROUNDS"); do
      for side in $(sides "$round"); do
        bin=$BENCH/$side/freemkv
        for out in mkv iso; do
          local args=("$bin" "iso://$SHM/$kind.iso" "$out://$SHM/out.$out" --keydb "$SHM/keydb.cfg")
          local section="Command line: $name image to ${out^^}"
          timed "$section" "$side" "$round" "$gib" "${args[@]}"
          [ "$round" -gt 0 ] || keep "$name image to ${out^^}" "$side" "$SHM/out.$out"
          rm "$SHM/out.$out"
          [ "$round" -eq 0 ] || watched "$section" "$side" "$round" "${args[@]}"
          find "$SHM" -maxdepth 1 -name 'out.*' -delete
        done
        about "$name" "$side" "$round" "$bin" info "iso://$SHM/$kind.iso"
      done
    done
    compare "$name image to MKV"; compare "$name image to ISO"
  done
}

# `info` is over too soon for one run to be timed: 50 in a row.
about() {
  local name=$1 side=$2 round=$3 wall user sys peak; shift 3
  local section="Command line: info of a $name image"
  "$@" > "$OUT/outputs/info $name, $side.txt" 2>&1 || die "$section, $side: exit $?"
  /usr/bin/time -o "$OUT/time" -f '%e %U %S %M' \
    bash -c 'for ((i = 0; i < 50; i++)); do "$@" > /dev/null 2>&1; done' _ "$@"
  read -r wall user sys peak < <(tail -n 1 "$OUT/time")
  [ "$round" -gt 0 ] || return 0
  rec "$section" "Time" ms "$side" "$round" "$(calc "$wall * 1000 / 50")"
  rec "$section" "CPU time" ms "$side" "$round" "$(calc "($user + $sys) * 1000 / 50")"
  rec "$section" "Peak memory (RSS)" MB "$side" "$round" "$(calc "$peak * 1024 / 1e6")"
}

# ── Server ──────────────────────────────────────────────────────────────────

# Starts a server with folders of its own; PID, URL and MS (until the page answers) are its.
serve() {
  local side=$1 isos=$2 dir=$SHM/server from
  empty "$dir"
  # A library without any folder in it is taken for a share that is not mounted.
  mkdir -p "$dir"/{config,staging,output,library/Other}
  jq -n --arg d "$dir" --arg i "$isos" --arg k "$SHM/keydb.cfg" \
    '{staging_dir: ($d + "/staging"), output_dir: ($d + "/output"), library_dir: ($d + "/library"),
      library_iso_dir: $i, key_source: "local", keydb_path: $k}' > "$dir/config/settings.json"
  URL=http://127.0.0.1:8099
  now; from=$NOW
  AUTORIP_DIR=$dir/config PORT=8099 "$BENCH/$side/freemkv-server" server > "$OUT/logs/server, $side.txt" 2>&1 &
  PID=$!
  until curl -sf -m 2 -o /dev/null "$URL/"; do
    kill -0 "$PID" 2>/dev/null || die "the $side server ended: $(tail -n 5 "$OUT/logs/server, $side.txt")"
    nap 0.002
  done
  now; MS=$(calc "($NOW - $from) / 1000")
}

server() {
  local round side section
  empty "$SHM/none"; empty "$SHM/isos"
  ln "$SHM/bluray.iso" "$SHM/isos/Bench Film (2020).iso"
  for side in old new; do serve "$side" "$SHM/none"; stop "$PID"; done
  for round in $(seq 10); do
    for side in $(sides "$round"); do
      serve "$side" "$SHM/none"
      rec "Server: start" "Time until the page answers" ms "$side" "$round" "$MS"
      stop "$PID"
    done
  done
  for round in $(seq "$ROUNDS"); do
    for side in $(sides "$round"); do
      section="Server: idle, no drive"
      serve "$side" "$SHM/none"
      sleep 20
      memory "$PID" "$section" "$side" "$round" "after the start"
      idle "$PID" "$section" "$side" "$round" "after the start" 60
      timeout 15 google-chrome --headless=new --no-sandbox --disable-gpu --no-first-run \
        --user-data-dir="$RUNNER_TEMP/chrome-$side-$round" "$URL/" > /dev/null 2>&1 || true
      sleep 120
      memory "$PID" "$section" "$side" "$round" "2 minutes after the page was open"
      idle "$PID" "$section" "$side" "$round" "after the page was open" 60
      rec "$section" "Peak memory so far (RSS)" MB "$side" "$round" "$(calc "$(status_kb "$PID" VmHWM) * 1024 / 1e6")"
      stop "$PID"
      remux "$side" "$round"
    done
  done
  compare "Server: Blu-ray image to MKV"
}

# The Library makes an MKV from the image, as its "Remux all" does.
remux() {
  local side=$1 round=$2 section="Server: one remux of the Blu-ray image" from before state=""
  serve "$side" "$SHM/isos"
  for _ in $(seq 100); do
    curl -sf "$URL/api/library" > "$OUT/library.json"
    ! jq -e '(.scanning | not) and (.rows | length) > 0' "$OUT/library.json" > /dev/null || break
    sleep 0.5
  done
  before=$(cpu_ms "$PID")
  curl -sS -X POST -H 'Content-Type: application/json' -d '{}' "$URL/api/library/queue/all" | tee "$OUT/queued.json"; echo
  from=0
  for _ in $(seq 1500); do
    curl -sf "$URL/api/library" > "$OUT/library.json"
    state=$(jq -r '[.rows[].job.state // empty][0] // ""' "$OUT/library.json")
    if [ "$state" = running ] && [ "$from" = 0 ]; then now; from=$NOW; fi
    case $state in done|failed) break ;; esac
    nap 0.1
  done
  now
  cp "$OUT/library.json" "$OUT/logs/library, $side.json"
  find "$SHM/server/library" -name '*.mkv' -size +1M > "$OUT/made"
  [ "$state" = "done" ] && [ -s "$OUT/made" ] || die "the $side server's remux ended as '$state'"
  rec "$section" "Time (to 0.1 s)" s "$side" "$round" "$(calc "($NOW - $from) / 1e6")"
  rec "$section" "CPU time" s "$side" "$round" "$(calc "($(cpu_ms "$PID") - $before) / 1000")"
  rec "$section" "Peak memory (RSS)" MB "$side" "$round" "$(calc "$(status_kb "$PID" VmHWM) * 1024 / 1e6")"
  [ "$round" -gt 1 ] || keep "Server: Blu-ray image to MKV" "$side" "$(head -n 1 "$OUT/made")"
  sleep 30
  memory "$PID" "$section" "$side" "$round" "30 s after it"
  stop "$PID"
}

# ── Desktop app ─────────────────────────────────────────────────────────────

# Starts the app on a fresh profile; PID and MS (until its window is there) are its.
launch() {
  local side=$1 home=$SHM/home from; shift
  empty "$home"
  mkdir -p "$home/data/freemkv" "$home/videos"
  jq -n --arg v "$home/videos" --arg k "$SHM/keydb.cfg" '{dest_dir: $v, keydb_path: $k}' \
    > "$home/data/freemkv/gui-settings.json"
  now; from=$NOW
  HOME=$home XDG_DATA_HOME=$home/data XDG_CONFIG_HOME=$home/config XDG_CACHE_HOME=$home/cache \
    "$BENCH/$side/app/AppRun" gui "$@" > "$OUT/logs/app, $side.txt" 2>&1 &
  PID=$!
  until xdotool search --onlyvisible --name '^freemkv$' > /dev/null 2>&1; do
    kill -0 "$PID" 2>/dev/null || die "the $side app ended: $(tail -n 5 "$OUT/logs/app, $side.txt")"
    nap 0.002
  done
  now; MS=$(calc "($NOW - $from) / 1000")
  [[ $(readlink "/proc/$PID/exe") == */usr/bin/freemkv ]] || die "process $PID is not the app"
}

actions() {
  gdbus call --session --dest org.freemkv.FreeMKV --object-path /org/freemkv/FreeMKV \
    --method "org.gtk.Actions.$1" "${@:2}"
}
act() { actions Activate "$1" '[]' '{}' > /dev/null; }
# Whether a menu item can be used: none can while an image opens or is converted.
ready() { [[ $(actions Describe "$1" 2>/dev/null) == *"((true"* ]]; }
until_ready() { for _ in $(seq 3000); do ! ready run || return 0; nap 0.1; done; die "the app stays busy"; }

shot() { [ "$2" -gt 1 ] || import -window root "$OUT/shots/$1.png"; }

app() {
  local round side section from before film
  export GSK_RENDERER=cairo
  xdotool mousemove 0 0  # else its tooltips open
  for side in old new; do launch "$side"; sleep 3; stop "$PID"; done
  for round in $(seq 10); do
    for side in $(sides "$round"); do
      launch "$side"
      rec "Desktop app (Linux): start" "Time until the window is there" ms "$side" "$round" "$MS"
      sleep 1; stop "$PID"
    done
  done
  for round in $(seq "$ROUNDS"); do
    for side in $(sides "$round"); do
      section="Desktop app (Linux): idle, nothing open"
      launch "$side"
      sleep 20; shot "$side, idle" "$round"
      memory "$PID" "$section" "$side" "$round" "after the start"
      idle "$PID" "$section" "$side" "$round" "after the start" 60
      stop "$PID"

      section="Desktop app (Linux): Blu-ray image open, then closed"
      launch "$side" "$SHM/bluray.iso"
      sleep 3; until_ready; sleep 10; shot "$side, open" "$round"
      memory "$PID" "$section" "$side" "$round" "with the image open"
      idle "$PID" "$section" "$side" "$round" "with the image open" 30
      act close; sleep 20; shot "$side, closed" "$round"
      memory "$PID" "$section" "$side" "$round" "20 s after closing it"
      stop "$PID"

      section="Desktop app (Linux): Blu-ray image to MKV"
      launch "$side" "$SHM/bluray.iso"
      sleep 3; until_ready; sleep 5
      before=$(cpu_ms "$PID"); now; from=$NOW
      act run
      while ready close; do nap 0.05; now; ((NOW - from < 10000000)) || die "the $side app did not start"; done
      until_ready; now
      rec "$section" "Time (to 0.1 s)" s "$side" "$round" "$(calc "($NOW - $from) / 1e6")"
      rec "$section" "CPU time" s "$side" "$round" "$(calc "($(cpu_ms "$PID") - $before) / 1000")"
      rec "$section" "Peak memory (RSS)" MB "$side" "$round" "$(calc "$(status_kb "$PID" VmHWM) * 1024 / 1e6")"
      film=$(find "$SHM/home/videos" -name '*.mkv' -size +1M | head -n 1)
      sleep 20; shot "$side, converted" "$round"
      [ -n "$film" ] || die "the $side app made no MKV"
      [ "$round" -gt 1 ] || keep "Desktop app: Blu-ray image to MKV" "$side" "$film"
      memory "$PID" "$section" "$side" "$round" "20 s after it"
      stop "$PID"
    done
  done
  compare "Desktop app: Blu-ray image to MKV"
}

# ── Report ──────────────────────────────────────────────────────────────────

report() {
  find "$1" -name data.tsv -exec cat {} + | awk -F'\t' '
    function show(v) { return sprintf(v >= 100 ? "%.0f" : v >= 10 ? "%.1f" : v >= 1 ? "%.2f" : "%.3f", v) }
    # Sorts the values of one side; its median, and LO and HI.
    function median(key, n,   i, j, t) {
      for (i = 2; i <= n; i++)
        for (j = i; j > 1 && v[key, j - 1] + 0 > v[key, j] + 0; j--) {
          t = v[key, j]; v[key, j] = v[key, j - 1]; v[key, j - 1] = t
        }
      LO = v[key, 1]; HI = v[key, n]
      return n % 2 ? v[key, (n + 1) / 2] : (v[key, n / 2] + v[key, n / 2 + 1]) / 2
    }
    {
      if (!(($1) in seen)) { seen[$1] = 1; section[++sections] = $1 }
      row = $1 FS $2
      if (!(row in unit)) { unit[row] = $3; rows[$1, ++count[$1]] = $2 }
      v[row, $4, ++n[row, $4]] = $6
    }
    END {
      for (s = 1; s <= sections; s++) {
        name = section[s]
        text = text "\n### " name "\n\n| | Old | New | Change | Old, lowest to highest | New, lowest to highest |\n|---|---:|---:|---:|---:|---:|\n"
        for (r = 1; r <= count[name]; r++) {
          what = rows[name, r]; row = name FS what; u = unit[row] == "" ? "" : " " unit[row]
          no = n[row, "old"]; nn = n[row, "new"]
          if (no) { a = median(row SUBSEP "old", no); al = LO; ah = HI }
          if (nn) { b = median(row SUBSEP "new", nn); bl = LO; bh = HI }
          if (!no || !nn) {
            text = text "| " what " | " (no ? show(a) u : "—") " | " (nn ? show(b) u : "—") " | — | | |\n"
            continue
          }
          d = b - a; pct = a ? d * 100 / a : 0
          within = no > 1 && al <= bh && bl <= ah
          if (within || (pct < 1 && pct > -1 && a) || d == 0) change = "same"
          else {
            change = sprintf("%+.0f%%", pct)
            line = "- " name ": " what " " show(a) u " → " show(b) u " (" change ")\n"
            if (d > 0) { worse = worse line } else { better = better line }
            change = "**" change "**"
          }
          spread = no > 1 ? " | " show(al) " – " show(ah) " | " show(bl) " – " show(bh) " |\n" : " | | |\n"
          text = text "| " what " | " show(a) u " | " show(b) u " | " change spread
        }
      }
      print "## Worse, beyond the spread\n\n" (worse == "" ? "Nothing.\n" : worse)
      print "## Better, beyond the spread\n\n" (better == "" ? "Nothing.\n" : better)
      print "## All numbers\n\nMedians. **same**: the two ranges overlap, or the medians differ by less than 1%. 1 MB is 1,000,000 bytes."
      print text
    }'
  echo "### What both versions made"
  echo
  echo '| | Old, bytes | New, bytes | |'
  echo '|---|---:|---:|---|'
  find "$1" -name outputs.md -exec cat {} +
  echo
  echo "### Machines"
  echo
  find "$1" -name machine.md -exec cat {} +
}

mkdir -p "$OUT"/{logs,outputs,threads,shots}
"$@"
case $1 in cli | server | app) machine "$1" ;; esac
