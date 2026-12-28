#!/usr/bin/env bash
# Full local quality gate for Hayate.
#
# Usage:
#   scripts/check.sh                 # Rust + generated tables + C++ engine
#   HAYATE_SKIP_ENGINE=1 scripts/check.sh
#
# Every step is fail-fast and prints a single header line so CI logs stay
# readable. The same steps are mirrored in .github/workflows/ci.yml.
set -euo pipefail

jobs="${JOBS:-1}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-$jobs}"
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-$jobs}"

cd "$(dirname "${BASH_SOURCE[0]}")/.."

step() {
    printf '\n==> %s\n' "$*"
}

step "generated keyboard tables are up to date"
python3 scripts/gen-rust-data.py --check

step "rustfmt"
cargo fmt --all -- --check

step "clippy (warnings are errors)"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "rust tests (unit + integration)"
cargo test --workspace --locked --no-fail-fast

if [[ "${HAYATE_SKIP_ENGINE:-0}" != "1" ]]; then
    step "C++23 engine configure + build"
    cmake -S engine -B engine/build -DCMAKE_BUILD_TYPE=Release -DHAYATE_NATIVE=OFF
    cmake --build engine/build -j "$jobs"
    step "C++23 engine tests"
    ctest --test-dir engine/build --output-on-failure
fi

step "all checks passed"
