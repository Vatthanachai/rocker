//! Opening and protecting the data directory, without root.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;

use common::{list, open_store};
use rocker::Privilege;
use rocker::store::{Store, StoreError};

fn open(root: &std::path::Path) -> Result<Store, StoreError> {
    Store::open(root, Privilege::Unprivileged)
}

#[test]
fn creates_a_private_directory() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("a/b");
    open(&root).unwrap();
    assert_eq!(
        list(&root),
        ["containers", "format", "images", "layers", "lock", "tmp"]
    );
    let mode = fs::metadata(&root).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);

    // Access that was opened by accident is closed again.
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    open(&root).unwrap();
    let mode = fs::metadata(&root).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn does_not_touch_directories_of_others() {
    let base = tempfile::tempdir().unwrap();
    fs::write(base.path().join("photo.jpg"), "x").unwrap();
    fs::set_permissions(base.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let error = open(base.path()).unwrap_err();
    assert!(matches!(error, StoreError::ForeignDirectory { .. }));
    assert_eq!(list(base.path()), ["photo.jpg"]);
    let mode = fs::metadata(base.path()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn refuses_newer_formats() {
    let base = tempfile::tempdir().unwrap();
    open(base.path()).unwrap();
    fs::write(base.path().join("format"), "2").unwrap();
    let error = open(base.path()).unwrap_err();
    assert!(matches!(error, StoreError::UnsupportedFormat { .. }));
}

#[test]
fn finishes_an_interrupted_first_start() {
    let base = tempfile::tempdir().unwrap();
    fs::write(base.path().join("lock"), "").unwrap();
    fs::create_dir(base.path().join("images")).unwrap();
    fs::write(base.path().join("format.new"), "").unwrap();
    open(base.path()).unwrap();
    assert_eq!(
        list(base.path()),
        ["containers", "format", "images", "layers", "lock", "tmp"]
    );
}

#[test]
fn opens_a_store_made_before_containers_existed() {
    let base = tempfile::tempdir().unwrap();
    open(base.path()).unwrap();
    fs::remove_dir(base.path().join("containers")).unwrap();
    open(base.path()).unwrap();
    assert!(base.path().join("containers").is_dir());
}

#[test]
fn staging_is_removed_when_dropped_or_abandoned() {
    let base = tempfile::tempdir().unwrap();
    let store = open_store(base.path());
    let tmp = base.path().join("tmp");
    let staging = store.lock().unwrap().staging().unwrap();
    assert_eq!(list(&tmp).len(), 1);
    drop(staging);
    assert!(list(&tmp).is_empty());

    // As left by a process that was killed.
    fs::create_dir_all(tmp.join("one/layers")).unwrap();
    fs::write(tmp.join("one/lock"), "").unwrap();
    fs::create_dir(tmp.join("two")).unwrap();
    open_store(base.path());
    assert!(list(&tmp).is_empty());
}

#[test]
fn the_lock_is_exclusive() {
    let base = tempfile::tempdir().unwrap();
    let inside = AtomicU32::new(0);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let store = open_store(base.path());
                for _ in 0..50 {
                    let lock = store.lock().unwrap();
                    assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0);
                    thread::yield_now();
                    inside.fetch_sub(1, Ordering::SeqCst);
                    drop(lock);
                }
            });
        }
    });
}
