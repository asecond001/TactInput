#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
python3 scripts/build_base_dicts.py
cargo test --release --locked -p tact-core -p tact-sync --features tact-core/uniffi,tact-sync/uniffi --all-targets -- --test-threads=1
cargo clippy --locked -p tact-core -p tact-sync --features tact-core/uniffi,tact-sync/uniffi --all-targets -- -D warnings
