#!/usr/bin/env bash
set -eu
# Only run in a disposable Linux checkout.
base=crates/phoenix-ide/src/runtime/executor/concurrent_tools_tests
cp experiments/patina/stop.rs "$base/stop.rs"
grep -qx 'mod stop;' "$base.rs" || echo 'mod stop;' >> "$base.rs"
CARGO_PROFILE_TEST_DEBUG=0 cargo +1.95.0 test --locked -j4 -p phoenix_ide --lib --no-run
cp target/debug/deps/phoenix_ide-???????????????? "$HOME/guest"
