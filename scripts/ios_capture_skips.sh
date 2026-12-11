#!/usr/bin/env bash
# Which iOS capture tests a pull request skips.
#
# Usage: ios_capture_skips.sh <repository root> [<file listing the changed paths, one a line>]
#
# Prints one "-skip-testing:..." argument a line for xcodebuild. With no changed-paths file
# (main), it prints nothing: every capture test runs. A pull request runs every capture test
# when it changed a path they all share, and otherwise the capture tests in the UI test
# files it changed and those whose file names a changed path in a
# "// Runs on a pull request when it changes: <path>" line.
#
# Fails only when there is no capture test, or a watched path does not exist.
set -euo pipefail
# Bash 3.2, as on a macOS runner: no associative arrays, and an empty array is expanded
# only through ${array[@]+...} under set -u.

root=${1:?usage: ios_capture_skips.sh <repository root> [<changed paths file>]}
changed_file=${2:-}
ui_tests="ios/PhoenixMobile/UITests"
watch_prefix='// Runs on a pull request when it changes: '
shared=(
  "ios/PhoenixMobile/UITests/PhoenixMobileFixtureUITests.swift"
  "ios/PhoenixMobile/Sources/Fixtures/FixtureHarness.swift"
  "ios/PhoenixMobile/Sources/PhoenixMobileApp.swift"
  ".github/workflows/ios.yml"
)

# Whether the pull request changed a path; used only as a condition.
changed() {
  [[ -n "$changed_file" ]] && grep -qxF -- "$1" "$changed_file"
}

# Each UI test file's capture tests, as file:name, and its watched paths, as file|path.
tests=()
watches=()
for file in "$root/$ui_tests"/*.swift; do
  if [[ ! -e "$file" ]]; then
    continue
  fi
  relative="$ui_tests/${file##*/}"
  while IFS= read -r line || [[ -n "$line" ]]; do
    if [[ "$line" == "$watch_prefix"* ]]; then
      path=${line#"$watch_prefix"}
      if [[ ! -e "$root/$path" ]]; then
        echo "$relative watches $path, which does not exist" >&2
        exit 1
      fi
      watches+=("$relative|$path")
    fi
    if [[ "$line" =~ func\ (test[A-Za-z0-9]*Captur[A-Za-z0-9]*) ]]; then
      tests+=("$relative:${BASH_REMATCH[1]}")
    fi
  done < "$file"
done

if [[ ${#tests[@]} -eq 0 ]]; then
  echo "no capture tests found in $ui_tests" >&2
  exit 1
fi

if [[ -z "$changed_file" ]]; then
  exit 0
fi

for path in "${shared[@]}"; do
  if changed "$path"; then
    echo "running every capture test: $path changed" >&2
    exit 0
  fi
done

for entry in "${tests[@]}"; do
  file=${entry%%:*}
  name=${entry#*:}
  hit=""
  if changed "$file"; then
    hit=$file
  else
    for watch in ${watches[@]+"${watches[@]}"}; do
      if [[ "${watch%%|*}" == "$file" ]] && changed "${watch#*|}"; then
        hit=${watch#*|}
        break
      fi
    done
  fi
  if [[ -n "$hit" ]]; then
    echo "running $name: $hit changed" >&2
  else
    echo "-skip-testing:PhoenixMobileFixtureUITests/PhoenixMobileFixtureUITests/$name"
  fi
done
