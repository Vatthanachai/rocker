//! Pulls small public images from real registries, without root. Needs the
//! internet and counts against the rate limit of the registries.

mod common;

use std::fs;

use common::open_store;
use rocker::engine;
use rocker::registry::Client;

fn pull(image: &str) -> (tempfile::TempDir, Result<rocker::digest::Digest, String>) {
    let root = tempfile::tempdir().unwrap();
    let store = open_store(root.path());
    let reference = image.parse().unwrap();
    let result = engine::pull(&store, &Client::new(), &reference, &mut |_| {})
        .map_err(|error| error.to_string());
    if let Ok(id) = &result {
        let lock = store.lock().unwrap();
        assert_eq!(lock.resolve(&reference).unwrap().as_ref(), Some(id));
    }
    (root, result)
}

/// AC-001-1, without root and `rocker images`
#[test]
#[ignore = "needs the internet"]
fn pulls_alpine_from_docker_hub() {
    let (root, result) = pull("alpine:3.22");
    result.unwrap();
    let layers = root.path().join("layers");
    let layer = fs::read_dir(layers).unwrap().next().unwrap().unwrap();
    let release = layer.path().join("diff/etc/alpine-release");
    let release = fs::read_to_string(release).unwrap();
    assert!(release.starts_with("3.22"), "{release}");
}

/// AC-001-2
#[test]
#[ignore = "needs the internet"]
fn a_name_without_tag_means_latest() {
    pull("alpine").1.unwrap();
}

/// AC-001-3
#[test]
#[ignore = "needs the internet"]
fn pulls_from_other_registries() {
    for image in [
        "quay.io/prometheus/busybox:latest",
        "registry.k8s.io/pause:3.10",
        "mcr.microsoft.com/hello-world:latest",
        "public.ecr.aws/docker/library/alpine:3.22",
        "ghcr.io/stefanprodan/podinfo:latest",
    ] {
        let (_root, result) = pull(image);
        assert!(result.is_ok(), "{image}: {result:?}");
    }
}

/// AC-001-4
#[test]
#[ignore = "needs the internet"]
fn missing_images_are_named() {
    for image in ["alpine:no-such-tag", "library/no-such-image-xyz:1"] {
        let error = pull(image).1.unwrap_err();
        assert!(error.contains(image.rsplit('/').next().unwrap()), "{error}");
    }
}
