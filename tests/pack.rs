//! Turning directories back into layers.

mod common;

use std::fs::{self, File};
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;

use common::layer::{Layer, header};
use common::{client, list, open_store};
use rocker::Privilege;
use rocker::digest::Digest;
use rocker::engine;
use rocker::store::{Commit, NewImage, StoreError, pack, unpack};
use rustix::fs::XattrFlags;
use tar::EntryType;

fn packed(directory: &Path) -> Vec<u8> {
    let mut archive = Vec::new();
    pack(directory, &mut archive, Privilege::Unprivileged).unwrap();
    archive
}

fn unpacked(archive: &[u8], target: &Path) -> u64 {
    fs::create_dir(target).unwrap();
    let directory = File::open(target).unwrap();
    unpack(archive, directory.as_fd(), Privilege::Unprivileged).unwrap()
}

/// Names of the entries in archive order.
fn names(archive: &[u8]) -> Vec<String> {
    tar::Archive::new(archive)
        .entries()
        .unwrap()
        .map(|entry| String::from_utf8_lossy(&entry.unwrap().path_bytes()).into_owned())
        .collect()
}

#[test]
fn a_layer_survives_a_round_trip() {
    let base = tempfile::tempdir().unwrap();
    let long = "long/".repeat(30) + "file";
    let mut old = header(EntryType::Regular, "old", "", 1, 0o4711);
    old.set_mtime(5);
    old.set_cksum();
    let layer = Layer::new()
        .raw(&header(EntryType::Directory, "./", "", 0, 0o711), b"")
        .file("dir/file", "content")
        .hard_link("dir/another", "dir/file")
        .symlink("link", "/nowhere")
        .symlink("a", "link")
        .file("deleted/.wh.gone", "")
        .file("replaced/.wh..wh..opq", "")
        .file("replaced/new", "x")
        .raw(&old, b"x")
        .pax(&[("mtime", b"-3")])
        .file("ancient", "")
        .pax(&[("SCHILY.xattr.user.note", b"value")])
        .file("noted", "")
        .pax(&[("path", long.as_bytes())])
        .file("x", "long")
        .pax(&[("linkpath", "t/".repeat(80).as_bytes())])
        .symlink("long-link", "x")
        .device(EntryType::Fifo, "fifo", 0, 0)
        .finish();
    let size = unpacked(&layer, &base.path().join("one"));

    let archive = packed(&base.path().join("one"));
    assert_eq!(names(&archive)[..3], ["./", "a", "ancient"]);
    let two = base.path().join("two");
    assert_eq!(unpacked(&archive, &two), size);
    // Everything that makes a difference is part of the archive.
    assert_eq!(packed(&two), archive);

    assert_eq!(fs::read(two.join(&long)).unwrap(), b"long");
    let file = fs::metadata(two.join("dir/file")).unwrap();
    assert_eq!(file.nlink(), 2);
    assert_eq!(
        fs::metadata(two.join("old")).unwrap().mode() & 0o7777,
        0o4711
    );
    assert_eq!(fs::metadata(two.join("old")).unwrap().mtime(), 5);
    assert_eq!(fs::metadata(two.join("ancient")).unwrap().mtime(), -3);
    assert_eq!(fs::metadata(&two).unwrap().mode() & 0o777, 0o711);
    let gone = fs::symlink_metadata(two.join("deleted/gone")).unwrap();
    assert_eq!((gone.mode() & 0o170_000, gone.rdev()), (0o020_000, 0));
    let mut value = [0; 8];
    let noted = two.join("noted");
    let length = rustix::fs::getxattr(&noted, "user.note", &mut value[..]).unwrap();
    assert_eq!(value[..length], *b"value");
    assert!(names(&archive).contains(&"replaced/.wh..wh..opq".to_owned()));
}

#[test]
fn reserved_names_are_refused() {
    let base = tempfile::tempdir().unwrap();
    fs::write(base.path().join(".wh.file"), "").unwrap();
    let result = pack(base.path(), Vec::new(), Privilege::Unprivileged);
    assert!(matches!(result, Err(StoreError::ReservedName { .. })));
}

