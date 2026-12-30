//! Helpers shared by the integration tests. Not every test uses all of them.
#![allow(dead_code)]

pub mod layer;
pub mod registry;

use rocker::registry::Client;
use rocker::store::{Privilege, Store};
use std::path::Path;
use std::time::Duration;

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
