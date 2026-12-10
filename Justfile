# Local equivalent of CI, plus documentation checks. Run `just` to list recipes.

default:
    @just --list

# Formatting, lints, rustdoc, documentation, and the test suite
check: fmt-check docs-links clippy doc docs-check test

# Apply rustfmt
fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

clippy:
    cargo clippy --workspace --exclude portage-bench --all-targets -- -D warnings

# Rustdoc warnings (broken links, bad code blocks) are hard errors in CI
doc:
    RUSTDOCFLAGS='-D warnings' cargo doc --workspace --exclude portage-bench --no-deps

# Unit, integration and doc tests (what CI's test job runs)
test:
    cargo test --workspace --exclude portage-bench

# Regenerate the CLI reference in docs/user/cli and docs/user/cargo-eb from what the derives write
docs:
    WINNOW_ARGS_SPEC="$PWD/target/cli-spec/em-$(date +%s%N)" UPDATE_CLI_DOCS=1 cargo test -p portage-cli --test cli_docs
    WINNOW_ARGS_SPEC="$PWD/target/cli-spec/cargo-eb-$(date +%s%N)" UPDATE_CLI_DOCS=1 cargo test -p cargo-eb --test cli_docs

# Fail if the generated CLI reference is stale; regenerates in place
docs-check:
    #!/usr/bin/env bash
    set -euo pipefail
    before=$(mktemp -d)
    trap 'rm -rf "$before"' EXIT
    cp -r docs/user/cli/. "$before/cli"
    cp -r docs/user/cargo-eb/. "$before/cargo-eb"
    WINNOW_ARGS_SPEC="$PWD/target/cli-spec/em-$(date +%s%N)" UPDATE_CLI_DOCS=1 cargo test -q -p portage-cli --test cli_docs
    WINNOW_ARGS_SPEC="$PWD/target/cli-spec/cargo-eb-$(date +%s%N)" UPDATE_CLI_DOCS=1 cargo test -q -p cargo-eb --test cli_docs
    if ! diff -r "$before/cli" docs/user/cli >/dev/null || ! diff -r "$before/cargo-eb" docs/user/cargo-eb >/dev/null; then
        echo "the generated CLI reference was out of date and has been regenerated; review and commit it" >&2
        exit 1
    fi

# Build the project site from docs/, staged into target/site-src by site/stage.py, into target/site
site:
    python3 site/stage.py
    guidebook build target/site-src -o target/site

# Preview the site on port 3000; guidebook binds 0.0.0.0 and serves the staged copy, so rerun after editing docs/
site-serve:
    python3 site/stage.py
    guidebook serve target/site-src -p 3000

# Dead links and doc paths in Markdown and Rust doc comments
docs-links:
    ./check-doc-links.py
