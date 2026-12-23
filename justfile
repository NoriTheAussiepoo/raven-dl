set windows-shell := ["pwsh", "-NoLogo", "-NoProfile", "-Command"]

# List the recipes.
default:
    @just --list --unsorted

# Debug build.
build:
    cargo build --workspace --locked

# Run from source, e.g. `just run -F URL`.
run *args:
    cargo run --locked --bin raven -- {{ args }}

# Offline tests only.
test:
    cargo test --workspace --locked

# Tests against the real YouTube, TikTok and Instagram (needs the network).
test-live:
    cargo test -p raven-dl --test live --locked -- --ignored

# Format check, lint and tests.
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked

# Apply formatting.
fmt:
    cargo fmt --all

# Check dependencies for known advisories (needs cargo-audit and the network).
audit:
    cargo audit

# Release build.
package:
    cargo build --workspace --release --locked

# Push this branch to a Linux test laptop and check it there.
remote-test host="fedora-test":
    git push {{ host }} HEAD
    ssh -o BatchMode=yes -o ConnectTimeout=5 {{ host }} 'cd ~/src/raven-dl && git switch {{ `git branch --show-current` }} && just check'
