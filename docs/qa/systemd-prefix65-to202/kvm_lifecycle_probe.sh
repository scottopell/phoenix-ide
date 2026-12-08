#!/usr/bin/env bash
# Execution requires separate approval; rendering alone does not run a guest.
if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then
  echo 'Run this script; do not source it.' >&2
  return 2
fi
set -Eeuo pipefail
umask 077
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
script=$(mktemp "${TMPDIR:-/tmp}/phoenix-target202-transport.XXXXXXXX")
trap 'rm -f -- "$script"' EXIT
# transport.py exclusively creates its output to avoid accidental overwrites.
rm -- "$script"
python3 "$script_dir/transport.py" "$script"
bash "$script" "$@"
