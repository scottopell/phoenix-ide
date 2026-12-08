#!/usr/bin/env bash
# CI-only candidate build; does not start the server or operate on databases.
set -euo pipefail
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_OS:-} == Linux ]]
[[ ${HEAD_SHA:-} =~ ^[0-9a-f]{40}$ ]]
: "${CANDIDATE_DIR:?}" "${CARGO_TARGET_DIR:?}" "${RUNNER_TEMP:?}"
[[ $(git rev-parse HEAD) == "$HEAD_SHA" ]]
[[ -z $(git status --porcelain) ]]
# No restored target directory: each run must compile its own candidate.
[[ ! -e "$CARGO_TARGET_DIR" && ! -e "$CANDIDATE_DIR" ]]
mkdir -p "$CANDIDATE_DIR"
target=x86_64-unknown-linux-musl
binary="phoenix_ide-$target"
symbols="$binary-debug"

c_without_debug=()
for package in aws-lc-sys libsqlite3-sys ring sys-info zstd-sys; do
  c_without_debug+=(--config "profile.release-min.package.$package.debug=false")
done
cargo rustc "${c_without_debug[@]}" -p phoenix_ide --bin phoenix_ide --profile release-min \
  --features phoenix_ide/datadog-tracing --target "$target" -- -C link-arg=-Wl,--build-id=sha1
[[ -z $(git status --porcelain) ]]
built="$CARGO_TARGET_DIR/$target/release-min/phoenix_ide"
objcopy --only-keep-debug --compress-debug-sections=zlib "$built" "$CANDIDATE_DIR/$symbols"
strip --strip-all -o "$CANDIDATE_DIR/$binary" "$built"
objcopy --add-gnu-debuglink="$CANDIDATE_DIR/$symbols" "$CANDIDATE_DIR/$binary"

build_id() { readelf -n "$1" | sed -n 's/^ *Build ID: //p'; }
id=$(build_id "$built")
[[ $id =~ ^[0-9a-f]{40}$ ]]
[[ $(build_id "$CANDIDATE_DIR/$binary") == "$id" ]]
[[ $(build_id "$CANDIDATE_DIR/$symbols") == "$id" ]]
export BUILD_ID="$id"
for artifact in "$built" "$CANDIDATE_DIR/$binary"; do
  objcopy -O binary --only-section=.text "$artifact" "$RUNNER_TEMP/baseline-text"
  test -s "$RUNNER_TEMP/baseline-text"
  sha256sum < "$RUNNER_TEMP/baseline-text"
done > "$RUNNER_TEMP/baseline-text-hashes"
[[ $(sort -u "$RUNNER_TEMP/baseline-text-hashes" | wc -l) -eq 1 ]]
readelf -SW "$CANDIDATE_DIR/$binary" > "$RUNNER_TEMP/baseline-sections"
grep -F .gnu_debuglink "$RUNNER_TEMP/baseline-sections"
if grep -E ' \.(debug_|symtab)' "$RUNNER_TEMP/baseline-sections" | grep -vF .debug_gdb_scripts; then
  echo 'Candidate still contains debug sections' >&2
  exit 1
fi
nm "$CANDIDATE_DIR/$symbols" > "$RUNNER_TEMP/baseline-symbols"
awk '$2 ~ /^[tT]$/ && /phoenix_ide/ && n++ < 200 {print "0x" $1}' \
  "$RUNNER_TEMP/baseline-symbols" > "$RUNNER_TEMP/baseline-addresses"
addr2line -e "$CANDIDATE_DIR/$symbols" < "$RUNNER_TEMP/baseline-addresses" > "$RUNNER_TEMP/baseline-lines"
tried=$(wc -l < "$RUNNER_TEMP/baseline-addresses")
resolved=$(grep -cE '\.rs:[1-9]' "$RUNNER_TEMP/baseline-lines" || true)
[[ $tried -ge 100 && $((resolved * 2)) -ge $tried ]]
file "$CANDIDATE_DIR/$binary" | grep -E 'ELF 64-bit.*x86-64.*(statically linked|static-pie linked)'
"$CANDIDATE_DIR/$binary" --build-identity > "$CANDIDATE_DIR/build-identity.json"

