#!/usr/bin/env bash
set -eu
run_dir="$1"
patina_bin="${PATINA_BIN:-$HOME/bridge/target/release/patina}"
guest_bin="${GUEST_BIN:-$HOME/fts_guest}"
boot_dir="$run_dir/boot-1"
[ -d "$boot_dir" ] || exit 0
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"$patina_bin" inspect tree "$boot_dir" "$tmp" >/dev/null
[ -f "$tmp/phoenix.db" ] || exit 0
PHOENIX_PATINA_DB="$tmp/phoenix.db" "$guest_bin" --exact fts_crash::fts_verify_and_reconcile_only --ignored >/dev/null 2>&1
