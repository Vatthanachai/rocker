//! What can only be checked as root. How to run it is described in `readme.md`.

mod common;

use std::fs;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use common::container::{Rocker, tools_layer};
use common::layer::{Layer, header};
use common::{list, require_root};
use rocker::Privilege;
use rocker::store::unpack;
use tar::EntryType;

fn unpack_into(path: &Path, layer: Layer) {
    fs::create_dir(path).unwrap();
    let target = fs::File::open(path).unwrap();
    unpack(&layer.finish()[..], target.as_fd(), Privilege::Root).unwrap();
}

// Everything that also works in a user namespace, again with real root.
common::scenarios::test_scenarios!(Privilege::Root, [ignore = "requires root"]);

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
    let rocker = Rocker::new(Privilege::Root);
    let registry = &rocker.registry;
    registry.require_token();
    registry.publish("app", "1", &[Layer::new().file("app", "x").finish()]);

    let output = rocker
        .rocker(&["pull", &registry.reference("app:1").to_string()])
        .ok();
    assert!(output.contains("app:1"));
    let refs = fs::read(rocker.root().join("refs.json")).unwrap();

    let missing = registry.reference("app:nope").to_string();
    let ran = rocker.rocker(&["pull", &missing]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(ran.stderr.contains(&missing), "{ran:?}");
    assert_eq!(fs::read(rocker.root().join("refs.json")).unwrap(), refs);

    let ran = rocker.rocker(&["pull", "Not A Name"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(ran.stderr.contains("Not A Name"), "{ran:?}");
}

/// AC-001-1, AC-002-1, AC-002-3, AC-002-4, AC-003-1 and AC-018-5 as written in
/// the requirement. Needs the internet as well.
#[test]
#[ignore = "requires root"]
fn alpine_from_docker_hub_runs() {
    let rocker = Rocker::new(Privilege::Root);
    let image = "alpine:3.22";
    rocker.rocker(&["pull", image]).ok();
    let images = rocker.rocker(&["images"]).ok();
    let row = images.lines().nth(1).unwrap();
    let columns: Vec<&str> = row.split_whitespace().collect();
    assert_eq!(columns[..2], ["alpine", "3.22"], "{images}");
    let layers = list(&rocker.root().join("layers"));
    let shadow = rocker
        .root()
        .join("layers")
        .join(&layers[0])
        .join("diff/etc/shadow");
    let shadow = fs::metadata(shadow).unwrap();
    // Group shadow is 42 in Alpine.
    assert_eq!((shadow.uid(), shadow.gid()), (0, 42));

    let run = |args: &[&str]| {
        rocker
            .rocker(&[&["run", "--rm", image], args].concat())
            .ok()
    };
    assert!(run(&["cat", "/etc/alpine-release"]).starts_with("3.22"));
    let processes = run(&["ps", "-o", "pid,comm"]);
    let processes: Vec<&str> = processes.lines().skip(1).map(str::trim).collect();
    assert_eq!(processes, ["1 ps"]);
    let script = "touch /f && chown nobody:nobody /f && ls -ln /f && su -s /bin/sh nobody -c id";
    let output = run(&["sh", "-c", script]);
    assert!(output.contains(" 65534    65534 "), "{output}");
    assert!(output.contains("uid=65534(nobody)"), "{output}");
}

/// AC-002-9 for users that a namespace with one user does not have.
#[test]
#[ignore = "requires root"]
fn the_user_can_be_chosen() {
    let rocker = Rocker::new(Privilege::Root);
    let config = serde_json::json!({"Env": ["PATH=/bin"], "User": "app"});
    let image = rocker.image("user", config, &[tools_layer()]);
    let script = "id -u; id -g; id -G; echo $HOME; echo ok > /dev/stdout; echo ok > /dev/stderr";
    let run = |args: &[&str]| {
        let args = [&["run", "--rm"], args, &[&image, "sh", "-c", script]].concat();
        let ran = rocker.rocker(&args);
        assert_eq!(ran.stderr, "ok\n", "{ran:?}");
        ran.ok()
    };
    assert_eq!(run(&[]), "1000\n1001\n1001 1500\n/home/app\nok\n");
    assert_eq!(run(&["-u", "0"]), "0\n0\n0\n/root\nok\n");
    assert_eq!(run(&["-u", "77:88"]), "77\n88\n88\n/\nok\n");
    assert_eq!(
        run(&["-u", "app:extra"]),
        "1000\n1500\n1500\n/home/app\nok\n"
    );

    // An ordinary user has no capability, and the working directory exists.
    let script = "pwd; while read name value; do case $name in Cap[PE]*) echo $value;; esac; \
                  done < /proc/self/status";
    let output = rocker
        .rocker(&["run", "--rm", "-w", "/new/dir", &image, "sh", "-c", script])
        .ok();
    assert_eq!(output, "/new/dir\n0000000000000000\n0000000000000000\n");
}

/// AC-018-4. The disk is only ever read. What would show a missing protection
/// is `/dev/zero`, which cannot be damaged.
#[test]
#[ignore = "requires root"]
fn devices_of_the_host_are_out_of_reach() {
    let rocker = Rocker::new(Privilege::Root);
    let disk = fs::metadata("/").unwrap().dev();
    let (major, minor) = (rustix::fs::major(disk), rustix::fs::minor(disk));
    let devices = Layer::new()
        .device(EntryType::Char, "zero", 1, 5)
        .device(EntryType::Block, "disk", major, minor)
        .finish();
    let config = serde_json::json!({"Env": ["PATH=/bin"]});
    let image = rocker.image("devices", config, &[tools_layer(), devices]);
    let sh = |script: &str| rocker.rocker(&["run", "--rm", &image, "sh", "-c", script]);

    assert!(sh("ls -l /zero").ok().starts_with('c'));
    assert!(sh("ls -l /disk").ok().starts_with('b'));
    for path in ["/zero", "/disk"] {
        let ran = sh(&format!("head -c 1 {path}"));
        assert_eq!(ran.code, Some(1), "{ran:?}");
        assert!(ran.stderr.contains("Permission denied"), "{ran:?}");
    }
    let disk = format!("b {major} {minor}");
    for (directory, device) in [
        ("/", "c 1 5"),
        ("/dev", "c 1 5"),
        ("/dev/shm", "c 1 5"),
        ("/", &disk),
    ] {
        let ran = sh(&format!("mknod {directory}/made {device}"));
        assert_eq!(ran.code, Some(1), "{ran:?}");
        assert!(ran.stderr.contains("Operation not permitted"), "{ran:?}");
    }
    // The devices of rocker itself work.
    let output =
        sh("head -c 3 /dev/zero; head -c 1 /dev/urandom > /dev/null; ls -l /dev/null").ok();
    assert!(output.starts_with("\0\0\0crw-rw-rw-"), "{output:?}");
}

/// AC-005-1
#[test]
#[ignore = "requires root"]
fn twenty_containers_leave_nothing_behind() {
    let rocker = Rocker::new(Privilege::Root);
    let image = rocker.tools();
    let resources = || {
        (
            fs::read_to_string("/proc/self/mountinfo").unwrap(),
            list(Path::new("/sys/class/net")),
        )
    };
    let before = resources();
    for _ in 0..20 {
        // Reports its own cgroup, seen from the host.
        let mut started =
            rocker.start(&["run", "--rm", &image, "sh", "-c", "echo ready; sleep 0.1"]);
        assert_eq!(started.line(), "ready");
        let id = rocker.containers()[0].clone();
        let cgroup = Path::new("/sys/fs/cgroup/rocker").join(id);
        let processes = fs::read_to_string(cgroup.join("cgroup.procs")).unwrap();
        assert_ne!(processes, "", "the container is not in its cgroup");
        assert_eq!(started.wait(Duration::from_secs(5)), Some(0));
        assert!(!cgroup.exists());
        assert!(rocker.containers().is_empty());
    }
    assert_eq!(resources(), before);
}

/// AC-003-4
#[test]
#[ignore = "requires root"]
fn a_running_container_can_be_removed_by_force() {
    let rocker = Rocker::new(Privilege::Root);
    let image = rocker.tools();
    let script = "trap '' INT TERM HUP; echo ready; while :; do sleep 60; done";
    for args in [&["--name", "victim"][..], &["--name", "victim", "--rm"]] {
        let command = [&["run"], args, &[&image, "sh", "-c", script]].concat();
        let mut started = rocker.start(&command);
        started.line();
        let cgroup = Path::new("/sys/fs/cgroup/rocker").join(&rocker.containers()[0]);
        assert_eq!(rocker.rocker(&["rm", "victim"]).code, Some(1));
        assert!(started.is_running());
        rocker.rocker(&["rm", "-f", "victim"]).ok();
        assert_eq!(started.wait(Duration::from_secs(5)), Some(137));
        assert!(rocker.containers().is_empty());
        assert!(!cgroup.exists());
    }
}

/// Killing a supervisor leaves its cgroup, which the next command removes
/// together with everything that still runs in it.
#[test]
#[ignore = "requires root"]
fn leftover_cgroups_are_removed() {
    let rocker = Rocker::new(Privilege::Root);
    let image = rocker.tools();
    let mut started = rocker.start(&["run", &image, "sh", "-c", "echo ready; sleep 60"]);
    started.line();
    let cgroup = Path::new("/sys/fs/cgroup/rocker").join(&rocker.containers()[0]);
    started.signal(rustix::process::Signal::KILL);
    started.wait(Duration::from_secs(5));
    assert!(cgroup.exists());
    // Stands for a process that did not end with the supervisor.
    let mut survivor = Command::new("sleep").arg("20").spawn().unwrap();
    fs::write(cgroup.join("cgroup.procs"), survivor.id().to_string()).unwrap();
    let all = rocker.rocker(&["ps", "-a"]).ok();
    let ended = survivor.wait().unwrap();
    assert!(all.contains("Exited (255)"), "{all}");
    assert!(!cgroup.exists());
    assert!(!ended.success());
}
