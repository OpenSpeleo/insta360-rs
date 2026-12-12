#!/usr/bin/env bash
# Qualification must execute a real test even when feature filters change.
set -euo pipefail
log="$(mktemp)"
trap 'rm -f "$log"' EXIT
cargo test --locked "$@" --test x4_recording -- --ignored | tee "$log"
grep -Eq '^test result: ok\. [1-9][0-9]* passed' "$log"
