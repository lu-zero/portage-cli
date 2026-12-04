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

# Regenerate the CLI reference in docs/user/cli from what em's derives write
docs:
    WINNOW_ARGS_SPEC="$PWD/target/cli-spec/$(date +%s%N)" UPDATE_CLI_DOCS=1 cargo test -p portage-cli --test cli_docs

# Fail if docs/user/cli is stale by content (CI only checks the page set); regenerates in place
docs-check:
    #!/usr/bin/env bash
    set -euo pipefail
    before=$(mktemp -d)
    trap 'rm -rf "$before"' EXIT
    cp -r docs/user/cli/. "$before"
    WINNOW_ARGS_SPEC="$PWD/target/cli-spec/$(date +%s%N)" UPDATE_CLI_DOCS=1 cargo test -q -p portage-cli --test cli_docs
    if ! diff -r "$before" docs/user/cli >/dev/null; then
        echo "docs/user/cli was out of date and has been regenerated; review and commit it" >&2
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
