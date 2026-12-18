#!/usr/bin/env bash
set -eu
# Only run in a disposable Linux checkout.
base=crates/phoenix-db/src
cp experiments/patina/sqlite_crash.rs "$base/sqlite_crash.rs"
grep -qx '#\[cfg(test)\] mod sqlite_crash;' "$base/lib.rs" || echo '#[cfg(test)] mod sqlite_crash;' >> "$base/lib.rs"
CARGO_PROFILE_TEST_DEBUG=0 cargo +1.95.0 test --locked -j4 -p phoenix-db --lib --no-run
cp target/debug/deps/phoenix_db-???????????????? "$HOME/db_guest"