python3 - <<'PY'
import hashlib
import json
import os
from pathlib import Path
import subprocess


def command(*args):
    return subprocess.check_output(args, text=True).strip()


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


out = Path(os.environ['CANDIDATE_DIR'])
head = os.environ['HEAD_SHA']
identity = json.loads((out / 'build-identity.json').read_text())
assert identity['git_sha'] == head, identity
assert command('git', 'rev-parse', 'HEAD') == head
assert not command('git', 'status', '--porcelain')
# Include the musl wrapper's specs and the underlying compiler's defaults.
compiler = {}
for cc in ('x86_64-linux-musl-gcc', 'gcc', 'g++'):
    resolved = command('readlink', '-f', command('which', cc))
    specs = command(cc, '-dumpspecs')
    compiler[cc] = {
        'path': command('which', cc),
        'resolved_path': resolved,
        'version': command(cc, '--version'),
        'machine': command(cc, '-dumpmachine'),
        'target_defaults': command(cc, '-Q', '--help=target'),
        'baseline_target_options': command(cc, '-march=x86-64', '-mtune=generic', '-Q', '--help=target'),
        'compiler_sha256': sha256(resolved),
        'specs': specs,
        'specs_sha256': hashlib.sha256(specs.encode()).hexdigest(),
        'package_owner': command('dpkg-query', '-S', resolved),
    }
# The wrapper uses an external specs file not included in gcc -dumpspecs.
spec_paths = command('dpkg-query', '-L', 'musl-dev').splitlines()
external_specs = {
    p: {'sha256': sha256(p), 'contents': Path(p).read_text()}
    for p in spec_paths if p.endswith('.specs') and Path(p).is_file()
}
assert external_specs, 'musl compiler specs missing'
tracked = command('git', 'ls-files', 'Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml',
                  '.cargo', 'crates/*/Cargo.toml', 'ui/package.json', 'ui/pnpm-lock.yaml',
                  '.github/workflows/qualify-linux-baseline.yml',
                  'docs/qa/systemd-prefix65-to201/build_baseline_candidate.sh').splitlines()
manifest = {
    'purpose': 'CI-only Linux baseline qualification; not a release or deployment',
    'source_sha': head,
    'source_clean': True,
    'build_identity': identity,
    'target': 'x86_64-unknown-linux-musl',
    'build_id': os.environ['BUILD_ID'],
    'profile': 'release-min',
    'package': 'phoenix_ide',
    'binary': 'phoenix_ide',
    'features': ['phoenix_ide/datadog-tracing'],
    'default_features': True,
    'c_package_debug_false': ['aws-lc-sys', 'libsqlite3-sys', 'ring', 'sys-info', 'zstd-sys'],
    'rustc_extra_flags': ['-C', 'link-arg=-Wl,--build-id=sha1'],
    'environment': {k: os.environ[k] for k in (
        'CFLAGS_x86_64_unknown_linux_musl', 'CXXFLAGS_x86_64_unknown_linux_musl',
        'CC_x86_64_unknown_linux_musl', 'CARGO_PROFILE_RELEASE_MIN_DEBUG',
        'CARGO_PROFILE_RELEASE_MIN_STRIP')},
    'toolchain': {name: command(*args) for name, args in {
        'rustc': ('rustc', '-vV'), 'cargo': ('cargo', '-V'),
        'node': ('node', '--version'), 'pnpm': ('pnpm', '--version'),
        'binutils': ('objcopy', '--version'),
    }.items()},
    'compiler': compiler,
    'musl_external_specs': external_specs,
    'installed_packages': command('dpkg-query', '-W', '-f=${binary:Package}\t${Version}\n'),
    'source_file_sha256': {p: sha256(p) for p in tracked},
    'sha256': {p.name: sha256(p) for p in sorted(out.iterdir()) if p.is_file()},
    'ci': {k: os.environ[k] for k in ('GITHUB_REPOSITORY', 'GITHUB_RUN_ID', 'GITHUB_RUN_ATTEMPT')},
}
(out / 'manifest.json').write_text(json.dumps(manifest, indent=2, sort_keys=True) + '\n')
PY
[[ -z $(git status --porcelain) ]]
