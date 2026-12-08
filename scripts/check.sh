#!/usr/bin/env bash
# Quality gate: the same checks CI runs. Run before every commit.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --quiet
for example in examples/*.writ std/*.writ; do
    ./target/debug/writ fmt --check "$example"
done
echo "quality gate: ok"
