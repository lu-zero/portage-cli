//! Generate `docs/user/cargo-eb/` from what `cargo eb`'s derives write.
//!
//! The page comes from the fragments winnow-args' derives write when
//! cargo-eb is compiled with `WINNOW_ARGS_SPEC` set: `just docs` and
//! `just docs-check` set it. Unset, there is nothing to render.
//!
//! Refresh the committed page with `just docs`.

use std::fs;
use std::path::{Path, PathBuf};

use winnow_args_spec::Catalog;

const GENERATED_HEADER: &str = "<!-- @generated from cargo eb's command line; do not edit -->\n";

fn docs_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("cargo-eb is a workspace member")
        .join("docs/user/cargo-eb")
}

/// `cargo eb`'s command line as the derives documented it, when this build
/// wrote the fragments.
fn documented() -> Option<winnow_args_spec::Command> {
    let dir = option_env!("WINNOW_ARGS_SPEC").filter(|dir| !dir.is_empty())?;
    let catalog = Catalog::load(Path::new(dir)).unwrap_or_else(|err| panic!("{err}"));
    Some(
        catalog
            .stitch("Args")
            .unwrap_or_else(|err| panic!("cargo eb's fragments must stitch: {err}")),
    )
}

fn generated_page(root: &winnow_args_spec::Command) -> String {
    let pages = winnow_args_spec::pages(root, "cargo eb").unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(pages.len(), 1, "cargo eb has no subcommands");
    let md = winnow_args_markdown::render(&pages[0]);
    format!("{GENERATED_HEADER}{}\n", md.trim())
}

#[test]
fn committed_page_matches_spec() {
    let Some(root) = documented() else { return };
    assert_eq!(root.name, "cargo-eb");
    let page = generated_page(&root);
    let path = docs_dir().join("index.md");
    if std::env::var_os("UPDATE_CLI_DOCS").is_some() {
        fs::create_dir_all(docs_dir()).expect("create docs/user/cargo-eb");
        fs::write(&path, page).expect("write docs/user/cargo-eb/index.md");
        return;
    }
    let committed = fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("{} is missing; run `just docs`", path.display()));
    assert_eq!(
        long_options(&committed),
        long_options(&page),
        "run `just docs`"
    );
}

/// The long options the page documents, sorted.
fn long_options(page: &str) -> Vec<String> {
    let mut longs: Vec<String> = page
        .split("`--")
        .skip(1)
        .filter_map(|rest| rest.split('`').next())
        .map(|long| {
            long.split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    longs.sort();
    longs.dedup();
    longs
}
