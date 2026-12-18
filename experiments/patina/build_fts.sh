#!/usr/bin/env bash
set -euo pipefail

# Build the phoenix-db unit-test binary with experiments/patina/fts_crash.rs spliced in.
# Restores the working tree on exit; intended for a Linux host/VM running Patina.
out_bin="${OUT_BIN:-$HOME/fts_guest}"
base="crates/phoenix-db/src"

if ! git diff --quiet -- "${base}/lib.rs"; then
  echo "error: ${base}/lib.rs has uncommitted changes; stash or commit first" >&2
  exit 1
fi

cleanup() {
  rm -f "${base}/fts_crash.rs" "${base}/sqlite_crash.rs"
  git checkout -- "${base}/lib.rs"
}
trap cleanup EXIT

cp experiments/patina/sqlite_crash.rs "${base}/sqlite_crash.rs"
cp experiments/patina/fts_crash.rs "${base}/fts_crash.rs"
echo '#[cfg(test)] mod sqlite_crash;' >> "${base}/lib.rs"
echo '#[cfg(test)] mod fts_crash;' >> "${base}/lib.rs"

bin=$(
  CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked -p phoenix-db --lib --no-run --message-format=json \
    | python3 -c 'import json,sys; print([m["executable"] for m in map(json.loads,sys.stdin) if m.get("reason")=="compiler-artifact" and m.get("target",{}).get("name")=="phoenix_db" and m.get("executable")][-1])'
)
cp "$bin" "$out_bin"
echo "Built $out_bin"
