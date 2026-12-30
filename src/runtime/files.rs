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
            FileTask::CreateDirectory { path, .. } => self.create_directories(Path::new(path)),
            FileTask::Copy(copy) => self.copy(copy),
        }
    }

    fn copy(&self, task: &CopyTask) -> Result<()> {
        let destination = Path::new(&task.destination);
        // Set at the end, because adding files changes the time of a directory.
        let mut directory_times = Vec::new();
        for source in &task.sources {
            let target = if source.is_directory {
                self.create_directories(destination)?;
                destination.to_owned()
            } else if task.into_directory || destination.is_dir() {
                self.create_directories(destination)?;
                destination.join(&source.name)
            } else {
                if let Some(parent) = destination.parent() {
                    self.create_directories(parent)?;
                }
                destination.to_owned()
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
    fn create_directories(&self, path: &Path) -> Result<()> {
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
