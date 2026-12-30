//! Pulling from a registry on localhost, without root.

mod common;

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::layer::Layer;
use common::registry::{ImageOptions, Registry, Reply, blob_path, gzip, manifest_path};
use common::{client, list, open_store};
use rocker::digest::Digest;
use rocker::engine::{self, PullEvent};
use rocker::reference::Reference;
use rocker::store::Store;

fn pull(store: &Store, reference: &Reference) -> Result<Digest, String> {
    engine::pull(store, &client(), reference, &mut |_| {}).map_err(|error| error.to_string())
}

/// Everything a failed pull must leave alone.
#[track_caller]
fn assert_empty(root: &Path) {
    for directory in ["images", "layers", "tmp"] {
        assert!(list(&root.join(directory)).is_empty(), "{directory}");
    }
    assert!(!root.join("refs.json").exists());
}

fn base() -> Vec<u8> {
    Layer::new().dir("etc").file("etc/base", "base").finish()
}

fn app(content: &str) -> Vec<u8> {
    Layer::new().file("app", content).finish()
}

#[test]
fn stores_a_complete_image() {
    let registry = Registry::start();
    registry.require_token();
    let published = registry.publish("team/app", "1", &[base(), app("one")]);
    let root = tempfile::tempdir().unwrap();
    let store = open_store(root.path());
    let reference = registry.reference("team/app:1");

    let mut events = Vec::new();
    let id = engine::pull(&store, &client(), &reference, &mut |event| {
        events.push(match event {
            PullEvent::Started(_) => "started",
            PullEvent::LayerExists(_) => "exists",
            PullEvent::LayerDownloading { .. } => "downloading",
            PullEvent::LayerComplete(_) => "complete",
            PullEvent::Finished { .. } => "finished",
        });
    })
    .unwrap();

    assert_eq!(id, published.id);
    assert_eq!(
        events,
        [
            "started",
            "downloading",
            "complete",
            "downloading",
            "complete",
            "finished"
        ]
    );
    let lock = store.lock().unwrap();
    assert_eq!(lock.resolve(&reference).unwrap(), Some(id.clone()));
    let meta = lock.image(&id).unwrap().unwrap();
    assert_eq!(meta.diff_ids, published.diff_ids);
    assert_eq!(meta.manifest_digest, Some(published.top));
    assert_eq!(meta.size, 7);
    let content = store.layer_diff(&published.diff_ids[1]).join("app");
    assert_eq!(fs::read_to_string(content).unwrap(), "one");
    assert!(list(&root.path().join("tmp")).is_empty());

    // Fields rocker does not use yet must survive, byte for byte.
    let image = root.path().join("images").join(id.hex());
    let config = fs::read(image.join("config.json")).unwrap();
    assert_eq!(Digest::of(&config), id);
    assert!(String::from_utf8(config).unwrap().contains("Healthcheck"));
    let manifest = fs::read(image.join("manifest.json")).unwrap();
    assert_eq!(Digest::of(&manifest), published.manifest);
}

#[test]
fn layers_are_shared_and_downloaded_once() {
    let registry = Registry::start();
    // An image may list the same layer twice.
    let first = registry.publish("app", "1", &[base(), app("one"), base()]);
    registry.publish("app", "2", &[base(), app("two")]);
    let root = tempfile::tempdir().unwrap();
    let store = open_store(root.path());

    pull(&store, &registry.reference("app:1")).unwrap();
    pull(&store, &registry.reference("app:2")).unwrap();

    let shared = blob_path("app", &first.blobs[0]);
    let downloads = registry.requests();
    assert_eq!(downloads.iter().filter(|path| **path == shared).count(), 1);
    assert_eq!(list(&root.path().join("layers")).len(), 3);

    registry.clear_requests();
    pull(&store, &registry.reference("app:1")).unwrap();
    assert!(!registry.requests().contains(&shared));
}

#[test]
fn a_moved_tag_keeps_the_old_image() {
    let registry = Registry::start();
    let root = tempfile::tempdir().unwrap();
    let store = open_store(root.path());
    let reference = registry.reference("app");

    registry.publish("app", "latest", &[app("old")]);
    let old = pull(&store, &reference).unwrap();
    registry.publish("app", "latest", &[app("new")]);
    let new = pull(&store, &reference).unwrap();

    assert_ne!(old, new);
    let lock = store.lock().unwrap();
    assert_eq!(lock.resolve(&reference).unwrap(), Some(new));
    assert!(lock.image(&old).unwrap().is_some());
}

#[test]
fn pulls_by_digest_and_without_an_index() {
    let registry = Registry::start();
    let options = ImageOptions {
        single: true,
        ..ImageOptions::default()
    };
    let published = registry.publish_with("app", "1", &[app("x")], &options);
    let root = tempfile::tempdir().unwrap();
    let store = open_store(root.path());
    assert_eq!(
        pull(&store, &registry.reference("app:1")).unwrap(),
        published.id
    );
    let by_digest = registry.reference(&format!("app@{}", published.top));
    assert_eq!(pull(&store, &by_digest).unwrap(), published.id);
}

