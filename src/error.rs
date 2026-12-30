use thiserror::Error as ThisError;

use crate::reference::{Reference, ReferenceError};
use crate::registry::RegistryError;
use crate::runtime::{HostError, RuntimeError};
use crate::store::StoreError;

/// Any failure a command can report to the user.
#[derive(Debug, ThisError)]
pub enum Error {
    /// The command needs root and the caller is not root.
    #[error("this command must be run as root (try again with sudo)")]
    NotRoot,
    /// An image name could not be parsed.
    #[error("invalid image name {input:?}: {source}")]
    InvalidReference {
        input: String,
        source: ReferenceError,
    },
    /// Fetching an image from its registry failed.
    #[error("cannot pull {reference}: {source}")]
    Pull {
        reference: Reference,
        source: Box<PullError>,
    },
    /// No image has this name or ID.
    #[error("no such image: {0}")]
    ImageNotFound(String),
    /// More than one image or container ID starts with the given text.
    #[error("{0} matches more than one ID, use more characters")]
    AmbiguousId(String),
    /// The image cannot be removed because of these containers.
    #[error("cannot remove image {image}: used by container {containers}")]
    ImageInUse { image: String, containers: String },
    /// Removing an image by ID would remove more than one name.
    #[error("cannot remove image {image}: it has several names, remove them one by one: {names}")]
    ImageHasSeveralNames { image: String, names: String },
    /// No container has this name or ID.
    #[error("no such container: {0}")]
    ContainerNotFound(String),
    /// The container cannot be removed while it is running.
    #[error("cannot remove container {0}: it is running, stop it first or use -f")]
    ContainerRunning(String),
    /// The supervisor of the container did not react.
    #[error("container {0} was killed, but the rocker process that started it does not end")]
    ContainerNotStopped(String),
    /// The container name has characters that are not allowed.
    #[error(
        "invalid container name {0:?}: use at least two letters, digits, '_', '.' or '-', \
         starting with a letter or digit"
    )]
    InvalidContainerName(String),
    /// Another container has this name.
    #[error("the container name {0:?} is already in use")]
    ContainerNameTaken(String),
    /// A value of `-e` has no name.
    #[error("invalid environment variable {0:?}: expected NAME=VALUE or NAME")]
    InvalidEnvironment(String),
    /// Neither the image nor the user says what to run.
    #[error("no command to run: the image has none, so add one after the image name")]
    NoCommand,
    /// A container could not be started or watched.
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    /// The local data could not be read or changed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Why a pull failed.
#[derive(Debug, ThisError)]
pub enum PullError {
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<HostError> for Error {
    fn from(error: HostError) -> Self {
        Self::Runtime(error.into())
    }
}
