//! The command line as a user without root sees it.

use std::path::Path;
use std::process::{Command, Output};

fn rocker(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rocker"))
        .args(args)
        .env("ROCKER_ROOT", root)
        .output()
        .unwrap()
}

/// AC-004-2
#[test]
fn help_and_version_work_without_root() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("data");
    for (args, expected) in [
        (&["--help"][..], "Usage: rocker"),
        (
            &["--version"],
            concat!("rocker ", env!("CARGO_PKG_VERSION")),
        ),
        (&["pull", "--help"], "Usage: rocker pull"),
    ] {
        let output = rocker(&root, args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains(expected), "{stdout}");
    }
    assert!(!root.exists());
}

/// AC-004-1
#[test]
fn commands_that_need_root_change_nothing_without_it() {
    assert!(
        !rustix::process::geteuid().is_root(),
        "run this test as an ordinary user"
    );
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("data");
    let output = rocker(&root, &["pull", "alpine"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("rocker: "), "{stderr}");
    assert!(stderr.contains("root"), "{stderr}");
    assert!(!root.exists());
}

#[test]
fn wrong_usage_exits_with_125() {
    let base = tempfile::tempdir().unwrap();
    for args in [
        &[][..],
        &["frobnicate"],
        &["pull"],
        &["pull", "--nope", "alpine"],
        &["pull", "a", "b"],
    ] {
        let output = rocker(base.path(), args);
        assert_eq!(output.status.code(), Some(125), "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}
