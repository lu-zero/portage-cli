//! A failed run must not leave a distfile that blocks the retry.

use std::path::Path;
use std::process::{Command, Output};

fn cargo_eb(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cargo-eb"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run cargo-eb")
}

#[test]
fn a_failed_run_leaves_no_distfile_and_the_retry_succeeds() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"toy\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         license = \"LicenseRef-SEL\"\n",
    )
    .unwrap();
    std::fs::write(root.join("src/lib.rs"), "").unwrap();
    std::fs::write(root.join("mapping.conf"), "MIT = MIT\n").unwrap();
    let distdir = root.join("distdir");
    let ebuild = root.join("toy.ebuild");
    let args = [
        "-d",
        distdir.to_str().unwrap(),
        "-o",
        ebuild.to_str().unwrap(),
        "-l",
        "mapping.conf",
    ];

    let out = cargo_eb(root, &args);
    assert!(!out.status.success(), "the unmapped license must fail");
    assert_eq!(
        std::fs::read_dir(&distdir)
            .map(|dir| dir.count())
            .unwrap_or(0),
        0,
        "a failed run must not leave a distfile in DISTDIR"
    );
    assert!(!ebuild.exists());

    let mut retry = args.to_vec();
    retry.push("-w");
    let out = cargo_eb(root, &retry);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(ebuild.is_file());
    assert!(std::fs::read_dir(&distdir).unwrap().next().is_some());
}
