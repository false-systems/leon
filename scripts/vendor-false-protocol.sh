#!/bin/sh
# Usage: scripts/vendor-false-protocol.sh --check | <false-protocol-checkout> <commit>
scripts=$(dirname "$0")
exec cargo run --quiet --locked --manifest-path "$scripts/false-protocol-vendor/Cargo.toml" -- "$scripts/../vendor" "$@"
