#!/usr/bin/env bash
set -euo pipefail

out_bin="${OUT_BIN:-$HOME/busy_guest}"
base="crates/phoenix-ide/src/runtime"

if ! git diff --quiet -- "${base}.rs"; then
  echo "error: ${base}.rs has uncommitted changes; stash or commit first" >&2
  exit 1
fi

cleanup() {
  rm -f "${base}/busy_liveness.rs"
  git checkout -- "${base}.rs"
}
trap cleanup EXIT

cp experiments/patina/busy_liveness.rs "${base}/busy_liveness.rs"
echo '#[cfg(test)] mod busy_liveness;' >> "${base}.rs"

bin=$(
  CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked -p phoenix_ide --lib --no-run --message-format=json \
    | python3 -c 'import json,sys; print([m["executable"] for m in map(json.loads,sys.stdin) if m.get("reason")=="compiler-artifact" and m.get("target",{}).get("name")=="phoenix_ide" and m.get("executable")][-1])'
)
cp "$bin" "$out_bin"
echo "Built $out_bin"
