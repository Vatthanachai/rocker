//! Containers on disk. How they run is not known here.

use std::fmt;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{Gid, Uid};
use serde::{Deserialize, Serialize};

use super::files::{
    Context, create_dir, open_lock, read_json, replace, to_json, try_lock, write_new,
};
use super::{LOCK_FILE, StoreError, StoreLock, Trash};
use crate::digest::Digest;

const CONFIG_FILE: &str = "config.json";
const STATE_FILE: &str = "state.json";

/// Everything needed to run the container, fixed when it is created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerConfig {
    /// 64 lowercase hex characters.
    pub id: String,
    pub name: String,
    pub image_id: Digest,
    /// The image as the user named it.
    pub image: String,
    /// Layers from bottom to top.
    pub diff_ids: Vec<Digest>,
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub working_dir: String,
    /// User as in the Dockerfile instruction, empty for root.
    pub user: String,
    pub hostname: String,
    pub tty: bool,
    pub stdin: bool,
    pub auto_remove: bool,
    pub created_at: jiff::Timestamp,
}

impl ContainerConfig {
    /// The part of the ID shown to users.
    pub fn short_id(&self) -> &str {
        &self.id[..self.id.len().min(12)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Never ran, or could not be started.
    Created,
    Running,
    Exited,
}

/// What changes while a container exists. Written by its supervisor, or by a
/// command that found the supervisor gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerState {
    pub status: Status,
    #[serde(default)]
    pub started_at: Option<jiff::Timestamp>,
    #[serde(default)]
    pub finished_at: Option<jiff::Timestamp>,
    #[serde(default)]
    pub exit_code: Option<u8>,
}

impl ContainerState {
    pub fn created() -> Self {
        Self {
            status: Status::Created,
            started_at: None,
            finished_at: None,
            exit_code: None,
        }
    }
}

/// A container as found in the store.
#[derive(Clone, Debug)]
pub struct Container {
    pub config: ContainerConfig,
    pub state: ContainerState,
}

/// A container whose files cannot be read. It can still be removed by ID.
#[derive(Debug)]
pub struct DamagedContainer {
    pub id: String,
    pub error: StoreError,
}

/// All containers of the store.
#[derive(Debug, Default)]
pub struct Containers {
    pub readable: Vec<Container>,
    pub damaged: Vec<DamagedContainer>,
}

/// Proof that no supervisor takes care of a container, or the container of the
/// supervisor itself. Others see it as taken care of while this exists.
#[derive(Debug)]
pub struct OwnedContainer {
    id: String,
    path: PathBuf,
    // Closing the file releases the lock.
    _lock: File,
}

impl OwnedContainer {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Writable layer.
    pub fn upper(&self) -> PathBuf {
        self.path.join("upper")
    }

    /// Scratch space of overlayfs.
    pub fn work(&self) -> PathBuf {
        self.path.join("work")
    }

    /// Where the container mounts its root file system. Always empty for
    /// everyone else.
    pub fn rootfs(&self) -> PathBuf {
        self.path.join("rootfs")
    }