/// AC-001-4
#[test]
fn a_missing_tag_is_named_and_changes_nothing() {
    let registry = Registry::start();
    registry.publish("app", "1", &[app("x")]);
    let root = tempfile::tempdir().unwrap();
    let store = open_store(root.path());
    let error = pull(&store, &registry.reference("app:nope")).unwrap_err();
    assert!(error.contains("app:nope"), "{error}");
    assert!(error.contains("not found"), "{error}");
    assert_empty(root.path());
}

#[test]
fn a_missing_repository_does_not_claim_that_a_login_is_needed() {
    let registry = Registry::start();
    // Docker Hub answers this way even with a valid token.
    registry.route(&manifest_path("app", "latest"), [Reply::status(401)]);
    let root = tempfile::tempdir().unwrap();
    let error = pull(&open_store(root.path()), &registry.reference("app")).unwrap_err();
    assert!(
        error.contains("does not exist or requires a login"),
        "{error}"
    );
}

/// AC-001-5
#[test]
fn wrong_content_is_rejected_everywhere() {
    let registry = Registry::start();
    let published = registry.publish("app", "1", &[base(), app("good")]);
    let reference = registry.reference("app:1");
    let by_digest = registry.reference(&format!("app@{}", published.top));
    let evil = gzip(&app("evil"));
    let blob = blob_path("app", &published.blobs[1]);
    let good = gzip(&app("good"));

    // Same length as the real blob, so that only the digest can tell.
    let mut flipped = good.clone();
    *flipped.last_mut().unwrap() ^= 1;
    let config = blob_path("app", &published.id);
    let manifest = manifest_path("app", &published.manifest.to_string());
    let top = manifest_path("app", &published.top.to_string());
    for (path, body, reference) in [
        (&blob, flipped, &reference),
        (&blob, evil, &reference),
        (&blob, [good.clone(), b"more".to_vec()].concat(), &reference),
        (&config, b"{}".to_vec(), &reference),
        (&manifest, b"{\"schemaVersion\":2}".to_vec(), &reference),
        (&top, b"{\"schemaVersion\":2}".to_vec(), &by_digest),
    ] {
        let root = tempfile::tempdir().unwrap();
        let store = open_store(root.path());
        let registry_path = path.clone();
        let original = registry.replace_route(&registry_path, [Reply::ok(body)]);
        let error = pull(&store, reference).unwrap_err();
        assert!(
            error.contains("digest") || error.contains("larger") || error.contains("incomplete"),
            "{path}: {error}"
        );
        assert_empty(root.path());
        registry.replace_route(&registry_path, original);
        pull(&store, reference).unwrap();
    }
}

#[test]
fn a_layer_that_is_not_the_one_in_the_config_is_rejected() {
    let registry = Registry::start();
    let published = registry.publish("app", "1", &[app("x")]);
    // The manifest and blob agree with each other but not with the config.
    let blob = gzip(&app("y"));
    let digest = Digest::of(&blob);
    registry.route(&blob_path("app", &digest), [Reply::ok(blob.clone())]);
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "config": {
            "mediaType": "application/vnd.docker.container.image.v1+json",
            "digest": published.id,
            "size": registry.body(&blob_path("app", &published.id)).len(),
        },
        "layers": [{
            "mediaType": "application/vnd.docker.image.rootfs.diff.tar.gzip",
            "digest": digest,
            "size": blob.len(),
        }],
    });
    registry.route(
        &manifest_path("app", "evil"),
        [Reply::ok(manifest.to_string())],
    );
    let root = tempfile::tempdir().unwrap();
    let error = pull(&open_store(root.path()), &registry.reference("app:evil")).unwrap_err();
    assert!(error.contains("does not match its digest"), "{error}");
    assert_empty(root.path());
}

#[test]
fn an_unsafe_layer_leaves_nothing_behind() {
    let registry = Registry::start();
    let evil = Layer::new().file("../../../../escaped", "evil").finish();
    registry.publish("app", "1", &[base(), evil]);
    let root = tempfile::tempdir().unwrap();
    let error = pull(&open_store(root.path()), &registry.reference("app:1")).unwrap_err();
    assert!(error.contains("refusing layer entry"), "{error}");
    assert_empty(root.path());
}

#[test]
fn broken_connections_are_retried() {
    let registry = Registry::start();
    let published = registry.publish("app", "1", &[app("x")]);
    let path = blob_path("app", &published.blobs[0]);
    let good = Reply::ok(registry.body(&path));
    let cut = Reply {
        cut: Some(10),
        ..good.clone()
    };
    registry.route(&path, [cut.clone(), Reply::status(503), good]);
    let root = tempfile::tempdir().unwrap();
    pull(&open_store(root.path()), &registry.reference("app:1")).unwrap();

    registry.route(&path, [cut]);
    registry.clear_requests();
    let root = tempfile::tempdir().unwrap();
    pull(&open_store(root.path()), &registry.reference("app:1")).unwrap_err();
    assert_eq!(
        registry.requests().iter().filter(|p| **p == path).count(),
        3
    );
    assert_empty(root.path());
}

