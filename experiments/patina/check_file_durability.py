#!/usr/bin/env python3
import glob, os, sys

run_dir = sys.argv[1]
boots = sorted(glob.glob(os.path.join(run_dir, "boot-*")), key=lambda p: int(p.rsplit("-", 1)[1]))
if len(boots) < 2:
    sys.exit(0)

max_acked = 0
b1_stdout = os.path.join(boots[0], "stdout")
if os.path.exists(b1_stdout):
    for line in open(b1_stdout, "r", errors="replace"):
        if line.startswith("ACK "):
            max_acked = max(max_acked, int(line.strip().split()[1]))

recovered = None
b2_stdout = os.path.join(boots[1], "stdout")
if os.path.exists(b2_stdout):
    for line in open(b2_stdout, "r", errors="replace"):
        if line.startswith("RECOVERED "):
            recovered = int(line.strip().split()[1])

if max_acked > 0 and (recovered is None or recovered < max_acked):
    print(f"acked-version-lost: acknowledged v{max_acked}, recovered v{recovered}")
    sys.exit(1)
sys.exit(0)
