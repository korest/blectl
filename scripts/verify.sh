#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features --target-dir target/test-backend -- -D warnings
cargo test --locked
cargo test --locked --features test-backend --target-dir target/test-backend
cargo build --locked
cargo build --locked --features test-backend --target-dir target/test-backend
case "$(uname -s)" in
    Darwin|Linux|*BSD)
        python3 tests/connect_pty.py
        python3 -B tests/reconnect_pty.py
        ;;
esac
git diff --check
