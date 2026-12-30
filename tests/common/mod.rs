//! Helpers shared by the integration tests. Not every test uses all of them.
#![allow(dead_code, unused_imports, unused_macros)]

pub mod builds;
pub mod container;
pub mod layer;
pub mod network;
pub mod registry;
pub mod scenarios;
pub mod terminal;

use rocker::Privilege;
use rocker::digest::Digest;
use rocker::registry::Client;
use rocker::store::{ContainerConfig, OwnedContainer, Store, new_id};
use std::path::Path;
use std::time::Duration;

pub fn require_root() {
    assert!(
        rustix::process::geteuid().is_root(),
        "these tests must run as root"
    );
}

/// Opens a store that works without root.
pub fn open_store(root: &Path) -> Store {
    Store::open(root, Privilege::Unprivileged).unwrap()
}

/// A client that does not slow tests down when it retries.
pub fn client() -> Client {
    Client::with_retry_delay(Duration::from_millis(1))
}

/// Names of the entries in a directory, sorted.
pub fn list(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Records a container that was created but not started.
pub fn create_container(store: &Store, image_id: &Digest, name: &str) -> OwnedContainer {
    let lock = store.lock().unwrap();
    let image = lock.image(image_id).unwrap().unwrap();
    let config = ContainerConfig {
        id: new_id().unwrap(),
        name: name.to_owned(),
        image_id: image_id.clone(),
        image: "app:1".to_owned(),
        diff_ids: image.diff_ids,
        argv: vec!["/bin/true".to_owned()],
        env: Vec::new(),
        working_dir: "/".to_owned(),
        user: String::new(),
        hostname: "test".to_owned(),
        tty: false,
        stdin: false,
        auto_remove: false,
        created_at: jiff::Timestamp::now(),
    };
    lock.create_container(&config).unwrap()
}
