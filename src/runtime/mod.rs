//! Runs containers. It gets paths and settings from the caller and does not know
//! where images come from or how containers are recorded.

mod cgroup;
mod channel;
mod files;
mod init;
mod mode;
mod network;
mod preflight;
mod rootfs;
mod supervisor;
mod terminal;
mod user;

use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use cgroup::{kill_container, remove_cgroup};
pub use channel::StartFailure;
pub use files::{CopyEntry, CopySource, CopyTask, EntryKind, FileTask};
pub use init::main as init_main;
pub use mode::ModeChange;
pub use preflight::{Host, HostError};
pub use rootfs::MOUNTPOINTS;
pub use supervisor::{Prepared, Running, StopPolicy, Supervisor, check_terminal};

use crate::Privilege;

/// Name of the internal command that runs [`init_main`].
pub const INIT_COMMAND: &str = "__init";

/// Everything init needs to know.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InitSpec {
    pub privilege: Privilege,
    pub hostname: String,
    /// Content of the image layers, from top to bottom.
    pub layers: Vec<PathBuf>,
    /// Writable layer.
    pub upper: PathBuf,
    /// Scratch directory of overlayfs, on the same file system as `upper`.
    pub work: PathBuf,
    /// Empty directory to mount the root file system on.
    pub rootfs: PathBuf,
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub working_dir: String,
    /// `user`, `uid`, `user:group` or `uid:gid`; empty for root.
    pub user: String,
    /// Pass on stdin. Otherwise the container reads from `/dev/null`.
    pub stdin: bool,
    /// Give the container its own terminal instead of pipes.
    pub tty: bool,
    /// Change files instead of running a command. Everything that concerns the
    /// command is ignored then.
    pub files: Option<FileTask>,
}

/// Why a container could not be run.
#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error(transparent)]
    Host(#[from] HostError),
    #[error("the standard input is not a terminal, so -i and -t cannot be combined")]
    NoTerminal,
    #[error("{message}")]
    Start { kind: StartFailure, message: String },
    #[error("{action}: {source}")]
    Io {
        action: String,
        #[source]
        source: io::Error,
    },
}

/// Adds what was being done to an I/O error.
trait Context<T> {
    fn context(self, action: impl Into<String>) -> Result<T, RuntimeError>;
}

impl<T, E: Into<io::Error>> Context<T> for Result<T, E> {
    fn context(self, action: impl Into<String>) -> Result<T, RuntimeError> {
        self.map_err(|source| RuntimeError::Io {
            action: action.into(),
            source: source.into(),
        })
    }
}
