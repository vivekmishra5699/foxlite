#!/usr/bin/env bash
# `cargo test`, all of it even when something fails. What failed is shown on
# the run's page too (an annotation), where it can be read without the log.
set -uo pipefail
log="${RUNNER_TEMP:-/tmp}/cargo-test.log"
cargo test --locked --no-fail-fast --manifest-path src-tauri/Cargo.toml 2>&1 | tee "$log" && exit 0
what=$(grep -A4 'panicked at' "$log" || tail -n 20 "$log")
what=$(printf '%s\n' "$what" | tr -d '\r' | cut -c1-300 | head -n 60 | sed 's/%/%25/g' | awk '{printf "%s%%0A", $0}')
echo "::error title=tests::$what"
exit 1
