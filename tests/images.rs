//! Listing and removing images, without root.

mod common;

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Output};

use common::layer::Layer;
use common::registry::{Published, Registry};
use common::{client, create_container, list, open_store};
use rocker::Error;
use rocker::engine::{self, list_images, remove_image};
use rocker::store::Store;

struct Setup {
    registry: Registry,
    store: Store,
    base: tempfile::TempDir,
}

impl Setup {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        Self {
            registry: Registry::start(),
            store: open_store(base.path()),
            base,
        }
    }

    /// Publishes and pulls an image. Returns its name too.
    fn image(&self, tag: &str, layers: &[Vec<u8>]) -> (Published, String) {
        let published = self.registry.publish("app", tag, layers);
        let reference = self.registry.reference(&format!("app:{tag}"));
        engine::pull(&self.store, &client(), &reference, &mut |_| ()).unwrap();
        (published, reference.to_string())
    }

    fn layers(&self) -> Vec<String> {
        list(&self.base.path().join("layers"))
    }
}

fn layer(name: &str) -> Vec<u8> {
    Layer::new().file(name, name).finish()
}

fn hex(published: &Published, indexes: &[usize]) -> Vec<String> {
    let mut names: Vec<String> = indexes
        .iter()
        .map(|index| published.diff_ids[*index].hex().to_owned())
        .collect();
    names.sort();
    names
}

/// AC-003-7
#[test]
fn an_empty_store_has_no_images() {
    let setup = Setup::new();
    assert!(list_images(&setup.store).unwrap().is_empty());
}

/// AC-003-1
#[test]
fn images_are_listed_with_name_tag_and_size() {
    let setup = Setup::new();
    let (first, _) = setup.image("1", &[layer("a")]);
    // The name moves to another image, which leaves the first one unnamed.
    let (second, _) = setup.image("1", &[layer("a"), layer("bc")]);

    let rows = list_images(&setup.store).unwrap();
    assert_eq!(rows.len(), 2);
    let named = rows.iter().find(|row| row.id == second.id).unwrap();
    let repository = setup.registry.reference("app:1").familiar_repository();
    assert_eq!(named.repository.as_deref(), Some(repository.as_str()));
    assert_eq!(named.tag.as_deref(), Some("1"));
    assert_eq!(named.size, 3);
    let unnamed = rows.iter().find(|row| row.id == first.id).unwrap();
    assert_eq!((&unnamed.repository, &unnamed.tag), (&None, &None));
}

/// The part of AC-003-6 that needs no running container.
#[test]
fn removing_an_image_keeps_layers_others_use() {
    let setup = Setup::new();
    let (first, first_name) = setup.image("1", &[layer("shared"), layer("one")]);
    let (second, second_name) = setup.image("2", &[layer("shared"), layer("two")]);
    assert_eq!(setup.layers().len(), 3);

    let removed = remove_image(&setup.store, &first_name).unwrap();
    assert_eq!(removed.deleted, Some(first.id));
    assert_eq!(setup.layers(), hex(&second, &[0, 1]));
    assert_eq!(list_images(&setup.store).unwrap().len(), 1);

    remove_image(&setup.store, &second_name).unwrap();
    assert!(setup.layers().is_empty());
    assert!(list(&setup.base.path().join("images")).is_empty());
    assert!(list(&setup.base.path().join("tmp")).is_empty());
}

/// AC-003-5
#[test]
fn an_image_used_by_a_container_stays() {
    let setup = Setup::new();
    let (published, name) = setup.image("1", &[layer("a")]);
    let container = create_container(&setup.store, &published.id, "busy");
    let short = container.id()[..12].to_owned();
    for input in [&name, &published.id.to_string()] {
        let error = remove_image(&setup.store, input).unwrap_err();
        assert!(matches!(error, Error::ImageInUse { .. }), "{error}");
        let message = error.to_string();
        assert!(
            message.contains("busy") && message.contains(&short),
            "{message}"
        );
        assert_eq!(list_images(&setup.store).unwrap().len(), 1);
        assert_eq!(setup.layers().len(), 1);
    }

    let lock = setup.store.lock().unwrap();
    let trash = lock.remove_container(container).unwrap();
    drop(lock);
    drop(trash);
    remove_image(&setup.store, &name).unwrap();
    assert!(setup.layers().is_empty());
}

