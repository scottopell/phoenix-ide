#!/usr/bin/env bash
set -euo pipefail

# Build the phoenix_ide unit-test binary with experiments/patina/federation_cluster.rs spliced in.
# Restores the working tree on exit; intended for a Linux host/VM running Patina.
out_bin="${OUT_BIN:-$HOME/fed_guest}"
fed_mod="crates/phoenix-ide/src/api/federation_two_instance.rs"
fed_dir="crates/phoenix-ide/src/api/federation_two_instance"

if ! git diff --quiet -- "$fed_mod"; then
  echo "error: $fed_mod has uncommitted changes; stash or commit first" >&2
  exit 1
fi

cleanup() {
  rm -f "${fed_dir}/federation_cluster.rs"
  git checkout -- "$fed_mod"
}
trap cleanup EXIT

cp experiments/patina/federation_cluster.rs "${fed_dir}/federation_cluster.rs"
echo 'mod federation_cluster;' >> "$fed_mod"

bin=$(
  CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked -p phoenix_ide --lib --no-run --message-format=json \
    | python3 -c 'import json,sys; print([m["executable"] for m in map(json.loads,sys.stdin) if m.get("reason")=="compiler-artifact" and m.get("target",{}).get("name")=="phoenix_ide" and m.get("executable")][-1])'
)
cp "$bin" "$out_bin"
echo "Built $out_bin"
