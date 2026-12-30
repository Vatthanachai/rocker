//! Mounts unpacked layers with the real overlayfs inside a user namespace, to
//! check that the kernel reads the markers the way they are meant.

mod common;

use std::fs;
use std::os::fd::AsFd;
use std::process::Command;

use common::layer::Layer;
use rocker::Privilege;
use rocker::store::unpack;

#[test]
fn the_kernel_applies_whiteouts_and_opaque_directories() {
    let base = tempfile::tempdir().unwrap();
    let layers = [
        Layer::new()
            .file("deleted", "lower")
            .file("kept", "lower")
            .file("opaque/old", "lower")
            .file("recreated/old", "lower")
            .file("merged/old", "lower"),
        Layer::new()
            .file(".wh.deleted", "")
            .file("opaque/.wh..wh..opq", "")
            .file("opaque/new", "upper")
            .file(".wh.recreated", "")
            .file("recreated/new", "upper")
            .file("merged/new", "upper"),
    ];
    for (index, layer) in layers.into_iter().enumerate() {
        let path = base.path().join(index.to_string());
        fs::create_dir(&path).unwrap();
        let target = fs::File::open(&path).unwrap();
        unpack(&layer.finish()[..], target.as_fd(), Privilege::Unprivileged).unwrap();
    }
    fs::create_dir(base.path().join("merged")).unwrap();

    let output = Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "sh", "-ec"])
        .arg(
            "mount -t overlay overlay -o userxattr,redirect_dir=nofollow,lowerdir=1:0 merged
             cd merged
             find . -type f | sort",
        )
        .current_dir(base.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "./kept\n./merged/new\n./merged/old\n./opaque/new\n./recreated/new\n"
    );
}
