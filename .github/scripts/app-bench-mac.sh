#!/bin/bash
# The Mac app's start time and what it uses when idle (app-bench.yml). Old and new are
# $BENCH/old/freemkv.app and $BENCH/new/freemkv.app; the lines are those of app-bench.sh.
set -euo pipefail

BENCH=${BENCH:-$PWD/bench} OUT=${OUT:-$PWD/results} ROUNDS=${ROUNDS:-3}
mkdir -p "$OUT/shots"

rec() { printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$@" >> "$OUT/data.tsv"; }
sides() { if (($1 % 2)); then echo old new; else echo new old; fi; }

# Starts an app and waits for a window of its own on the screen: its process, and the ms.
cat > "$BENCH/launch.swift" <<'SWIFT'
import CoreGraphics
import Foundation

let app = Process()
app.executableURL = URL(fileURLWithPath: CommandLine.arguments[1])
app.standardOutput = FileHandle.nullDevice
app.standardError = FileHandle.nullDevice
let start = DispatchTime.now().uptimeNanoseconds
try app.run()
func shown() -> Bool {
    let all = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    return all.contains { w in
        let box = w[kCGWindowBounds as String] as? [String: Double] ?? [:]
        return w[kCGWindowOwnerPID as String] as? Int32 == app.processIdentifier
            && w[kCGWindowLayer as String] as? Int == 0 && (box["Width"] ?? 0) > 500
    }
}
while !shown() {
    let waited = DispatchTime.now().uptimeNanoseconds - start
    guard app.isRunning, waited < 60_000_000_000 else {
        FileHandle.standardError.write(Data("no window\n".utf8))
        app.terminate()
        exit(1)
    }
    usleep(1000)
}
print(app.processIdentifier, Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6)
SWIFT
swiftc -O -o "$BENCH/launch" "$BENCH/launch.swift"

launch() {
  "$BENCH/launch" "$BENCH/$1/freemkv.app/Contents/MacOS/freemkv" > "$OUT/launched"
  read -r PID MS < "$OUT/launched"
}
quit() { kill "$PID"; while kill -0 "$PID" 2>/dev/null; do sleep 0.1; done; sleep 1; }

# Processor time so far, in ms: ps has it as minutes:seconds.hundredths.
cpu_ms() { ps -o time= -p "$1" | awk -F: '{ for (i = 1; i <= NF; i++) s = s * 60 + $i; print s * 1000 }'; }

for side in old new old new; do launch "$side"; sleep 3; quit; done
for round in 1 2 3 4 5 6 7 8 9 10; do
  for side in $(sides "$round"); do
    launch "$side"
    rec "Desktop app (Mac): start" "Time until the window is there" ms "$side" "$round" "$MS"
    sleep 1; quit
  done
done
section="Desktop app (Mac): idle, nothing open"
for round in $(seq "$ROUNDS"); do
  for side in $(sides "$round"); do
    launch "$side"
    sleep 20
    [ "$round" -gt 1 ] || screencapture -x "$OUT/shots/mac, $side.png" || true
    # shellcheck disable=SC2024  # the folder is ours
    sudo footprint -f bytes -p "$PID" > "$OUT/footprint, $side.txt"
    # The number Activity Monitor shows as "Memory".
    bytes=$(sed -n 's/.*Footprint: \([0-9]*\) B.*/\1/p' "$OUT/footprint, $side.txt" | head -n 1)
    rec "$section" "Memory (as Activity Monitor shows it)" MB "$side" "$round" "$(echo "$bytes" | awk '{ print $1 / 1e6 }')"
    rec "$section" "Memory (RSS)" MB "$side" "$round" "$(ps -o rss= -p "$PID" | awk '{ print $1 * 1024 / 1e6 }')"
    before=$(cpu_ms "$PID"); sleep 60; after=$(cpu_ms "$PID")
    rec "$section" "CPU" "ms per minute" "$side" "$round" "$(echo "$before $after" | awk '{ print $2 - $1 }')"
    rec "$section" "Threads" "" "$side" "$round" "$(($(ps -M -p "$PID" | wc -l) - 1))"
    quit
  done
done
echo "- Mac app: $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) threads, macOS $(sw_vers -productVersion)" > "$OUT/machine.md"
