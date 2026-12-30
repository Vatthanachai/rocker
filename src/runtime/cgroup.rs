//! One cgroup per container, used to find and kill all of its processes.

use std::fs::{self, File};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use super::{Context, RuntimeError};

const PARENT: &str = "/sys/fs/cgroup/rocker";
/// Processes that hang in the kernel cannot be killed. Do not wait forever.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(10);

/// Removes the cgroup when dropped, together with everything that runs in it.
#[derive(Debug)]
pub(super) struct Cgroup {
    path: PathBuf,
    directory: File,
    removed: bool,
}

impl Cgroup {
    pub(super) fn create(id: &str) -> Result<Self, RuntimeError> {
        let path = Path::new(PARENT).join(id);
        let create = || {
            fs::create_dir_all(PARENT)?;
            fs::create_dir(&path)?;
            File::open(&path).inspect_err(|_| {
                // Not used yet, so this cannot fail in a way that matters.
                let _ = fs::remove_dir(&path);
            })
        };
        let directory = create().context(format!("create cgroup {}", path.display()))?;
        Ok(Self {
            path,
            directory,
            removed: false,
        })
    }

    pub(super) fn kill(&self) -> Result<(), RuntimeError> {
        kill(&self.path)
    }

    pub(super) fn remove(&mut self) -> Result<(), RuntimeError> {
        self.removed = true;
        remove(&self.path)
    }
}

impl AsFd for Cgroup {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.directory.as_fd()
    }
}

impl Drop for Cgroup {
    fn drop(&mut self) {
        if !self.removed {
            // Whoever started this is already dealing with another error. The
            // next command finds what is left.
            let _ = remove(&self.path);
        }
    }
}

/// Kills everything that runs in a container.
///
/// # Errors
///
/// Fails if the kernel refuses. A container that is not running is not an error.
pub fn kill_container(id: &str) -> Result<(), RuntimeError> {
    kill(&Path::new(PARENT).join(id))
}

/// Kills what is left of a container without a supervisor and removes its cgroup.
///
/// # Errors
///
/// Fails if the cgroup cannot be removed. It is not an error if there is none.
pub fn remove_cgroup(id: &str) -> Result<(), RuntimeError> {
    remove(&Path::new(PARENT).join(id))
}

fn kill(path: &Path) -> Result<(), RuntimeError> {
    match fs::write(path.join("cgroup.kill"), "1") {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).context(format!("kill cgroup {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Kills and removes a cgroup. It is fine if there is none.
fn remove(path: &Path) -> Result<(), RuntimeError> {
    kill(path)?;
    let deadline = Instant::now() + REMOVE_TIMEOUT;
    loop {
        match fs::remove_dir(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            // Killed processes need a moment to disappear.
            Err(error)
                if error.kind() == io::ErrorKind::ResourceBusy && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => {
                return Err(error).context(format!("remove cgroup {}", path.display()));
            }
        }
    }
}
