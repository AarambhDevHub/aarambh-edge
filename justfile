# https://github.com/casey/just
set shell := ["bash", "-cu"]

default:
    @just --list

# Run the whole stack locally (Ctrl+C stops everything)
dev *flags:
    scripts/dev.sh {{flags}}

# Format, lint and test everything
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

# End-to-end checks against a real running stack
e2e:
    cargo build --workspace
    scripts/e2e.sh

# Zero-downtime proxy upgrade demo
upgrade-demo:
    scripts/upgrade-demo.sh

# Containers
up:
    docker compose -f deploy/docker-compose.yml --env-file deploy/.env up --build -d
down:
    docker compose -f deploy/docker-compose.yml --env-file deploy/.env down
