//! Changes files of an image during a build, in place of a command.
//!
//! Runs as init of its own container, so that a symlink of the image cannot lead
//! to the host. The build context is only reached through a descriptor that was
//! opened before the host became invisible, and without following any symlink.

use std::fs::{self, File};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{
    AtFlags, CWD, Gid, Mode, OFlags, ResolveFlags, Timespec, Timestamps, Uid, chownat, fchmod,
    futimens, openat2, readlinkat, statat, symlinkat, utimensat,
};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

use super::mode::ModeChange;
use crate::Privilege;

/// As many symlinks as the kernel follows.
const MAX_SYMLINKS: usize = 40;

/// What to do instead of running a command.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum FileTask {
    /// Creates a directory and its parents.
    CreateDirectory {
        path: String,
        /// Owner of what is created.
        owner: String,
    },
    Copy(CopyTask),
}

/// Copies from the host into the image.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopyTask {
    /// Directory on the host that `sources` are relative to.
    pub context: PathBuf,
    pub sources: Vec<CopySource>,
    /// Absolute path in the image.
    pub destination: String,
    /// Files go into the destination even if it does not exist yet.
    pub into_directory: bool,
    /// `user`, `uid`, `user:group` or `uid:gid`; empty for root.
    pub owner: String,
    pub mode: Option<ModeChange>,
}

/// A file, symlink or directory to copy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopySource {
    /// Name it gets in a directory.
    pub name: String,
    /// Path in the context, without any symlink. Empty for the context itself.
    pub path: String,
    /// Copy the content of the directory, not the directory.
    pub is_directory: bool,
    /// Everything to copy, parents first.
    pub entries: Vec<CopyEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyEntry {
    /// Relative to the source. Empty for the source itself.
    pub path: String,
    pub kind: EntryKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
}

impl FileTask {
    /// Owner of new files, in the form that [`super::user::resolve`] reads.
    pub(super) fn owner(&self) -> &str {
        match self {
            Self::CreateDirectory { owner, .. } => owner,
            Self::Copy(copy) => &copy.owner,
        }
    }
}

/// What went wrong, and with which file.
pub(super) struct FileError {
    pub action: String,
    pub source: io::Error,
}

type Result<T> = std::result::Result<T, FileError>;

trait Context<T> {
    fn context(self, action: &str, path: &Path) -> Result<T>;
}

impl<T, E: Into<io::Error>> Context<T> for std::result::Result<T, E> {
    fn context(self, action: &str, path: &Path) -> Result<T> {
        self.map_err(|error| FileError {
            action: format!("{action} {}", path.display()),
            source: error.into(),
        })
    }
}

/// Performs a task inside the image.
pub(super) struct Worker {
    pub uid: u32,
    pub gid: u32,
    pub privilege: Privilege,
    /// The build context, if the task needs it.
    pub context: Option<OwnedFd>,
}

impl Worker {
    pub(super) fn perform(&self, task: &FileTask) -> Result<()> {
        match task {
            FileTask::CreateDirectory { path, .. } => {
                let path = follow(Path::new(path)).context("find", Path::new(path))?;
                self.create_directories(&path, None)
            }
            FileTask::Copy(copy) => self.copy(copy),
        }
    }

    fn copy(&self, task: &CopyTask) -> Result<()> {
        let mode = task.mode.as_ref().and_then(ModeChange::of_new_directory);
        // Set at the end, because adding files changes the time of a directory.
        let mut directory_times = Vec::new();
        for source in &task.sources {
            let named = Path::new(&task.destination);
            // Files that end up below it replace symlinks instead.
            let destination = follow(named).context("find", named)?;
            let target = if source.is_directory {
                self.create_directories(&destination, mode)?;
                destination
            } else if task.into_directory || destination.is_dir() {
                self.create_directories(&destination, mode)?;
                destination.join(&source.name)
            } else {
                if let Some(parent) = destination.parent() {
                    self.create_directories(parent, mode)?;
                }
                destination
            };
            for entry in &source.entries {
                let from = join(&source.path, &entry.path);
                let to = join(&target, &entry.path);
                match entry.kind {
                    EntryKind::Directory => {
                        if let Some(times) = self.copy_directory(&from, &to, task)? {
                            directory_times.push((to, times));
                        }
                    }
                    EntryKind::File => self.copy_file(&from, &to, task)?,
                    EntryKind::Symlink => self.copy_symlink(&from, &to)?,
                }
            }
        }
        for (path, times) in directory_times {
            utimensat(CWD, &path, &times, AtFlags::empty()).context("change", &path)?;
        }
        Ok(())
    }

    /// Creates missing directories. Existing ones stay as they are.
    fn create_directories(&self, path: &Path, mode: Option<u32>) -> Result<()> {
        let mut current = PathBuf::from("/");
        for part in path.components() {
            let Component::Normal(part) = part else {
                continue;
            };
            current.push(part);
            // Follows symlinks, which cannot leave the image.
            if current.is_dir() {
                continue;
            }
            fs::create_dir(&current).context("create", &current)?;
            self.own(&current)?;
            if let Some(mode) = mode {
                let mode = Mode::from_raw_mode(mode);
                rustix::fs::chmod(&current, mode).context("change", &current)?;
            }
        }
        Ok(())
    }

