#!/usr/bin/env bash
set -euo pipefail

out_bin="${OUT_BIN:-$HOME/pool_guest}"
base="crates/phoenix-db/src"

if ! git diff --quiet -- "${base}/lib.rs"; then
  echo "error: ${base}/lib.rs has uncommitted changes; stash or commit first" >&2
  exit 1
fi

cleanup() {
  rm -f "${base}/pool_contention.rs"
  git checkout -- "${base}/lib.rs"
}
trap cleanup EXIT

cp experiments/patina/pool_contention.rs "${base}/pool_contention.rs"
echo '#[cfg(test)] mod pool_contention;' >> "${base}/lib.rs"

bin=$(
  CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked -p phoenix-db --lib --no-run --message-format=json \
    | python3 -c 'import json,sys; print([m["executable"] for m in map(json.loads,sys.stdin) if m.get("reason")=="compiler-artifact" and m.get("target",{}).get("name")=="phoenix_db" and m.get("executable")][-1])'
)
cp "$bin" "$out_bin"
echo "Built $out_bin"
