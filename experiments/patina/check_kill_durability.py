#!/usr/bin/env python3
import os, sys, glob

run_dir = sys.argv[1]
boots = sorted(glob.glob(os.path.join(run_dir, "boot-*")), key=lambda p: int(p.rsplit("-", 1)[1]))
if len(boots) < 2:
    # No kill/crash occurred in this run -> not judged (exit 0)
    sys.exit(0)

acked = set()
b1_stdout = os.path.join(boots[0], "stdout")
if os.path.exists(b1_stdout):
    for line in open(b1_stdout, "r", errors="replace"):
        if line.startswith("ACK "):
            acked.add(line.strip().split(" ", 1)[1])

recovered = set()
b2_stdout = os.path.join(boots[1], "stdout")
if os.path.exists(b2_stdout):
    for line in open(b2_stdout, "r", errors="replace"):
        if line.startswith("RECOVERED "):
            recovered.add(line.strip().split(" ", 1)[1])

missing = sorted(acked - recovered)
if missing:
    print(f"acked-write-lost: missing {len(missing)} acknowledged item(s) after SIGKILL: {missing[:5]}")
    sys.exit(1)
sys.exit(0)
