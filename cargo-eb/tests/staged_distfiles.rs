//! A failed run must not leave a distfile that blocks the retry.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn cargo_eb(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cargo-eb"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run cargo-eb")
}

/// A no-dependency crate licensed `license`, plus a mapping that only knows MIT.
fn toy(license: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"toy\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             license = \"{license}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(root.join("src/lib.rs"), "").unwrap();
    std::fs::write(root.join("mapping.conf"), "MIT = MIT\n").unwrap();
    let distdir = root.join("distdir");
    let ebuild = root.join("toy.ebuild");
    (tmp, distdir, ebuild)
}

fn distfiles(distdir: &Path) -> usize {
    std::fs::read_dir(distdir)
        .map(|dir| dir.count())
        .unwrap_or(0)
}

#[test]
fn a_failed_run_leaves_no_distfile_and_the_retry_succeeds() {
    let (_tmp, distdir, ebuild) = toy("LicenseRef-SEL");
    let root = distdir.parent().unwrap();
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
        distfiles(&distdir),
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
    assert!(distfiles(&distdir) > 0);
}

#[test]
fn an_unwritable_ebuild_path_leaves_no_distfile() {
    let (_tmp, distdir, ebuild) = toy("MIT");
    let root = distdir.parent().unwrap();
    let missing = ebuild.parent().unwrap().join("missing").join("toy.ebuild");
    let out = cargo_eb(
        root,
        &[
            "-d",
            distdir.to_str().unwrap(),
            "-o",
            missing.to_str().unwrap(),
            "-l",
            "mapping.conf",
        ],
    );
    assert!(!out.status.success());
    assert_eq!(
        distfiles(&distdir),
        0,
        "a failed ebuild write must not leave a distfile in DISTDIR"
    );
}

/// The entries of an xz-compressed tarball.
fn tar_entries(path: &Path) -> Vec<String> {
    let file = std::fs::File::open(path).unwrap();
    let decoder = xz2::read::XzDecoder::new(file);
    tar::Archive::new(decoder)
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

#[test]
fn the_snapshot_does_not_carry_staged_temp_files() {
    let (_tmp, distdir, _ebuild) = toy("MIT");
    let root = distdir.parent().unwrap();
    let out = cargo_eb(
        root,
        &[
            "-d",
            distdir.to_str().unwrap(),
            "-l",
            "mapping.conf",
            "--snapshot",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let entries = tar_entries(&distdir.join("toy-0.1.0.tar.xz"));
    assert!(!entries.is_empty(), "{entries:?}");
    assert!(
        !entries.iter().any(|entry| entry.contains(".cargo-eb-")),
        "{entries:?}"
    );
}
