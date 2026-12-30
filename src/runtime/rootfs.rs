//! Builds the file system a container sees. Runs inside its mount namespace,
//! while the host is still visible.

use std::ffi::{CStr, CString};
use std::fs;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use rustix::fs::{
    AtFlags, CWD, FileType, Mode, OFlags, ResolveFlags, Timespec, Timestamps, utimensat,
};
use rustix::io::Errno;
use rustix::mount::{
    FsMountFlags, FsOpenFlags, MountAttrFlags, MountPropagationFlags, MoveMountFlags,
    OpenTreeFlags, UnmountFlags,
};

use super::InitSpec;
use super::channel::InitError;
use crate::{Privilege, sys};

/// Directories right below the root that are created in the writable layer if the
/// image does not have them.
pub const MOUNTPOINTS: [&str; 3] = ["proc", "dev", "sys"];

/// Kernel settings that root may read but not write. The kernel checks only the
/// owner of many of these files, so removing capabilities does not protect them.
const READ_ONLY: [&str; 5] = [
    "proc/bus",
    "proc/fs",
    "proc/irq",
    "proc/sys",
    "proc/sysrq-trigger",
];

/// Files that tell about the host or its other processes.
const HIDDEN: [&str; 10] = [
    "proc/acpi",
    "proc/asound",
    "proc/kcore",
    "proc/keys",
    "proc/latency_stats",
    "proc/sched_debug",
    "proc/scsi",
    "proc/timer_list",
    "proc/timer_stats",
    "sys/firmware",
];

/// Name, major and minor number.
const DEVICES: [(&str, u32, u32); 6] = [
    ("null", 1, 3),
    ("zero", 1, 5),
    ("full", 1, 7),
    ("random", 1, 8),
    ("urandom", 1, 9),
    ("tty", 5, 0),
];

const DEVICE_LINKS: [(&str, &str); 5] = [
    ("/proc/self/fd", "fd"),
    ("/proc/self/fd/0", "stdin"),
    ("/proc/self/fd/1", "stdout"),
    ("/proc/self/fd/2", "stderr"),
    ("pts/ptmx", "ptmx"),
];

const DEFAULT_ATTRIBUTES: MountAttrFlags = MountAttrFlags::MOUNT_ATTR_NOSUID
    .union(MountAttrFlags::MOUNT_ATTR_NODEV)
    .union(MountAttrFlags::MOUNT_ATTR_NOEXEC);

type Result<T> = std::result::Result<T, InitError>;

