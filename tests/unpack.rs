//! Unpacking of hostile and unusual layers, without root.

mod common;

use std::fs;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use common::layer::{Layer, header};
use common::list;
use rocker::Privilege;
use rocker::store::{UnpackError, unpack};
use tar::EntryType;
use tempfile::TempDir;

/// A layer directory next to a directory that must stay untouched.
struct Sandbox {
    base: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        fs::create_dir(base.path().join("layer")).unwrap();
        fs::create_dir(base.path().join("outside")).unwrap();
        fs::write(base.path().join("outside/secret"), "original").unwrap();
        Self { base }
    }

    fn root(&self) -> PathBuf {
        self.base.path().join("layer")
    }

    fn outside(&self) -> String {
        self.base
            .path()
            .join("outside")
            .into_os_string()
            .into_string()
            .unwrap()
    }

    fn unpack(&self, layer: Layer) -> Result<u64, UnpackError> {
        self.unpack_bytes(&layer.finish())
    }

    fn unpack_bytes(&self, bytes: &[u8]) -> Result<u64, UnpackError> {
        let target = fs::File::open(self.root()).unwrap();
        let result = unpack(bytes, target.as_fd(), Privilege::Unprivileged);
        // Checked after every single unpack in this file.
        assert_eq!(list(self.base.path()), ["layer", "outside"]);
        assert_eq!(list(&self.base.path().join("outside")), ["secret"]);
        let secret = self.base.path().join("outside/secret");
        assert_eq!(fs::read_to_string(&secret).unwrap(), "original");
        assert_eq!(fs::metadata(&secret).unwrap().nlink(), 1);
        result
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root().join(path)).unwrap()
    }
}

