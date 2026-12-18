#!/usr/bin/env bash
set -euo pipefail

# Build phoenix-tools and phoenix-llm test binaries with Rung 2 Patina harnesses spliced in.
# Restores the working tree on exit; intended for a Linux host/VM running Patina.
out_tools="${OUT_TOOLS_BIN:-$HOME/tools_guest}"
out_llm="${OUT_LLM_BIN:-$HOME/llm_guest}"
patch_rs="crates/phoenix-tools/src/patch.rs"
llm_rs="crates/phoenix-llm/src/lib.rs"

if ! git diff --quiet -- "$patch_rs" "$llm_rs"; then
  echo "error: $patch_rs or $llm_rs has uncommitted changes; stash or commit first" >&2
  exit 1
fi

cleanup() {
  rm -f crates/phoenix-tools/src/patch/patch_crash.rs crates/phoenix-llm/src/codex_auth_crash.rs
  git checkout -- "$patch_rs" "$llm_rs"
}
trap cleanup EXIT

cp experiments/patina/patch_crash.rs crates/phoenix-tools/src/patch/patch_crash.rs
echo '#[cfg(test)] mod patch_crash;' >> "$patch_rs"

cp experiments/patina/codex_auth_crash.rs crates/phoenix-llm/src/codex_auth_crash.rs
echo '#[cfg(test)] mod codex_auth_crash;' >> "$llm_rs"

tools_bin=$(
  CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked -p phoenix-tools --lib --no-run --message-format=json \
    | python3 -c 'import json,sys; print([m["executable"] for m in map(json.loads,sys.stdin) if m.get("reason")=="compiler-artifact" and m.get("target",{}).get("name")=="phoenix_tools" and m.get("executable")][-1])'
)
cp "$tools_bin" "$out_tools"

llm_bin=$(
  CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked -p phoenix-llm --lib --no-run --message-format=json \
    | python3 -c 'import json,sys; print([m["executable"] for m in map(json.loads,sys.stdin) if m.get("reason")=="compiler-artifact" and m.get("target",{}).get("name")=="phoenix_llm" and m.get("executable")][-1])'
)
cp "$llm_bin" "$out_llm"

echo "Built $out_tools and $out_llm"
