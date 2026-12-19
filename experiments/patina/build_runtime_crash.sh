#!/usr/bin/env bash
set -euo pipefail

# Build the phoenix_ide unit-test binary with experiments/patina/runtime_crash.rs spliced in.
# Restores the working tree on exit; intended for a Linux host/VM running Patina.
out_bin="${OUT_BIN:-$HOME/runtime_guest}"
base="crates/phoenix-ide/src/runtime"

if ! git diff --quiet -- "${base}.rs"; then
  echo "error: ${base}.rs has uncommitted changes; stash or commit first" >&2
  exit 1
fi

cleanup() {
  rm -f "${base}/runtime_crash.rs"
  git checkout -- "${base}.rs"
}
trap cleanup EXIT

cp experiments/patina/runtime_crash.rs "${base}/runtime_crash.rs"
echo '#[cfg(test)] mod runtime_crash;' >> "${base}.rs"

bin=$(
  CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked -p phoenix_ide --lib --no-run --message-format=json \
    | python3 -c 'import json,sys; print([m["executable"] for m in map(json.loads,sys.stdin) if m.get("reason")=="compiler-artifact" and m.get("target",{}).get("name")=="phoenix_ide" and m.get("executable")][-1])'
)
cp "$bin" "$out_bin"
echo "Built $out_bin"
