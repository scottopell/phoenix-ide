#!/bin/bash
# Usage: measure.sh LABEL COMMAND...   Samples memory and swap while COMMAND runs.
set -uo pipefail
label=$1; shift
out=evidence/$label; mkdir -p "$out"
sample() {
  while :; do
    if [[ "$(uname)" == Darwin ]]; then
      echo "$(date +%s) $(sysctl -n vm.swapusage) | $(memory_pressure -Q 2>/dev/null | tail -1) | rustc=$(pgrep -x rustc | wc -l | tr -d ' ') rss_kb=$(ps axo rss=,comm= | awk '/rustc/{s+=$1} END{print s+0}')"
    else
      echo "$(date +%s) $(free -m | awk '/Swap/{print "swap_used_mb="$3} /Mem/{print "mem_used_mb="$3}' | xargs) rustc=$(pgrep -xc rustc)"
    fi
    sleep 10
  done
}
sample > "$out/memory.txt" & sampler=$!
start=$(date +%s)
"$@" 2>&1 | while IFS= read -r line; do echo "$(date +%s) $line"; done | tee "$out/log.txt"
status=${PIPESTATUS[0]}
echo "seconds=$(( $(date +%s) - start )) status=$status" | tee "$out/result.txt"
kill "$sampler"
cp target/cargo-timings/cargo-timing.html "$out/" 2>/dev/null
python3 - "$out" <<'PY' | tee -a "$out/result.txt"
import json, re, sys
from pathlib import Path
out = Path(sys.argv[1]); html = out / "cargo-timing.html"
if html.exists():
    units = json.loads(re.search(r"const UNIT_DATA = (\[.*?\]);\n", html.read_text(), re.S).group(1))
    for u in sorted(units, key=lambda u: -u["duration"])[:14]:
        print(f"{u['start']:8.0f}s +{u['duration']:7.0f}s {u['name']} {u['target']}")
swap = [float(m.group(1)) for m in re.finditer(r"used = ([\d.]+)M", (out / "memory.txt").read_text())]
rss = [int(m.group(1)) for m in re.finditer(r"rss_kb=(\d+)", (out / "memory.txt").read_text())]
if swap: print("swap_used_mb start/peak", swap[0], max(swap))
if rss: print("rustc_rss_mb peak", max(rss) // 1024)
PY
exit "$status"
