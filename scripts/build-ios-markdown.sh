#!/bin/bash
# Builds the Rust Markdown parser for iOS as a static XCFramework:
#   scripts/build-ios-markdown.sh           build, if the sources changed
#   scripts/build-ios-markdown.sh --check   fail if it is missing or stale
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
FRAMEWORK="$ROOT/ios/PhoenixMobile/Frameworks/PhoenixMarkdown.xcframework"
TARGETS=(aarch64-apple-ios aarch64-apple-ios-sim)

fail() {
    echo "error: $*" >&2
    exit 1
}

# What the library is built from: its sources, the locked versions of what it
# links, the profile and the toolchain.
source_hash() {
    cd "$ROOT"
    {
        find crates/phoenix-markdown/src crates/phoenix-markdown/Cargo.toml \
            crates/phoenix-markdown-ffi/src crates/phoenix-markdown-ffi/include \
            crates/phoenix-markdown-ffi/Cargo.toml \
            scripts/build-ios-markdown.sh rust-toolchain.toml Cargo.toml \
            -type f ! -name '.*' -print0 | LC_ALL=C sort -z | xargs -0 shasum -a 256
        awk 'BEGIN { RS = ""; ORS = "\n\n" }
             /name = "(pulldown-cmark|bitflags|memchr|unicase)"\n/' Cargo.lock
    } | shasum -a 256 | cut -d ' ' -f 1
}

# Whether the framework has both slices, as the project links them.
complete() {
    local slice
    for slice in ios-arm64 ios-arm64-simulator; do
        [ -s "$FRAMEWORK/$slice/libphoenix_markdown_ffi.a" ] &&
            [ -f "$FRAMEWORK/$slice/Headers/phoenix_markdown.h" ] &&
            [ -f "$FRAMEWORK/$slice/Headers/module.modulemap" ] || return 1
    done
}

HASH=$(source_hash)
BUILT=$(cat "$FRAMEWORK/SOURCE_HASH" 2>/dev/null || true)

if [ "${1:-}" = "--check" ]; then
    if [ ! -d "$FRAMEWORK" ]; then
        fail "the Markdown parser is not built. Run scripts/build-ios-markdown.sh"
    fi
    if [ "$HASH" != "$BUILT" ]; then
        fail "the Markdown parser is out of date. Run scripts/build-ios-markdown.sh"
    fi
    if ! complete; then
        fail "the Markdown parser is incomplete. Run scripts/build-ios-markdown.sh"
    fi
    case " ${ARCHS:-} " in
    *" x86_64 "*) fail "the Markdown parser is arm64 only: build for an arm64 simulator or device" ;;
    esac
    exit 0
fi
[ "$#" -eq 0 ] || fail "usage: $0 [--check]"

if [ "$HASH" = "$BUILT" ] && complete; then
    echo "up to date: $FRAMEWORK"
    exit 0
fi

PATH="$HOME/.cargo/bin:$PATH"
cd "$ROOT"
command -v rustup >/dev/null || fail "rustup is not installed: https://rustup.rs"
TOOLCHAIN=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
INSTALLED=$(rustup target list --installed --toolchain "$TOOLCHAIN")
for target in "${TARGETS[@]}"; do
    grep -qx "$target" <<<"$INSTALLED" ||
        fail "a Rust target is missing. Run: rustup target add --toolchain $TOOLCHAIN ${TARGETS[*]}"
done

export IPHONEOS_DEPLOYMENT_TARGET=17.0
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
LIBRARIES=()
for target in "${TARGETS[@]}"; do
    cargo "+$TOOLCHAIN" build --locked --package phoenix-markdown-ffi --profile ios \
        --target "$target" --target-dir "$TARGET_DIR"
    LIBRARIES+=(-library "$TARGET_DIR/$target/ios/libphoenix_markdown_ffi.a"
        -headers "$ROOT/crates/phoenix-markdown-ffi/include")
done

rm -rf "$FRAMEWORK"
xcodebuild -create-xcframework "${LIBRARIES[@]}" -output "$FRAMEWORK"
echo "$HASH" >"$FRAMEWORK/SOURCE_HASH"
