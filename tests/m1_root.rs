//! What can only be checked as root. How to run it is described in `readme.md`.

mod common;

use std::fs;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Output};

use common::layer::{Layer, header};
use common::list;
use common::registry::Registry;
use rocker::Privilege;
use rocker::store::unpack;
use tar::EntryType;

fn require_root() {
    assert!(
        rustix::process::geteuid().is_root(),
        "these tests must run as root"
    );
}

fn unpack_into(path: &Path, layer: Layer) {
    fs::create_dir(path).unwrap();
    let target = fs::File::open(path).unwrap();
    unpack(&layer.finish()[..], target.as_fd(), Privilege::Root).unwrap();
}

fn rocker(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rocker"))
        .args(args)
        .env("ROCKER_ROOT", root)
        .output()
        .unwrap()
}

#[test]
#[ignore = "requires root"]
fn unpacking_keeps_owners_devices_and_capabilities() {
    require_root();
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("layer");
    // Version 2 attribute granting CAP_NET_BIND_SERVICE.
    let mut capability = [0_u8; 20];
    capability[..4].copy_from_slice(&0x0200_0001_u32.to_le_bytes());
    capability[4..8].copy_from_slice(&0x400_u32.to_le_bytes());
    let mut owned = header(EntryType::Regular, "owned", "", 1, 0o6755);
    owned.set_uid(1234);
    owned.set_gid(5678);
    owned.set_cksum();

    unpack_into(
        &root,
        Layer::new()
            .pax(&[("SCHILY.xattr.security.capability", &capability)])
            .raw(&owned, b"x")
            .pax(&[("uid", b"3000000"), ("gid", b"3000001")])
            .symlink("link", "/etc/passwd")
            .device(EntryType::Char, "null", 1, 3)
            .device(EntryType::Block, "disk", 8, 1),
    );

    let owned = fs::metadata(root.join("owned")).unwrap();
    assert_eq!((owned.uid(), owned.gid()), (1234, 5678));
    // Changing the owner would have cleared these if done last.
    assert_eq!(owned.permissions().mode() & 0o7777, 0o6755);
    let file = fs::File::open(root.join("owned")).unwrap();
    let mut value = [0; 64];
    let length = rustix::fs::fgetxattr(&file, "security.capability", &mut value[..]).unwrap();
    assert_eq!(value[..length], capability);

    let link = fs::symlink_metadata(root.join("link")).unwrap();
    assert_eq!((link.uid(), link.gid()), (3_000_000, 3_000_001));
    assert_eq!(fs::metadata("/etc/passwd").unwrap().uid(), 0);

    let null = fs::symlink_metadata(root.join("null")).unwrap();
    assert!(null.file_type().is_char_device());
    assert_eq!(null.rdev(), rustix::fs::makedev(1, 3));
    let disk = fs::symlink_metadata(root.join("disk")).unwrap();
    assert!(disk.file_type().is_block_device());
    assert_eq!(disk.rdev(), rustix::fs::makedev(8, 1));
}

#[test]
#[ignore = "requires root"]
fn a_normal_overlay_mount_reads_the_layers() {
    require_root();
    let base = tempfile::tempdir().unwrap();
    unpack_into(
        &base.path().join("lower"),
        Layer::new().file("deleted", "x").file("dir/old", "x"),
    );
    unpack_into(
        &base.path().join("upper"),
        Layer::new()
            .file(".wh.deleted", "")
            .file("dir/.wh..wh..opq", "")
            .file("dir/new", "x"),
    );
    fs::create_dir(base.path().join("merged")).unwrap();
    // The mount only exists in the namespace of this one command.
    let output = Command::new("unshare")
        .args(["--mount", "sh", "-ec"])
        .arg(
            "mount -t overlay overlay -o redirect_dir=nofollow,lowerdir=upper:lower merged
             cd merged
             find . -type f | sort",
        )
        .current_dir(base.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "./dir/new\n");
}

#[test]
#[ignore = "requires root"]
fn the_pull_command_works_end_to_end() {
    require_root();
    let registry = Registry::start();
    registry.require_token();
    registry.publish("app", "1", &[Layer::new().file("app", "x").finish()]);
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("data");

    let output = rocker(&root, &["pull", &registry.reference("app:1").to_string()]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(String::from_utf8(output.stdout).unwrap().contains("app:1"));
    let refs = fs::read(root.join("refs.json")).unwrap();

    let missing = registry.reference("app:nope").to_string();
    let output = rocker(&root, &["pull", &missing]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8(output.stderr).unwrap().contains(&missing));
    assert_eq!(fs::read(root.join("refs.json")).unwrap(), refs);

    let output = rocker(&root, &["pull", "Not A Name"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("Not A Name")
    );
}

/// Needs the internet as well.
#[test]
#[ignore = "requires root"]
fn the_pull_command_stores_alpine_from_docker_hub() {
    require_root();
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("data");
    let output = rocker(&root, &["pull", "alpine:3.22"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let layers = list(&root.join("layers"));
    let diff = root.join("layers").join(&layers[0]).join("diff");
    let shadow = fs::metadata(diff.join("etc/shadow")).unwrap();
    // Group shadow is 42 in Alpine.
    assert_eq!((shadow.uid(), shadow.gid()), (0, 42));
}