#[test]
fn a_step_becomes_a_layer() {
    let base = tempfile::tempdir().unwrap();
    let store = open_store(&base.path().join("data"));
    let build = store.lock().unwrap().build(&[]).unwrap();

    // Nothing but mount points: no layer.
    let step = build.begin_step(None).unwrap();
    fs::create_dir(step.upper().join("proc")).unwrap();
    assert_eq!(build.finish_step(step, &["proc"]).unwrap(), None);

    let mut layers = Vec::new();
    for _ in 0..2 {
        let step = build.begin_step(None).unwrap();
        let upper = step.upper();
        fs::create_dir(upper.join("proc")).unwrap();
        fs::write(upper.join("proc/file"), "x").unwrap();
        for path in ["proc/file", "proc"] {
            let file = File::open(upper.join(path)).unwrap();
            file.set_modified(std::time::UNIX_EPOCH).unwrap();
        }
        // Left by overlayfs and by programs.
        let origin = "user.overlay.origin";
        rustix::fs::setxattr(upper.join("proc"), origin, b"x", XattrFlags::empty()).unwrap();
        drop(std::os::unix::net::UnixListener::bind(upper.join("socket")).unwrap());
        layers.push(build.finish_step(step, &["proc"]).unwrap().unwrap());
    }
    assert_eq!(layers[0], layers[1]);
    let diff = build.layer_diff(&layers[0]).unwrap();
    assert_eq!(list(&diff), ["proc"]);
    let archive = packed(&diff);
    assert_eq!(Digest::of(&archive), layers[0]);
    assert_eq!(names(&archive), ["./", "proc/", "proc/file"]);

    // A changed root directory alone is a change.
    let step = build.begin_step(Some(&diff)).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    fs::set_permissions(step.upper(), mode).unwrap();
    assert!(build.finish_step(step, &[]).unwrap().is_some());

    let config = b"{}".to_vec();
    let image = NewImage {
        id: Digest::of(&config),
        manifest: None,
        config,
        diff_ids: vec![layers[0].clone()],
    };
    let names = ["a:1", "b:2"].map(|name| name.parse().unwrap());
    let commit = store
        .lock()
        .unwrap()
        .commit(build.staging(), &image, &names);
    assert_eq!(commit.unwrap(), Commit::Done);
    drop(build);
    let lock = store.lock().unwrap();
    let stored = &lock.images().unwrap()[0];
    assert_eq!(stored.names, names);
    assert_eq!(stored.meta.manifest_digest, None);
    assert_eq!(stored.meta.size, 1);
    assert_eq!(list(&store.layer_diff(&layers[0])), ["proc"]);
    assert!(list(&base.path().join("data/tmp")).is_empty());
}

#[test]
fn layers_of_a_running_build_are_kept() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("data");
    let store = open_store(&root);
    let registry = common::registry::Registry::start();
    registry.publish_config(
        "base",
        "1",
        &[Layer::new().file("f", "x").finish()],
        serde_json::json!({}),
    );
    let reference = registry.reference("base:1");
    engine::pull(&store, &client(), &reference, &mut |_| ()).unwrap();
    let layers = store.lock().unwrap().images().unwrap()[0]
        .meta
        .diff_ids
        .clone();

    let build = store.lock().unwrap().build(&layers).unwrap();
    engine::remove_image(&store, &reference.to_string()).unwrap();
    assert!(store.lock().unwrap().images().unwrap().is_empty());
    assert!(store.layer_diff(&layers[0]).join("f").exists());

    // The build has failed. The layer goes with the next removal.
    drop(build);
    engine::pull(&store, &client(), &reference, &mut |_| ()).unwrap();
    engine::remove_image(&store, &reference.to_string()).unwrap();
    assert!(list(&root.join("layers")).is_empty());
}

#[test]
fn symlinks_are_not_followed_when_packing() {
    let base = tempfile::tempdir().unwrap();
    symlink("/etc", base.path().join("etc")).unwrap();
    assert_eq!(names(&packed(base.path())), ["./", "etc"]);
}