#[track_caller]
fn assert_refused(layer: Layer) {
    let sandbox = Sandbox::new();
    match sandbox.unpack(layer) {
        Err(UnpackError::Refused { .. }) => {}
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn is_whiteout(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.file_type().is_char_device() && meta.rdev() == 0)
}

fn is_opaque(path: &Path) -> bool {
    let directory = fs::File::open(path).unwrap();
    let mut value = [0; 8];
    match rustix::fs::fgetxattr(&directory, "user.overlay.opaque", &mut value[..]) {
        Ok(length) => value[..length] == *b"y",
        Err(rustix::io::Errno::NODATA) => false,
        Err(errno) => panic!("{errno}"),
    }
}

#[test]
fn unpacks_ordinary_content() {
    let sandbox = Sandbox::new();
    let size = sandbox
        .unpack(
            Layer::new()
                .dir("./")
                .dir("bin/")
                .file_with_mode("bin/tool", "#!/bin/sh\n", 0o4755)
                .symlink("bin/alias", "tool")
                .symlink("broken", "/does/not/exist")
                .hard_link("bin/same", "bin/tool")
                .raw(&header(EntryType::Fifo, "pipe", "", 0, 0o600), b"")
                .file("no/parent/entry", "x"),
        )
        .unwrap();

    assert_eq!(size, 11);
    let root = sandbox.root();
    assert_eq!(list(&root), ["bin", "broken", "no", "pipe"]);
    let tool = fs::metadata(root.join("bin/tool")).unwrap();
    assert_eq!(tool.permissions().mode() & 0o7777, 0o4755);
    assert_eq!(tool.mtime(), 1_600_000_000);
    assert_eq!(
        tool.ino(),
        fs::metadata(root.join("bin/same")).unwrap().ino()
    );
    assert_eq!(
        fs::read_link(root.join("bin/alias")).unwrap(),
        Path::new("tool")
    );
    let broken = fs::symlink_metadata(root.join("broken")).unwrap();
    assert_eq!(broken.mtime(), 1_600_000_000);
    // Adding files afterwards must not change the time of the directory.
    let bin = fs::metadata(root.join("bin")).unwrap();
    assert_eq!(bin.mtime(), 1_600_000_000);
    let implied = fs::metadata(root.join("no/parent")).unwrap();
    assert_eq!(implied.permissions().mode() & 0o7777, 0o755);
}

#[test]
fn refuses_parent_directory_components() {
    for path in [
        "..",
        "../outside/secret",
        "a/../../outside/secret",
        "a/..",
        "/../outside/secret",
        ".././x",
    ] {
        assert_refused(Layer::new().dir("a").file(path, "evil"));
        assert_refused(Layer::new().dir("a").dir(path));
        assert_refused(Layer::new().dir("a").symlink(path, "x"));
        assert_refused(Layer::new().file("f", "x").hard_link(path, "f"));
    }
    // The same through a PAX path, which replaces the one in the header.
    assert_refused(
        Layer::new()
            .pax(&[("path", b"../outside/secret")])
            .file("innocent", "evil"),
    );
}

#[test]
fn absolute_paths_stay_inside_the_layer() {
    let sandbox = Sandbox::new();
    let target = format!("{}/secret", sandbox.outside());
    sandbox
        .unpack(Layer::new().file(&target, "inside").file("//etc//x", "y"))
        .unwrap();
    assert_eq!(sandbox.read(target.trim_start_matches('/')), "inside");
    assert_eq!(sandbox.read("etc/x"), "y");
}

#[test]
fn symlinks_to_the_outside_are_not_followed() {
    for depth in ["", "sub/"] {
        for relative in [false, true] {
            let sandbox = Sandbox::new();
            let target = if relative {
                "../../../../../../../../..".to_owned() + &sandbox.outside()
            } else {
                sandbox.outside()
            };
            let link = format!("{depth}link");
            // The target does not exist below the layer root.
            let result = sandbox.unpack(
                Layer::new()
                    .symlink(&link, &target)
                    .file(&format!("{link}/secret"), "evil"),
            );
            assert!(
                matches!(result, Err(UnpackError::Refused { .. })),
                "{result:?}"
            );
        }
    }
}

#[test]
fn symlinks_resolve_as_if_the_layer_were_the_root() {
    let sandbox = Sandbox::new();
    sandbox
        .unpack(
            Layer::new()
                .dir("usr/lib")
                .symlink("lib", "/usr/lib")
                .symlink("up", "../../usr")
                .file("lib/a", "a")
                .file("up/lib/b", "b"),
        )
        .unwrap();
    assert_eq!(sandbox.read("usr/lib/a"), "a");
    assert_eq!(sandbox.read("usr/lib/b"), "b");
    assert!(sandbox.root().join("lib").is_symlink());
}

#[test]
fn symlink_loops_are_errors() {
    let sandbox = Sandbox::new();
    let layer = Layer::new()
        .symlink("a", "b")
        .symlink("b", "a")
        .file("a/x", "evil");
    assert!(sandbox.unpack(layer).is_err());
}

#[test]
fn an_entry_replaces_a_symlink_instead_of_writing_through_it() {
    let sandbox = Sandbox::new();
    let secret = format!("{}/secret", sandbox.outside());
    let outside = sandbox.outside();
    sandbox
        .unpack(
            Layer::new()
                .symlink("file", &secret)
                .file("file", "new")
                .symlink("dir", &outside)
                .dir("dir")
                .file("dir/secret", "new"),
        )
        .unwrap();
    assert_eq!(sandbox.read("file"), "new");
    assert_eq!(sandbox.read("dir/secret"), "new");
}

#[test]
fn directory_times_do_not_follow_a_later_symlink() {
    let sandbox = Sandbox::new();
    let before = fs::metadata(sandbox.outside()).unwrap().mtime();
    let outside = sandbox.outside();
    sandbox
        .unpack(Layer::new().dir("dir").symlink("dir", &outside))
        .unwrap();
    assert_eq!(fs::metadata(sandbox.outside()).unwrap().mtime(), before);
}

#[test]
fn hard_links_cannot_reach_outside() {
    let sandbox = Sandbox::new();
    let secret = format!("{}/secret", sandbox.outside());
    let outside = sandbox.outside();
    for layer in [
        Layer::new().hard_link("link", "../outside/secret"),
        Layer::new().hard_link("link", &secret),
        Layer::new()
            .symlink("dir", &outside)
            .hard_link("link", "dir/secret"),
        Layer::new().hard_link("link", "missing"),
        Layer::new().hard_link("link", "/"),
        Layer::new().dir("dir").hard_link("link", "dir"),
        Layer::new().file("d/f", "x").hard_link("d", "d/f"),
        Layer::new().file(".wh.gone", "").hard_link("link", "gone"),
    ] {
        let sandbox = Sandbox::new();
        let result = sandbox.unpack(layer);
        assert!(
            matches!(result, Err(UnpackError::Refused { .. })),
            "{result:?}"
        );
    }

    // A hard link to a symlink links the symlink, not what it points at.
    sandbox
        .unpack(
            Layer::new()
                .symlink("symlink", &secret)
                .hard_link("link", "symlink"),
        )
        .unwrap();
    assert!(sandbox.root().join("link").is_symlink());
}

#[test]
fn a_hard_link_to_itself_keeps_the_file() {
    let sandbox = Sandbox::new();
    sandbox
        .unpack(Layer::new().file("f", "x").hard_link("f", "./f"))
        .unwrap();
    assert_eq!(sandbox.read("f"), "x");
}

#[test]
fn whiteouts_become_overlay_markers() {
    let sandbox = Sandbox::new();
    sandbox
        .unpack(
            Layer::new()
                .file("etc/.wh.gone", "")
                .file("dir/.wh..wh..opq", "")
                .file(".wh..wh.plnk", ""),
        )
        .unwrap();
    let root = sandbox.root();
    assert_eq!(list(&root), ["dir", "etc"]);
    assert!(is_whiteout(&root.join("etc/gone")));
    assert!(is_opaque(&root.join("dir")));
    assert!(!is_opaque(&root.join("etc")));
}

#[test]
fn whiteouts_never_hide_content_of_the_same_layer() {
    let whiteout_first = Layer::new()
        .file(".wh.file", "")
        .file("file", "new")
        .file(".wh.dir", "")
        .dir("dir")
        .file("dir/x", "new")
        .file(".wh.implied", "")
        .file("implied/x", "new");
    let whiteout_last = Layer::new()
        .file("file", "new")
        .dir("dir")
        .file("dir/x", "new")
        .file("implied/x", "new")
        .file(".wh.file", "")
        .file(".wh.dir", "")
        .file(".wh.implied", "");
    for layer in [whiteout_first, whiteout_last] {
        let sandbox = Sandbox::new();
        sandbox.unpack(layer).unwrap();
        assert_eq!(sandbox.read("file"), "new");
        for directory in ["dir", "implied"] {
            assert_eq!(sandbox.read(&format!("{directory}/x")), "new");
            // Files of the deleted directory must not shine through.
            assert!(is_opaque(&sandbox.root().join(directory)), "{directory}");
        }
    }
}

#[test]
fn refuses_malformed_whiteouts() {
    for name in [".wh.", ".wh..", ".wh...", "a/.wh.."] {
        assert_refused(Layer::new().file(name, ""));
    }
    assert_refused(Layer::new().dir(".wh.x"));
    assert_refused(Layer::new().symlink(".wh.x", "/etc"));
    assert_refused(Layer::new().file(".wh.x/file", ""));
    assert_refused(Layer::new().file(".wh.x", "").hard_link("y", ".wh.x"));
}

#[test]
fn refuses_a_device_that_overlayfs_reads_as_whiteout() {
    assert_refused(Layer::new().device(EntryType::Char, "null", 0, 0));
}

#[test]
fn device_nodes_need_root() {
    // The root variant is in m1_root.rs. Here only the failure can be checked.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let sandbox = Sandbox::new();
    let result = sandbox.unpack(Layer::new().device(EntryType::Block, "sda", 8, 0));
    assert!(
        matches!(result, Err(UnpackError::Entry { .. })),
        "{result:?}"
    );
    assert!(list(&sandbox.root()).is_empty());
}

#[test]
fn refuses_broken_entries() {
    assert_refused(Layer::new().raw(&header(EntryType::Regular, "", "", 0, 0o644), b""));
    assert_refused(Layer::new().file(".", "x"));
    assert_refused(Layer::new().symlink("link", ""));
    assert_refused(Layer::new().raw(&header(EntryType::new(b'V'), "x", "", 0, 0o644), b""));
    assert_refused(Layer::new().pax(&[("path", b"a\0b")]).file("x", ""));
    assert_refused(Layer::new().pax(&[("mtime", b"soon")]).file("x", ""));
    assert_refused(Layer::new().pax(&[("uid", b"4294967296")]).file("x", ""));
}

#[test]
fn truncated_archives_are_errors() {
    let bytes = Layer::new()
        .file("first", "ok")
        .file("second", &"x".repeat(5000))
        .finish();
    // Inside the content of the second file, and inside its header.
    for length in [512 + 512 + 512 + 100, 512 + 512 + 100] {
        let sandbox = Sandbox::new();
        let result = sandbox.unpack_bytes(&bytes[..length]);
        assert!(
            matches!(result, Err(UnpackError::Archive(_))),
            "{length}: {result:?}"
        );
    }
}

#[test]
fn corrupt_headers_are_errors() {
    let mut bytes = Layer::new().file("file", "content").finish();
    bytes[0] ^= 0xff;
    let result = Sandbox::new().unpack_bytes(&bytes);
    assert!(matches!(result, Err(UnpackError::Archive(_))), "{result:?}");
}

#[test]
fn layers_cannot_set_overlay_attributes() {
    let sandbox = Sandbox::new();
    sandbox
        .unpack(
            Layer::new()
                .pax(&[
                    ("SCHILY.xattr.user.overlay.opaque", b"y"),
                    ("SCHILY.xattr.trusted.overlay.redirect", b"/etc"),
                    ("SCHILY.xattr.user.note", b"kept"),
                ])
                .dir("dir"),
        )
        .unwrap();
    let directory = fs::File::open(sandbox.root().join("dir")).unwrap();
    let mut names = [0; 256];
    let length = rustix::fs::flistxattr(&directory, &mut names[..]).unwrap();
    assert_eq!(&names[..length], b"user.note\0");
}

#[test]
fn pax_records_override_the_header() {
    let sandbox = Sandbox::new();
    let long = format!(
        "{}/file",
        "long-directory-name/".repeat(10).trim_end_matches('/')
    );
    sandbox
        .unpack(
            Layer::new()
                .pax(&[("path", long.as_bytes()), ("mtime", b"1500000000.25")])
                .file("short", "x"),
        )
        .unwrap();
    let meta = fs::metadata(sandbox.root().join(long)).unwrap();
    assert_eq!(
        (meta.mtime(), meta.mtime_nsec()),
        (1_500_000_000, 250_000_000)
    );
}

#[test]
fn later_entries_replace_earlier_ones() {
    let sandbox = Sandbox::new();
    sandbox
        .unpack(
            Layer::new()
                .file("a", "old")
                .file("a", "new")
                .file("tree/deep/file", "x")
                .file("tree", "now a file")
                .file("b", "file")
                .dir("b")
                .file("b/inside", "x")
                .dir("b"),
        )
        .unwrap();
    assert_eq!(sandbox.read("a"), "new");
    assert_eq!(sandbox.read("tree"), "now a file");
    assert_eq!(sandbox.read("b/inside"), "x");
}

#[test]
fn old_archives_mark_directories_by_a_slash() {
    let sandbox = Sandbox::new();
    sandbox
        .unpack(
            Layer::new()
                .file_with_mode("dir/", "", 0o755)
                .file("dir/file", "x"),
        )
        .unwrap();
    assert_eq!(sandbox.read("dir/file"), "x");
}