#[test]
fn a_container_that_cannot_be_read_protects_all_images() {
    let setup = Setup::new();
    let (published, name) = setup.image("1", &[layer("a")]);
    let container = create_container(&setup.store, &published.id, "broken");
    let directory = setup.base.path().join("containers").join(container.id());
    std::fs::write(directory.join("config.json"), "{").unwrap();
    let error = remove_image(&setup.store, &name).unwrap_err();
    assert!(error.to_string().contains(container.id()), "{error}");
    assert_eq!(setup.layers().len(), 1);
}

#[test]
fn names_are_removed_before_the_image() {
    let setup = Setup::new();
    let (published, first) = setup.image("1", &[layer("a")]);
    let (_, second) = setup.image("2", &[layer("a")]);

    let error = remove_image(&setup.store, &published.id.to_string()).unwrap_err();
    assert!(matches!(error, Error::ImageHasSeveralNames { .. }));

    let removed = remove_image(&setup.store, &first).unwrap();
    assert_eq!(removed.untagged.len(), 1);
    assert_eq!(removed.deleted, None);
    assert_eq!(setup.layers().len(), 1);

    // By ID is fine when there is one name.
    let removed = remove_image(&setup.store, published.id.short()).unwrap();
    assert_eq!(removed.untagged[0].to_string(), second);
    assert_eq!(removed.deleted, Some(published.id));
}

/// AC-004-4
#[test]
fn unknown_images_are_named_in_the_error() {
    let setup = Setup::new();
    for input in ["nope:1", "0123456789ab", "", "Not A Name"] {
        let error = remove_image(&setup.store, input).unwrap_err();
        assert!(matches!(error, Error::ImageNotFound(_)), "{error}");
        assert!(error.to_string().contains(input), "{error}");
    }
}

#[test]
fn the_writable_layer_repeats_the_attributes_of_the_image_root() {
    let setup = Setup::new();
    let root = common::layer::header(tar::EntryType::Directory, "./", "", 0, 0o1777);
    let (published, _) = setup.image("1", &[layer("a"), Layer::new().raw(&root, b"").finish()]);
    let container = create_container(&setup.store, &published.id, "c");
    let mode = std::fs::metadata(container.upper()).unwrap().mode();
    assert_eq!(mode & 0o7777, 0o1777);
}

#[test]
fn a_container_is_taken_care_of_while_it_is_owned() {
    let setup = Setup::new();
    let (published, _) = setup.image("1", &[layer("a")]);
    let container = create_container(&setup.store, &published.id, "c");
    let id = container.id().to_owned();
    let lock = setup.store.lock().unwrap();
    assert!(lock.own_container(&id).unwrap().is_none());
    drop(container);
    assert!(lock.own_container(&id).unwrap().is_some());
}

fn in_user_namespace(root: &Path, args: &[&str]) -> Output {
    Command::new("unshare")
        .args(["--user", "--map-root-user"])
        .arg(env!("CARGO_BIN_EXE_rocker-userns"))
        .args(args)
        .env("ROCKER_ROOT", root)
        .output()
        .unwrap()
}

/// AC-003-1, AC-003-7 and AC-004-4 through the command line.
#[test]
fn the_commands_print_what_happened() {
    let setup = Setup::new();
    let run = |args: &[&str]| {
        let output = in_user_namespace(setup.base.path(), args);
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let (code, stdout, stderr) = run(&["images"]);
    assert_eq!((code, stdout.lines().count()), (Some(0), 1), "{stderr}");

    let (published, name) = setup.image("1", &[layer("a")]);
    let (code, stdout, _) = run(&["images"]);
    assert_eq!(code, Some(0));
    let row = stdout.lines().nth(1).unwrap();
    assert!(row.contains(published.id.short()), "{stdout}");
    assert!(row.ends_with("1B"), "{stdout}");

    // The failure of one argument does not stop the next.
    let (code, stdout, stderr) = run(&["rmi", "missing", &name]);
    assert_eq!(code, Some(1));
    assert_eq!(stderr, "rocker: no such image: missing\n");
    assert!(stdout.contains(&format!("Deleted: {}", published.id)));
}