    /// Returns the times to set later if the directory is new.
    fn copy_directory(
        &self,
        from: &Path,
        to: &Path,
        task: &CopyTask,
    ) -> Result<Option<Timestamps>> {
        if to.is_dir() {
            return Ok(None);
        }
        let source = self.open(from, OFlags::DIRECTORY).context("read", from)?;
        let meta = File::from(source).metadata().context("read", from)?;
        fs::create_dir(to).context("create", to)?;
        self.own(to)?;
        let mode = new_mode(task, meta.mode(), true);
        rustix::fs::chmod(to, Mode::from_raw_mode(mode)).context("change", to)?;
        Ok(Some(times(&meta)))
    }

    fn copy_file(&self, from: &Path, to: &Path, task: &CopyTask) -> Result<()> {
        // Without NONBLOCK, opening a pipe that has replaced the file would hang.
        let source = self.open(from, OFlags::NONBLOCK).context("read", from)?;
        let mut source = File::from(source);
        let meta = source.metadata().context("read", from)?;
        if !meta.is_file() {
            // It was a file when the context was searched.
            return Err(io::Error::from(io::ErrorKind::InvalidInput)).context("read", from);
        }
        remove_existing(to)?;
        let mut target = File::create_new(to).context("create", to)?;
        io::copy(&mut source, &mut target).context("write", to)?;
        self.own(to)?;
        let mode = Mode::from_raw_mode(new_mode(task, meta.mode(), false));
        fchmod(&target, mode).context("change", to)?;
        futimens(&target, &times(&meta)).context("change", to)
    }

    fn copy_symlink(&self, from: &Path, to: &Path) -> Result<()> {
        let parent = from.parent().unwrap_or(Path::new(""));
        let name = from.file_name().unwrap_or_default();
        let parent = self
            .open(parent, OFlags::DIRECTORY)
            .context("read", parent)?;
        let link = readlinkat(&parent, name, Vec::new()).context("read", from)?;
        let stat = statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW).context("read", from)?;
        remove_existing(to)?;
        let link = PathBuf::from(std::ffi::OsString::from_vec(link.into_bytes()));
        symlinkat(&link, CWD, to).context("create", to)?;
        self.own(to)?;
        let modified = Timespec {
            tv_sec: stat.st_mtime,
            tv_nsec: stat.st_mtime_nsec.try_into().unwrap_or(0),
        };
        let times = Timestamps {
            last_access: modified,
            last_modification: modified,
        };
        utimensat(CWD, to, &times, AtFlags::SYMLINK_NOFOLLOW).context("change", to)
    }

    /// Opens something in the build context. Any symlink on the way is an error.
    fn open(&self, path: &Path, flags: OFlags) -> std::result::Result<OwnedFd, Errno> {
        let context = self.context.as_ref().ok_or(Errno::BADF)?;
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        loop {
            match openat2(
                context.as_fd(),
                path,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | flags,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
            ) {
                // Something on the system was renamed during the lookup.
                Err(Errno::AGAIN | Errno::INTR) => {}
                result => return result,
            }
        }
    }

    /// Changes the owner of a new file, before its mode is set.
    fn own(&self, path: &Path) -> Result<()> {
        // A user namespace made by an ordinary user has no other users.
        if self.privilege == Privilege::Unprivileged {
            return Ok(());
        }
        let (uid, gid) = (Uid::from_raw(self.uid), Gid::from_raw(self.gid));
        let flags = AtFlags::SYMLINK_NOFOLLOW;
        chownat(CWD, path, Some(uid), Some(gid), flags).context("change the owner of", path)
    }
}

/// Finds what an absolute path stands for, even if that does not exist. `..`
/// stops at the root, as it does in the kernel.
fn follow(path: &Path) -> io::Result<PathBuf> {
    let mut remaining: Vec<PathBuf> = vec![path.to_owned()];
    let mut current = PathBuf::from("/");
    let mut symlinks = 0;
    while let Some(path) = remaining.pop() {
        let mut components = path.components();
        let Some(component) = components.next() else {
            continue;
        };
        remaining.push(components.as_path().to_owned());
        match component {
            Component::RootDir => current = PathBuf::from("/"),
            Component::ParentDir => {
                current.pop();
            }
            Component::Normal(name) => match fs::read_link(current.join(name)) {
                Ok(link) => {
                    symlinks += 1;
                    if symlinks > MAX_SYMLINKS {
                        return Err(Errno::LOOP.into());
                    }
                    remaining.push(link);
                }
                // Missing, or not a symlink. Anything else shows when the path
                // is used.
                Err(_) => current.push(name),
            },
            Component::CurDir | Component::Prefix(_) => {}
        }
    }
    Ok(current)
}