    /// Replaces the state.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be written.
    pub fn write_state(&self, state: &ContainerState) -> Result<(), StoreError> {
        let path = self.path.join(STATE_FILE);
        replace(&path, &to_json(state, &path)?)
    }
}

/// Whether text can be the ID of a container directory.
fn is_id(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A new random container ID.
///
/// # Errors
///
/// Fails if the kernel provides no random numbers.
pub fn new_id() -> Result<String, StoreError> {
    let mut random = [0_u8; 32];
    super::random_bytes(&mut random)?;
    Ok(random.iter().fold(String::new(), |mut id, byte| {
        // Writing to a String cannot fail.
        let _ = fmt::Write::write_fmt(&mut id, format_args!("{byte:02x}"));
        id
    }))
}

impl StoreLock<'_> {
    fn containers_dir(&self) -> PathBuf {
        self.store.root.join(super::CONTAINERS_DIR)
    }

    /// Reads all containers, oldest first.
    ///
    /// # Errors
    ///
    /// Fails if the containers cannot be listed. A single damaged container is
    /// not an error.
    pub fn containers(&self) -> Result<Containers, StoreError> {
        let directory = self.containers_dir();
        let mut containers = Containers::default();
        for entry in fs::read_dir(&directory).context("read", &directory)? {
            let entry = entry.context("read", &directory)?;
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            match read_container(&entry.path(), &id) {
                Ok(container) => containers.readable.push(container),
                Err(error) => containers.damaged.push(DamagedContainer { id, error }),
            }
        }
        containers
            .readable
            .sort_by_key(|container| container.config.created_at);
        Ok(containers)
    }

    /// Reads one container.
    ///
    /// # Errors
    ///
    /// Fails if the container does not exist or is damaged.
    pub fn container(&self, id: &str) -> Result<Container, StoreError> {
        read_container(&self.containers_dir().join(id), id)
    }

    /// Creates a container. The caller has checked that the name is free and
    /// that the image exists, using this same lock.
    ///
    /// # Errors
    ///
    /// Fails if the files cannot be written. Nothing is left behind then.
    pub fn create_container(&self, config: &ContainerConfig) -> Result<OwnedContainer, StoreError> {
        let staging = self.staging()?;
        let source = staging.path.join("container");
        create_dir(&source)?;
        let config_path = source.join(CONFIG_FILE);
        write_new(&config_path, &to_json(config, &config_path)?)?;
        let state_path = source.join(STATE_FILE);
        write_new(
            &state_path,
            &to_json(&ContainerState::created(), &state_path)?,
        )?;
        for name in ["upper", "work", "rootfs"] {
            create_dir(&source.join(name))?;
        }
        // On a merged directory overlayfs shows the attributes of the upper one,
        // so the writable layer has to repeat those of the topmost image layer.
        let upper = source.join("upper");
        let (mode, owner) = match config.diff_ids.last() {
            Some(top) => {
                let path = self.store.layer_diff(top);
                let meta = fs::metadata(&path).context("inspect", &path)?;
                (meta.mode() & 0o7777, Some((meta.uid(), meta.gid())))
            }
            None => (0o755, None),
        };
        if let Some((uid, gid)) = owner {
            let (uid, gid) = (Uid::from_raw(uid), Gid::from_raw(gid));
            rustix::fs::chown(&upper, Some(uid), Some(gid)).context("prepare", &upper)?;
        }
        fs::set_permissions(&upper, Permissions::from_mode(mode)).context("prepare", &upper)?;

        // Locked before anyone can see it, so that it never looks abandoned.
        let lock_path = source.join(LOCK_FILE);
        let lock = open_lock(&lock_path)?;
        lock.lock().context("lock", &lock_path)?;
        let target = self.containers_dir().join(&config.id);
        fs::rename(&source, &target).context("create", &target)?;
        super::files::sync_dir(&self.containers_dir())?;
        Ok(OwnedContainer {
            id: config.id.clone(),
            path: target,
            _lock: lock,
        })
    }

    /// Takes over a container that has no supervisor. Returns `None` if it has
    /// one.
    ///
    /// # Errors
    ///
    /// Fails if the container does not exist or cannot be locked.
    pub fn own_container(&self, id: &str) -> Result<Option<OwnedContainer>, StoreError> {
        let path = self.containers_dir().join(id);
        let lock_path = path.join(LOCK_FILE);
        let lock = open_lock(&lock_path)?;
        Ok(try_lock(&lock, &lock_path)?.then(|| OwnedContainer {
            id: id.to_owned(),
            path,
            _lock: lock,
        }))
    }

    /// Whether the container still exists.
    pub fn has_container(&self, id: &str) -> bool {
        self.containers_dir().join(id).exists()
    }

    /// Removes a container. Its files are deleted when the result is dropped,
    /// which should happen after the store is unlocked.
    ///
    /// # Errors
    ///
    /// Fails if the container cannot be moved away.
    pub fn remove_container(&self, container: OwnedContainer) -> Result<Trash, StoreError> {
        let trash = self.trash()?;
        trash.take(&container.path)?;
        Ok(trash)
    }
}

fn read_container(path: &Path, id: &str) -> Result<Container, StoreError> {
    let damaged = |reason: &str| StoreError::DamagedContainer {
        id: id.to_owned(),
        reason: reason.to_owned(),
    };
    if !is_id(id) {
        return Err(damaged("the directory name is not a container ID"));
    }
    let config: ContainerConfig =
        read_json(&path.join(CONFIG_FILE))?.ok_or_else(|| damaged("config.json is missing"))?;
    if config.id != id {
        return Err(damaged("config.json belongs to another container"));
    }
    let state =
        read_json(&path.join(STATE_FILE))?.ok_or_else(|| damaged("state.json is missing"))?;
    Ok(Container { config, state })
}
