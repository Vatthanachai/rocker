use thiserror::Error as ThisError;

use crate::reference::{Reference, ReferenceError};
use crate::registry::RegistryError;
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