/// Adds what was being done to an error.
trait Step<T> {
    fn step(self, step: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: Into<std::io::Error>> Step<T> for std::result::Result<T, E> {
    fn step(self, step: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|error| InitError::setup(step(), &error.into()))
    }
}

/// Mounts everything and makes it the root of this process. Nothing of the host
/// can be reached afterwards. `etc` has the names and contents of files that
/// appear in `/etc` but never in the writable layer.
pub(super) fn enter(spec: &InitSpec, etc: &[(&str, String)]) -> Result<()> {
    make_mounts_private()?;
    let places = make_places(spec, etc)?;
    let root = mount_overlay(spec, places.layer.as_deref())?;
    let root = root.as_fd();
    if places.layer.is_some() {
        for (name, _) in etc {
            mount_file(places.files.as_fd(), root, name).step(|| format!("mount /etc/{name}"))?;
        }
    }
    mount_at(root, "proc", "proc", &[], DEFAULT_ATTRIBUTES)?;
    mount_dev(root, spec.privilege)?;
    let read_only = DEFAULT_ATTRIBUTES | MountAttrFlags::MOUNT_ATTR_RDONLY;
    mount_at(root, "sys", "sysfs", &[], read_only)?;
    mount_at(root, "sys/fs/cgroup", "cgroup2", &[], read_only)?;
    for path in READ_ONLY {
        make_read_only(root, path)?;
    }
    for path in HIDDEN {
        hide(root, path)?;
    }
    change_root(root)
}

/// Like [`enter`], but the image is all there is. Everything written to it,
/// wherever that is, ends up in its writable layer.
pub(super) fn enter_bare(spec: &InitSpec) -> Result<()> {
    make_mounts_private()?;
    let root = mount_overlay(spec, None)?;
    change_root(root.as_fd())
}

/// Files to mount, and an image layer with something to mount them on.
struct Places {
    /// A file system with the files at its top.
    files: OwnedFd,
    /// Goes above all other layers. Missing if `/etc` is no directory.
    layer: Option<PathBuf>,
}

/// An image may lack the files, or have a symlink to nowhere instead. Making
/// them in the writable layer would leave traces in a built image.
fn make_places(spec: &InitSpec, etc: &[(&str, String)]) -> Result<Places> {
    let make = || -> std::io::Result<Places> {
        let options = [("mode", "755"), ("size", "1m")];
        let files = new_mount("tmpfs", &options, DEFAULT_ATTRIBUTES)?;
        // The image is mounted over it, so this needs no directory of its own.
        rustix::mount::move_mount(
            &files,
            "",
            CWD,
            &spec.rootfs,
            MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH,
        )?;
        for (name, content) in etc {
            fs::write(spec.rootfs.join(name), content)?;
        }
        let layer = match image_etc(&spec.layers)? {
            ImageEtc::Directory(meta) => {
                let layer = make_layer(&spec.rootfs, etc)?;
                // The uppermost directory decides what a merged one looks like.
                copy_attributes(&meta, &layer.join("etc"), spec.privilege)?;
                Some(layer)
            }
            ImageEtc::Missing => Some(make_layer(&spec.rootfs, etc)?),
            ImageEtc::Other => None,
        };
        Ok(Places { files, layer })
    };
    make().step(|| "prepare the files in /etc".to_owned())
}

fn make_layer(parent: &Path, etc: &[(&str, String)]) -> std::io::Result<PathBuf> {
    let layer = parent.join("layer");
    fs::create_dir_all(layer.join("etc"))?;
    for (name, _) in etc {
        fs::write(layer.join("etc").join(name), "")?;
    }
    Ok(layer)
}

enum ImageEtc {
    Missing,
    Directory(fs::Metadata),
    /// Nothing sensible can be done with such an image.
    Other,
}

fn image_etc(layers: &[PathBuf]) -> std::io::Result<ImageEtc> {
    for layer in layers {
        match fs::symlink_metadata(layer.join("etc")) {
            Ok(meta) if meta.is_dir() => return Ok(ImageEtc::Directory(meta)),
            // How a layer says that it was deleted.
            Ok(meta) if meta.file_type().is_char_device() => break,
            Ok(_) => return Ok(ImageEtc::Other),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(ImageEtc::Missing)
}

fn copy_attributes(from: &fs::Metadata, to: &Path, privilege: Privilege) -> std::io::Result<()> {
    if privilege == Privilege::Root {
        std::os::unix::fs::chown(to, Some(from.uid()), Some(from.gid()))?;
    }
    rustix::fs::chmod(to, Mode::from_raw_mode(from.mode()))?;
    let time = Timespec {
        tv_sec: from.mtime(),
        tv_nsec: from.mtime_nsec(),
    };
    let times = Timestamps {
        last_access: time,
        last_modification: time,
    };
    Ok(utimensat(CWD, to, &times, AtFlags::empty())?)
}

/// Writes to it do not reach the writable layer.
fn mount_file(files: BorrowedFd<'_>, root: BorrowedFd<'_>, name: &str) -> rustix::io::Result<()> {
    let target = open_inside(root, &format!("etc/{name}"))?;
    let name = CString::new(name).map_err(|_| Errno::INVAL)?;
    attach(clone_mount(files, &name)?.as_fd(), target.as_fd())
}

/// Opens a directory of the host in a way that outlives [`enter_bare`],
/// including what is mounted below it.
pub(super) fn open_context(path: &Path) -> Result<OwnedFd> {
    rustix::mount::open_tree(
        CWD,
        path,
        OpenTreeFlags::OPEN_TREE_CLONE
            | OpenTreeFlags::OPEN_TREE_CLOEXEC
            | OpenTreeFlags::AT_RECURSIVE,
    )
    .step(|| format!("open the build context {}", path.display()))
}

fn make_mounts_private() -> Result<()> {
    // Otherwise the mounts would also appear on the host.
    rustix::mount::mount_change(
        "/",
        MountPropagationFlags::PRIVATE | MountPropagationFlags::REC,
    )
    .step(|| "make mounts private".to_owned())
}

fn change_root(root: BorrowedFd<'_>) -> Result<()> {
    // The old root ends up on top of the new one and is unmounted from there, so
    // the image needs no directory for it.
    rustix::process::fchdir(root).step(|| "enter the root file system".to_owned())?;
    rustix::process::pivot_root(".", ".").step(|| "change the root file system".to_owned())?;
    rustix::mount::unmount(".", UnmountFlags::DETACH).step(|| "leave the host".to_owned())?;
    rustix::process::chdir("/").step(|| "enter the root file system".to_owned())
}

/// `top` is a layer above those of the image.
fn mount_overlay(spec: &InitSpec, top: Option<&Path>) -> Result<OwnedFd> {
    let mut lower: Vec<&Path> = top.into_iter().collect();
    for layer in &spec.layers {
        // The kernel refuses duplicates, and a layer has no effect below itself.
        if !lower.contains(&layer.as_path()) {
            lower.push(layer);
        }
    }
    let mut options: Vec<(&str, &Path)> = lower
        .into_iter()
        .map(|layer| ("lowerdir+", layer))
        .collect();
    options.extend([
        ("upperdir", spec.upper.as_path()),
        ("workdir", spec.work.as_path()),
        // An image must not be able to use features that follow paths stored in
        // its own attributes.
        ("redirect_dir", Path::new("nofollow")),
        ("metacopy", Path::new("off")),
        ("index", Path::new("off")),
    ]);

    let mount = || -> rustix::io::Result<OwnedFd> {
        let context = rustix::mount::fsopen("overlay", FsOpenFlags::FSOPEN_CLOEXEC)?;
        let context = context.as_fd();
        if spec.privilege == Privilege::Unprivileged {
            rustix::mount::fsconfig_set_flag(context, "userxattr")?;
        }
        for (key, value) in &options {
            rustix::mount::fsconfig_set_string(context, *key, *value)?;
        }
        rustix::mount::fsconfig_create(context)?;
        // Images may contain device nodes, for example of the host's disk.
        let mount = rustix::mount::fsmount(
            context,
            FsMountFlags::FSMOUNT_CLOEXEC,
            MountAttrFlags::MOUNT_ATTR_NODEV,
        )?;
        rustix::mount::move_mount(
            &mount,
            "",
            CWD,
            &spec.rootfs,
            MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH,
        )?;
        Ok(mount)
    };
    mount().step(|| "mount the image".to_owned())
}

/// Opens a path below the new root. Symlinks of the image cannot lead outside.
fn open_inside(root: BorrowedFd<'_>, path: &str) -> rustix::io::Result<OwnedFd> {
    loop {
        match rustix::fs::openat2(
            root,
            path,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::IN_ROOT | ResolveFlags::NO_MAGICLINKS,
        ) {
            // The kernel asks for another try when something on the system was
            // renamed or mounted during the lookup.
            Err(Errno::AGAIN | Errno::INTR) => {}
            result => return result,
        }
    }
}

fn attach(mount: BorrowedFd<'_>, target: BorrowedFd<'_>) -> rustix::io::Result<()> {
    rustix::mount::move_mount(
        mount,
        "",
        target,
        "",
        MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH | MoveMountFlags::MOVE_MOUNT_T_EMPTY_PATH,
    )
}

fn new_mount(
    kind: &str,
    options: &[(&str, &str)],
    attributes: MountAttrFlags,
) -> rustix::io::Result<OwnedFd> {
    let context = rustix::mount::fsopen(kind, FsOpenFlags::FSOPEN_CLOEXEC)?;
    for (key, value) in options {
        if value.is_empty() {
            rustix::mount::fsconfig_set_flag(&context, *key)?;
        } else {
            rustix::mount::fsconfig_set_string(&context, *key, *value)?;
        }
    }
    rustix::mount::fsconfig_create(&context)?;
    rustix::mount::fsmount(&context, FsMountFlags::FSMOUNT_CLOEXEC, attributes)
}

/// Mounts a new file system. The directory is created if it is missing, which is
/// only possible right below the root.
fn mount_at(
    root: BorrowedFd<'_>,
    path: &str,
    kind: &str,
    options: &[(&str, &str)],
    attributes: MountAttrFlags,
) -> Result<OwnedFd> {
    let mount = || {
        let target = match open_inside(root, path) {
            Err(Errno::NOENT) if !path.contains('/') => {
                rustix::fs::mkdirat(root, path, Mode::from_raw_mode(0o755))?;
                open_inside(root, path)?
            }
            target => target?,
        };
        let mount = new_mount(kind, options, attributes)?;
        attach(mount.as_fd(), target.as_fd())?;
        Ok::<_, Errno>(mount)
    };
    mount().step(|| format!("mount /{path}"))
}

fn mount_dev(root: BorrowedFd<'_>, privilege: Privilege) -> Result<()> {
    let dev = mount_at(
        root,
        "dev",
        "tmpfs",
        &[("mode", "755"), ("size", "65536k")],
        MountAttrFlags::MOUNT_ATTR_NOSUID,
    )?;
    for (name, major, minor) in DEVICES {
        create_device(dev.as_fd(), name, major, minor, privilege)
            .step(|| format!("create /dev/{name}"))?;
    }
    for (target, name) in DEVICE_LINKS {
        rustix::fs::symlinkat(target, &dev, name).step(|| format!("create /dev/{name}"))?;
    }
    for name in ["pts", "shm", "mqueue"] {
        rustix::fs::mkdirat(&dev, name, Mode::from_raw_mode(0o755))
            .step(|| format!("create /dev/{name}"))?;
    }

    let mut terminals = vec![("newinstance", ""), ("ptmxmode", "0666"), ("mode", "0620")];
    if privilege == Privilege::Root {
        // Group tty. A user namespace with one user has no such group.
        terminals.push(("gid", "5"));
    }
    let no_exec = MountAttrFlags::MOUNT_ATTR_NOSUID | MountAttrFlags::MOUNT_ATTR_NOEXEC;
    mount_at(root, "dev/pts", "devpts", &terminals, no_exec)?;
    let shared_memory = [("mode", "1777"), ("size", "65536k")];
    mount_at(root, "dev/shm", "tmpfs", &shared_memory, DEFAULT_ATTRIBUTES)?;
    mount_at(root, "dev/mqueue", "mqueue", &[], DEFAULT_ATTRIBUTES)?;
    Ok(())
}

/// Makes a terminal available as `/dev/console`. Works on the root of this
/// process, after [`enter`].
pub(super) fn add_console(terminal: &CStr) -> rustix::io::Result<()> {
    let mount = clone_mount(CWD, terminal)?;
    let mode = Mode::from_raw_mode(0o600);
    rustix::fs::mknodat(CWD, "/dev/console", FileType::RegularFile, mode, 0)?;
    rustix::mount::move_mount(
        mount,
        "",
        CWD,
        "/dev/console",
        MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH,
    )
}

fn create_device(
    dev: BorrowedFd<'_>,
    name: &str,
    major: u32,
    minor: u32,
    privilege: Privilege,
) -> rustix::io::Result<()> {
    let mode = Mode::from_raw_mode(0o666);
    match privilege {
        Privilege::Root => {
            let number = rustix::fs::makedev(major, minor);
            rustix::fs::mknodat(dev, name, FileType::CharacterDevice, mode, number)?;
            // mknod applies the umask.
            rustix::fs::chmodat(dev, name, mode, AtFlags::empty())
        }
        Privilege::Unprivileged => {
            let host = rustix::mount::open_tree(
                CWD,
                format!("/dev/{name}"),
                OpenTreeFlags::OPEN_TREE_CLONE | OpenTreeFlags::OPEN_TREE_CLOEXEC,
            )?;
            rustix::fs::mknodat(dev, name, FileType::RegularFile, mode, 0)?;
            attach(host.as_fd(), open_inside(dev, name)?.as_fd())
        }
    }
}

/// Copy of the mount that contains `path`, showing only `path`.
fn clone_mount(directory: BorrowedFd<'_>, path: &CStr) -> rustix::io::Result<OwnedFd> {
    let mut flags = OpenTreeFlags::OPEN_TREE_CLONE | OpenTreeFlags::OPEN_TREE_CLOEXEC;
    if path.is_empty() {
        flags |= OpenTreeFlags::AT_EMPTY_PATH;
    }
    rustix::mount::open_tree(directory, path, flags)
}

/// `None` if the kernel does not have this file.
fn open_optional(root: BorrowedFd<'_>, path: &str) -> Result<Option<OwnedFd>> {
    match open_inside(root, path) {
        Err(Errno::NOENT) => Ok(None),
        target => target.map(Some).step(|| format!("open /{path}")),
    }
}

fn make_read_only(root: BorrowedFd<'_>, path: &str) -> Result<()> {
    let Some(target) = open_optional(root, path)? else {
        return Ok(());
    };
    let remount = || -> std::io::Result<()> {
        let copy = clone_mount(target.as_fd(), c"")?;
        sys::set_read_only(copy.as_fd())?;
        Ok(attach(copy.as_fd(), target.as_fd())?)
    };
    remount().step(|| format!("make /{path} read-only"))
}

fn hide(root: BorrowedFd<'_>, path: &str) -> Result<()> {
    let Some(target) = open_optional(root, path)? else {
        return Ok(());
    };
    let cover = || {
        let stat = rustix::fs::fstat(&target)?;
        let mount = if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
            new_mount(
                "tmpfs",
                &[("size", "4k")],
                DEFAULT_ATTRIBUTES | MountAttrFlags::MOUNT_ATTR_RDONLY,
            )?
        } else {
            clone_mount(open_inside(root, "dev")?.as_fd(), c"null")?
        };
        attach(mount.as_fd(), target.as_fd())
    };
    cover().step(|| format!("hide /{path}"))
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use super::*;

    /// The kernel cannot follow `..` safely while anything on the system is
    /// renamed, and then reports EAGAIN.
    #[test]
    fn renames_elsewhere_do_not_disturb_the_lookup() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("root");
        fs::create_dir_all(root.join("target/inner")).unwrap();
        std::os::unix::fs::symlink("/../a/../../target", root.join("link")).unwrap();
        fs::create_dir(root.join("a")).unwrap();
        let root = File::open(root).unwrap();

        let done = AtomicBool::new(false);
        let failures: Vec<Errno> = thread::scope(|scope| {
            scope.spawn(|| {
                let (one, two) = (base.path().join("one"), base.path().join("two"));
                fs::create_dir(&one).unwrap();
                while !done.load(Ordering::Relaxed) {
                    fs::rename(&one, &two).unwrap();
                    fs::rename(&two, &one).unwrap();
                }
            });
            let failures = (0..50_000)
                .filter_map(|_| open_inside(root.as_fd(), "link/inner").err())
                .collect();
            done.store(true, Ordering::Relaxed);
            failures
        });
        assert!(
            failures.is_empty(),
            "{} times, first {:?}",
            failures.len(),
            failures[0]
        );
    }
}
