set shell := ["bash", "-euo", "pipefail", "-c"]

# Where cargo builds: a target-dir from cargo config or CARGO_TARGET_DIR moves it.
target_dir := `cargo metadata --format-version 1 --no-deps | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])'`
msrv := `sed -n 's/^rust-version = "\([^"]*\)"/\1/p' Cargo.toml | head -1`

default:
    @just --list

# Run the explorer on PATH
run PATH=".":
    cargo run --bin grav -- {{PATH}}

build:
    cargo build --locked

release:
    cargo build --release --locked

test:
    cargo nextest run --workspace --all-features --locked
    cargo test --workspace --all-features --locked --doc

fmt:
    cargo fmt --all

lint:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
    cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings

doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked

msrv:
    cargo +{{msrv}} check --workspace --all-targets --all-features --locked

# Review CLI output snapshots after an intended change
snapshots:
    cargo insta test --test snapshots --review

# Fuzz TARGET (snapshot, units, history, glob, tree_json, plugin_manifest or keymap)
# for SECONDS; needs nightly and cargo-fuzz
fuzz TARGET="snapshot" SECONDS="60":
    mkdir -p fuzz/corpus/{{TARGET}} fuzz/seeds/{{TARGET}}
    cd fuzz && cargo +nightly fuzz run {{TARGET}} corpus/{{TARGET}} seeds/{{TARGET}} -- -max_total_time={{SECONDS}}

supply-chain:
    cargo deny check
    cargo deny --manifest-path fuzz/Cargo.toml --config fuzz/deny.toml check
    cargo machete

# The fuzz targets must keep building (running them needs nightly)
fuzz-build:
    cargo check --manifest-path fuzz/Cargo.toml --locked --bins

# The Python scripts' own tests; the shell tests need `just build` first
scripts-test:
    python3 -m unittest discover -s scripts -p 'test_*.py'

# Third-party notices for TARGET, as the release archives carry them (needs cargo-about 0.9.2)
notices TARGET="x86_64-unknown-linux-gnu":
    python3 scripts/generate-notices.py --target {{TARGET}} --output THIRD-PARTY-NOTICES.html

coverage:
    cargo llvm-cov nextest --workspace --all-features --html

semver:
    cargo semver-checks --workspace --exclude gravityfile

# Package and build every crate as crates.io will see it.
#
# To release: set the workspace version, rename `[Unreleased]` in
# CHANGELOG.md, merge to main, `cargo publish --workspace` from main, then
# push the tag `vX.Y.Z`, which builds the binaries and the GitHub release.
publish-check:
    cargo publish --workspace --dry-run --locked

# Unix PTY smoke test of terminal setup and restoration
smoke: release
    python3 scripts/terminal-smoke.py "{{target_dir}}/release/grav"

# Everything CI runs, locally. Needs ncdu and jq (ncdu-interop), cargo-about
# (notices), cargo-llvm-cov, cargo-semver-checks, cargo-deny and cargo-machete.
ci: lint test doc msrv supply-chain publish-check semver coverage fuzz-build scripts-test notices ncdu-interop smoke

# Check ncdu dump compatibility against ncdu itself (needs ncdu and jq)
ncdu-interop: build
    scripts/ncdu-interop.sh "{{target_dir}}/debug/grav"