/// Unlike [`Path::join`], an empty path adds no slash.
fn join(parent: impl AsRef<Path>, path: &str) -> PathBuf {
    let parent = parent.as_ref();
    if path.is_empty() {
        parent.to_owned()
    } else {
        parent.join(path)
    }
}

fn new_mode(task: &CopyTask, mode: u32, is_directory: bool) -> u32 {
    match &task.mode {
        Some(change) => change.apply(mode, is_directory),
        None => mode & 0o7777,
    }
}

fn times(meta: &fs::Metadata) -> Timestamps {
    let modified = Timespec {
        tv_sec: meta.mtime(),
        tv_nsec: meta.mtime_nsec(),
    };
    Timestamps {
        last_access: modified,
        last_modification: modified,
    }
}

/// Makes room for a new file. Fails if there is a directory.
fn remove_existing(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).context("replace", path)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    /// A worker whose context is a directory next to a secret.
    fn worker() -> (tempfile::TempDir, Worker) {
        let base = tempfile::tempdir().unwrap();
        fs::write(base.path().join("secret"), "secret").unwrap();
        let context = base.path().join("context");
        fs::create_dir_all(context.join("d")).unwrap();
        fs::write(context.join("d/file"), "content").unwrap();
        let worker = Worker {
            uid: 0,
            gid: 0,
            privilege: Privilege::Unprivileged,
            context: Some(File::open(&context).unwrap().into()),
        };
        (base, worker)
    }

    /// What was a file when the context was searched can be anything now.
    #[test]
    fn nothing_leads_out_of_the_context() {
        let (base, worker) = worker();
        let context = base.path().join("context");
        symlink("../secret", context.join("link")).unwrap();
        symlink(base.path().join("secret"), context.join("absolute")).unwrap();
        symlink("d", context.join("inside")).unwrap();
        symlink("..", context.join("up")).unwrap();
        for path in [
            "link",
            "absolute",
            "inside/file",
            "up/secret",
            "../secret",
            "d/../../secret",
            "/etc/passwd",
        ] {
            let result = worker.open(Path::new(path), OFlags::empty());
            assert!(result.is_err(), "{path}");
        }
        assert!(worker.open(Path::new("d/file"), OFlags::empty()).is_ok());

        let task = CopyTask {
            context: PathBuf::new(),
            sources: Vec::new(),
            destination: String::new(),
            into_directory: false,
            owner: String::new(),
            mode: None,
        };
        let target = base.path().join("target");
        let copied = worker.copy_file(Path::new("link"), &target, &task);
        assert!(copied.is_err());
        assert!(!target.exists());
        // Neither does it hang when a pipe is in place of the file.
        rustix::fs::mknodat(
            CWD,
            context.join("pipe"),
            rustix::fs::FileType::Fifo,
            Mode::RUSR,
            0,
        )
        .unwrap();
        let copied = worker.copy_file(Path::new("pipe"), &target, &task);
        assert!(copied.is_err());
    }

    #[test]
    fn symlinks_are_followed_from_the_root() {
        let base = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(base.path()).unwrap();
        let path = |name: &str| base.join(name);
        fs::create_dir(path("d")).unwrap();
        symlink(path("missing/file"), path("absolute")).unwrap();
        symlink("d/../d/./new", path("relative")).unwrap();
        symlink("absolute", path("twice")).unwrap();
        symlink("d", path("directory")).unwrap();
        let up = "../".repeat(50);
        symlink(format!("{up}top"), path("up")).unwrap();
        symlink("loop", path("loop")).unwrap();
        for (name, expected) in [
            ("plain", path("plain")),
            ("absolute", path("missing/file")),
            ("relative", path("d/new")),
            ("twice", path("missing/file")),
            ("directory/x/y", path("d/x/y")),
            ("up/x", PathBuf::from("/top/x")),
        ] {
            assert_eq!(follow(&path(name)).unwrap(), expected, "{name}");
        }
        let error = follow(&path("loop")).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(Errno::LOOP.raw_os_error()));
        assert_eq!(follow(Path::new("/")).unwrap(), Path::new("/"));
    }

    /// The kernel gives up a lookup when anything is renamed at the same time.
    #[test]
    fn renames_elsewhere_do_not_disturb() {
        let (base, worker) = worker();
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            for index in 0..2 {
                let names = ["a", "b"].map(|name| base.path().join(format!("{name}{index}")));
                let done = &done;
                scope.spawn(move || {
                    fs::create_dir(&names[0]).unwrap();
                    while !done.load(Ordering::Relaxed) {
                        fs::rename(&names[0], &names[1]).unwrap();
                        fs::rename(&names[1], &names[0]).unwrap();
                    }
                });
            }
            let failed = (0..20_000)
                .filter_map(|_| worker.open(Path::new("d/../d/file"), OFlags::empty()).err())
                .next();
            done.store(true, Ordering::Relaxed);
            assert_eq!(failed, None);
        });
    }
}