/// AC-001-7
#[test]
fn a_missing_platform_is_named() {
    let registry = Registry::start();
    for single in [false, true] {
        let options = ImageOptions {
            architecture: "arm64",
            single,
            ..ImageOptions::default()
        };
        registry.publish_with("app", "1", &[app("x")], &options);
        let root = tempfile::tempdir().unwrap();
        let error = pull(&open_store(root.path()), &registry.reference("app:1")).unwrap_err();
        assert!(error.contains("linux/amd64"), "{error}");
        assert!(error.contains("linux/arm64"), "{error}");
        assert_empty(root.path());
    }
}

/// AC-001-8
#[test]
fn rate_limits_are_reported_without_retrying() {
    let registry = Registry::start();
    let path = manifest_path("app", "1");
    registry.route(&path, [Reply::status(429).header("Retry-After", "120")]);
    let root = tempfile::tempdir().unwrap();
    let error = pull(&open_store(root.path()), &registry.reference("app:1")).unwrap_err();
    assert!(error.contains("rate limit"), "{error}");
    assert!(error.contains("120 seconds"), "{error}");
    assert_eq!(registry.requests(), [path]);
    assert_empty(root.path());
}

/// AC-001-6
#[test]
fn a_killed_pull_can_be_repeated() {
    let registry = Registry::start();
    let published = registry.publish("app", "1", &[base(), app("x")]);
    let path = blob_path("app", &published.blobs[1]);
    let good = Reply::ok(registry.body(&path));
    let stuck = Reply {
        cut: Some(10),
        hang: true,
        ..good.clone()
    };
    registry.route(&path, [stuck, good]);
    let root = tempfile::tempdir().unwrap();
    let reference = registry.reference("app:1");

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_pull", "--ignored"])
        .env("ROCKER_TEST_ROOT", root.path())
        .env("ROCKER_TEST_IMAGE", reference.to_string())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !registry.requests().contains(&path) {
        assert!(Instant::now() < deadline, "the pull did not get that far");
        thread::sleep(Duration::from_millis(10));
    }
    let tmp = root.path().join("tmp");
    assert_eq!(list(&tmp).len(), 1);

    // Another command must not take away the directory while it is in use.
    let store = open_store(root.path());
    assert_eq!(list(&tmp).len(), 1);

    child.kill().unwrap();
    child.wait().unwrap();
    assert!(list(&root.path().join("images")).is_empty());

    let store_again = open_store(root.path());
    assert!(list(&tmp).is_empty(), "left over from the killed pull");
    pull(&store_again, &reference).unwrap();
    assert!(store.lock().unwrap().resolve(&reference).unwrap().is_some());
}

/// Not a test: the process that `a_killed_pull_can_be_repeated` kills.
#[test]
#[ignore = "started by another test"]
fn helper_pull() {
    let (Ok(root), Ok(image)) = (
        std::env::var("ROCKER_TEST_ROOT"),
        std::env::var("ROCKER_TEST_IMAGE"),
    ) else {
        return;
    };
    let _ = pull(&open_store(Path::new(&root)), &image.parse().unwrap());
}

#[test]
fn concurrent_pulls_share_one_store() {
    let registry = Registry::start();
    let mut references = Vec::new();
    for index in 0..8 {
        // Half of them are the same image.
        let tag = (index / 2).to_string();
        registry.publish("app", &tag, &[base(), app(&tag)]);
        references.push(registry.reference(&format!("app:{tag}")));
    }
    let root = tempfile::tempdir().unwrap();
    thread::scope(|scope| {
        for reference in &references {
            scope.spawn(|| pull(&open_store(root.path()), reference).unwrap());
        }
    });
    let store = open_store(root.path());
    let lock = store.lock().unwrap();
    for reference in &references {
        assert!(lock.resolve(reference).unwrap().is_some(), "{reference}");
    }
    assert_eq!(list(&root.path().join("images")).len(), 4);
    assert_eq!(list(&root.path().join("layers")).len(), 5);
    assert!(list(&root.path().join("tmp")).is_empty());
}

/// Another command may delete a layer between the check and the commit.
#[test]
fn a_layer_removed_during_the_pull_is_downloaded_again() {
    let registry = Registry::start();
    let published = registry.publish("app", "1", &[base()]);
    registry.publish("app", "2", &[base(), app("x")]);
    let root = tempfile::tempdir().unwrap();
    let store = open_store(root.path());
    pull(&store, &registry.reference("app:1")).unwrap();

    let layer = root.path().join("layers").join(published.diff_ids[0].hex());
    let reference = registry.reference("app:2");
    let id = engine::pull(&store, &client(), &reference, &mut |event| {
        if let PullEvent::LayerExists(_) = event {
            fs::remove_dir_all(&layer).unwrap();
        }
    })
    .unwrap();
    assert!(layer.exists());
    assert!(store.lock().unwrap().image(&id).unwrap().is_some());
}
