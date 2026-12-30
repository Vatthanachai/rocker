use std::io;
use std::path::PathBuf;

use thiserror::Error as ThisError;

use crate::context::ContextError;
use crate::dockerfile::Problem;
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
    /// Neither a container nor an image has this name or ID.
    #[error("no such container or image: {0}")]
    NothingFound(String),
    /// A name for an image that will be built says which content it has.
    #[error("cannot name an image {0:?}: use a tag, not a digest")]
    TagWithDigest(String),
    /// A value of `--build-arg` has no name.
    #[error("invalid build argument {0:?}: expected NAME=VALUE or NAME")]
    InvalidBuildArgument(String),
    #[error("cannot read the Dockerfile {path:?}: {source}")]
    DockerfileUnreadable { path: PathBuf, source: io::Error },
    /// The Dockerfile is wrong or uses something that is not supported.
    #[error("{}", list_problems(file, problems))]
    Dockerfile {
        file: String,
        problems: Vec<Problem>,
    },
    /// A step of a build failed.
    #[error("{file}:{line}: {instruction}: {source}")]
    BuildStep {
        file: String,
        line: usize,
        instruction: String,
        source: Box<Error>,
    },
    /// An instruction makes no sense with the values it got.
    #[error("{0}")]
    InvalidInstruction(String),
    #[error("the command failed with exit code {0}")]
    CommandFailed(u8),
    #[error("ONBUILD instructions of the base image {0} are not supported by rocker yet")]
    OnBuildUnsupported(String),
    #[error("cannot write the image config: {0}")]
    ImageConfig(io::Error),
    /// Somebody else has removed files of the store.
    #[error("{0} layers disappeared from the store during the build")]
    LayersMissing(usize),
    /// A signal with this number asked to stop.
    #[error("interrupted")]
    Interrupted(i32),
    /// Files could not be taken from the build context.
    #[error(transparent)]
    Context(#[from] ContextError),
    /// A container could not be started or watched.
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    /// The local data could not be read or changed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

fn list_problems(file: &str, problems: &[Problem]) -> String {
    let lines: Vec<String> = problems
        .iter()
        .map(|problem| format!("{file}:{}: {}", problem.line, problem.message))
        .collect();
    lines.join("\n")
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
