#!/usr/bin/env bash
set -euo pipefail

# Build the phoenix_ide unit-test binary with experiments/patina/sse_server.rs spliced in.
# Restores the working tree on exit; intended for a Linux host/VM running Patina.
out_bin="${OUT_BIN:-$HOME/sse_guest}"
handlers="crates/phoenix-ide/src/api/handlers.rs"

if ! git diff --quiet -- "$handlers"; then
  echo "error: $handlers has uncommitted changes; stash or commit first" >&2
  exit 1
fi

cleanup() {
  git checkout -- "$handlers"
}
trap cleanup EXIT

python3 -c '
s = open("crates/phoenix-ide/src/api/handlers.rs").read()
anchor = "async fn cancel_rejects_awaiting_user_response_without_dispatching_invalid_transition()"
idx = s.index(anchor)
pos = s.rindex("#[tokio::test]", 0, idx)
add = open("experiments/patina/sse_server.rs").read()
open("crates/phoenix-ide/src/api/handlers.rs", "w").write(s[:pos] + add + "\n\n    " + s[pos:])
'

bin=$(
  CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked -p phoenix_ide --lib --no-run --message-format=json \
    | python3 -c 'import json,sys; print([m["executable"] for m in map(json.loads,sys.stdin) if m.get("reason")=="compiler-artifact" and m.get("target",{}).get("name")=="phoenix_ide" and m.get("executable")][-1])'
)
cp "$bin" "$out_bin"
echo "Built $out_bin"
