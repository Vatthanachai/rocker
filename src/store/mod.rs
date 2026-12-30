//! Images and layers on disk. The layout is described in
//! `docs/design/rocker-m1.md` and `docs/design/rocker-m2a.md`.
//!
//! Slow work happens in a [`Staging`] directory without any lock. Its result
//! becomes visible through renames while the [`StoreLock`] is held.

mod build;
mod compression;
mod container;
mod files;
mod pack;
mod unpack;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Permissions};
use std::io::{self, BufReader};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::Privilege;
use crate::digest::{Digest, HashingReader};
use crate::image::ImageConfig;
use crate::reference::Reference;
use files::{
    Context, create_dir, open_lock, read_json, replace, sync_dir, to_json, try_lock, write_new,
};

pub use build::{Build, Step};
pub use compression::decompress;
pub use container::{
    Container, ContainerConfig, ContainerState, Containers, DamagedContainer, OwnedContainer,
    Status, new_id,
};
pub use pack::pack;
pub use unpack::{UnpackError, unpack};

/// Version of the on-disk layout.
const FORMAT: &str = "1";
const FORMAT_FILE: &str = "format";
const LOCK_FILE: &str = "lock";
const REFS_FILE: &str = "refs.json";
const META_FILE: &str = "meta.json";
const DIFF_DIR: &str = "diff";
const IMAGES_DIR: &str = "images";
const LAYERS_DIR: &str = "layers";
const TMP_DIR: &str = "tmp";
const CONTAINERS_DIR: &str = "containers";

/// File system type of Windows drives in WSL2.
const V9FS_MAGIC: u64 = 0x0102_1997;

/// Why the store could not be used.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("cannot {action} {path:?}: {source}")]
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    #[error("{path:?} is damaged: {source}")]
    Corrupt {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error(
        "{path:?} is on a Windows drive, which cannot hold images; use a path inside the Linux distribution"
    )]
    UnsupportedFileSystem { path: PathBuf },
    #[error("{path:?} is not empty and was not created by rocker")]
    ForeignDirectory { path: PathBuf },
    #[error("{path:?} uses data format {found:?}, but this version of rocker needs {FORMAT:?}")]
    UnsupportedFormat { path: PathBuf, found: String },
    #[error("layer content does not match its digest: expected {expected}, got {actual}")]
    LayerMismatch { expected: Digest, actual: Digest },
    #[error("container {id} is damaged: {reason}")]
    DamagedContainer { id: String, reason: String },
    #[error("layer {diff_id}: {source}")]
    Unpack {
        diff_id: Digest,
        source: UnpackError,
    },
    #[error(
        "{:?} cannot be part of an image, because names starting with \".wh.\" mark deleted files",
        String::from_utf8_lossy(path)
    )]
    ReservedName { path: Vec<u8> },
}

/// All images and layers of this machine.
#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    privilege: Privilege,
}

/// Exclusive access to the index of the store. Held only for short changes.
#[derive(Debug)]
pub struct StoreLock<'a> {
    store: &'a Store,
    // Closing the file releases the lock.
    _file: File,
}

/// Stored facts about an image, besides its original manifest and config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageMeta {
    /// Digest of the manifest or index the image was pulled by. Images built
    /// here have none before they are pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_digest: Option<Digest>,
    /// Uncompressed layer digests from bottom to top.
    pub diff_ids: Vec<Digest>,
    /// Total size of the unpacked layers in bytes.
    pub size: u64,
    /// When the image was pulled or built.
    pub pulled_at: jiff::Timestamp,
}

/// A stored image.
#[derive(Clone, Debug)]
pub struct Image {
    pub id: Digest,
    pub meta: ImageMeta,
    /// Empty if the name has moved to another image.
    pub names: Vec<Reference>,
}

/// An image that is ready to be added to the store.
#[derive(Debug)]
pub struct NewImage {
    pub id: Digest,
    /// Original manifest and the digest it was requested by, if it was pulled.
    pub manifest: Option<(Digest, Vec<u8>)>,
    pub config: Vec<u8>,
    pub diff_ids: Vec<Digest>,
}

#[derive(Debug, Serialize, Deserialize)]
struct LayerMeta {
    size: u64,
}

/// What happened when adding an image.
#[derive(Debug, PartialEq, Eq)]
pub enum Commit {
    Done,
    /// These layers are neither staged nor stored. Another process removed them
    /// in the meantime. Nothing was changed.
    MissingLayers(Vec<Digest>),
}

type Refs = BTreeMap<String, Digest>;

impl Store {
    /// Opens the store at `root`, creating it if it does not exist, and removes
    /// what interrupted commands left behind.
    ///
    /// # Errors
    ///
    /// Fails if `root` holds other data, has an unknown format, is on a file
    /// system that cannot hold images, or cannot be written.
    pub fn open(root: impl Into<PathBuf>, privilege: Privilege) -> Result<Self, StoreError> {
        let root = root.into();
        let store = Self { root, privilege };
        store.prepare_root()?;
        let lock = store.lock()?;
        lock.initialize()?;
        lock.remove_abandoned_staging()?;
        drop(lock);
        Ok(store)
    }

    /// Checks everything that can be checked before the first change.
    fn prepare_root(&self) -> Result<(), StoreError> {
        let root = &self.root;
        fs::create_dir_all(root).context("create", root)?;
        let file_system = rustix::fs::statfs(root).context("inspect", root)?;
        if u64::try_from(file_system.f_type) == Ok(V9FS_MAGIC) {
            return Err(StoreError::UnsupportedFileSystem { path: root.clone() });
        }
        if root.join(FORMAT_FILE).exists() {
            return Ok(());
        }
        // The format file is written last, so an interrupted first start leaves
        // only these names.
        let ours = [
            LOCK_FILE,
            IMAGES_DIR,
            LAYERS_DIR,
            CONTAINERS_DIR,
            TMP_DIR,
            "format.new",
        ];
        for entry in fs::read_dir(root).context("read", root)? {
            let name = entry.context("read", root)?.file_name();
            // Another process may be creating the store right now.
            if name != FORMAT_FILE && !ours.iter().any(|known| name == *known) {
                return Err(StoreError::ForeignDirectory { path: root.clone() });
            }
        }
        Ok(())
    }

    /// Waits for exclusive access to the store.
    ///
    /// # Errors
    ///
    /// Fails if the lock file cannot be opened.
    pub fn lock(&self) -> Result<StoreLock<'_>, StoreError> {
        let path = self.root.join(LOCK_FILE);
        let file = open_lock(&path)?;
        file.lock().context("lock", &path)?;
        Ok(StoreLock {
            store: self,
            _file: file,
        })
    }

    /// What this store may do on the host.
    pub fn privilege(&self) -> Privilege {
        self.privilege
    }

    /// Directory holding the unpacked content of a layer.
    pub fn layer_diff(&self, diff_id: &Digest) -> PathBuf {
        self.layer(diff_id).join(DIFF_DIR)
    }

    fn layer(&self, diff_id: &Digest) -> PathBuf {
        self.root.join(LAYERS_DIR).join(diff_id.hex())
    }

    fn image(&self, id: &Digest) -> PathBuf {
        self.root.join(IMAGES_DIR).join(id.hex())
    }

    fn tmp(&self) -> PathBuf {
        self.root.join(TMP_DIR)
    }
}

impl StoreLock<'_> {
    fn initialize(&self) -> Result<(), StoreError> {
        let root = &self.store.root;
        let path = root.join(FORMAT_FILE);
        match fs::read_to_string(&path) {
            Ok(found) if found.trim() == FORMAT => {}
            Ok(found) => {
                return Err(StoreError::UnsupportedFormat {
                    path: root.clone(),
                    found: found.trim().to_owned(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("read", &path),
        }
        for name in [IMAGES_DIR, LAYERS_DIR, CONTAINERS_DIR, TMP_DIR] {
            let directory = root.join(name);
            if !directory.exists() {
                create_dir(&directory)?;
            }
        }
        if !path.exists() {
            replace(&path, FORMAT.as_bytes())?;
        }
        // Layers contain set-user-ID programs other users must not reach.
        let mode = fs::metadata(root).context("inspect", root)?.permissions();
        if mode.mode() & 0o077 != 0 {
            fs::set_permissions(root, Permissions::from_mode(0o700)).context("protect", root)?;
        }
        Ok(())
    }

    /// Removes staging directories whose owner no longer runs.
    fn remove_abandoned_staging(&self) -> Result<(), StoreError> {
        let tmp = self.store.tmp();
        for entry in fs::read_dir(&tmp).context("read", &tmp)? {
            let path = entry.context("read", &tmp)?.path();
            let lock_path = path.join(LOCK_FILE);
            // Creating the directory and its lock happens under the store lock,
            // so a missing lock file means the owner is gone or cleaning up.
            let abandoned = match File::open(&lock_path) {
                Ok(lock) => try_lock(&lock, &lock_path)?,
                Err(_) => true,
            };
            if abandoned && self.store.privilege == Privilege::Root {
                // Its containers have ended together with it, so only the cgroup
                // can be left. If that is still busy, the next start tries again.
                if let Some(id) = build::container_id(&path)
                    && crate::runtime::remove_cgroup(&id).is_err()
                {
                    continue;
                }
            }
            if abandoned {
                // The owner may be removing it too. What remains is retried
                // when the store is opened next.
                let _ = fs::remove_dir_all(&path);
            }
        }
        Ok(())
    }

    /// Creates a private directory for work in progress.
    ///
    /// # Errors
    ///
    /// Fails if the directory cannot be created.
    pub fn staging(&self) -> Result<Staging, StoreError> {
        let mut random = [0_u8; 16];
        let tmp = self.store.tmp();
        random_bytes(&mut random)?;
        let name = format!("{:032x}", u128::from_ne_bytes(random));
        let path = tmp.join(name);
        create_dir(&path)?;
        // From here on the directory is removed when anything fails.
        let mut staging = Staging {
            path,
            privilege: self.store.privilege,
            lock: None,
        };
        let lock_path = staging.path.join(LOCK_FILE);
        let lock = open_lock(&lock_path)?;
        lock.lock().context("lock", &lock_path)?;
        staging.lock = Some(lock);
        create_dir(&staging.path.join(LAYERS_DIR))?;
        Ok(staging)
    }

    /// Whether the unpacked layer is in the store.
    pub fn has_layer(&self, diff_id: &Digest) -> bool {
        self.store.layer(diff_id).exists()
    }

    /// The image a name points at.
    ///
    /// # Errors
    ///
    /// Fails if the list of names cannot be read.
    pub fn resolve(&self, reference: &Reference) -> Result<Option<Digest>, StoreError> {
        Ok(self.refs()?.remove(&reference.to_string()))
    }

    /// Facts about an image, or `None` if it is not stored.
    ///
    /// # Errors
    ///
    /// Fails if the image cannot be read.
    pub fn image(&self, id: &Digest) -> Result<Option<ImageMeta>, StoreError> {
        read_json(&self.store.image(id).join(META_FILE))
    }

    /// Adds an image with its staged layers and points the names
    /// at it.
    ///
    /// The names are changed last. If anything fails before that, the image is
    /// not available under them.
    ///
    /// # Errors
    ///
    /// Fails if a file cannot be written.
    pub fn commit(
        &self,
        staging: &Staging,
        image: &NewImage,
        names: &[Reference],
    ) -> Result<Commit, StoreError> {
        let layers: BTreeSet<&Digest> = image.diff_ids.iter().collect();
        let missing: Vec<Digest> = layers
            .iter()
            .filter(|diff_id| !self.has_layer(diff_id) && !staging.has_layer(diff_id))
            .map(|&diff_id| diff_id.clone())
            .collect();
        if !missing.is_empty() {
            return Ok(Commit::MissingLayers(missing));
        }

        let mut added = false;
        for diff_id in layers {
            if !self.has_layer(diff_id) {
                let target = self.store.layer(diff_id);
                fs::rename(staging.layer(diff_id), &target).context("create", &target)?;
                added = true;
            }
        }
        if added {
            sync_dir(&self.store.root.join(LAYERS_DIR))?;
        }

        let target = self.store.image(&image.id);
        if !target.exists() {
            let mut size = 0_u64;
            for diff_id in &image.diff_ids {
                let path = self.store.layer(diff_id).join(META_FILE);
                let meta: Option<LayerMeta> = read_json(&path)?;
                size = size.saturating_add(meta.map_or(0, |meta| meta.size));
            }
            let source = staging.path.join("image");
            create_dir(&source)?;
            if let Some((_, manifest)) = &image.manifest {
                write_new(&source.join("manifest.json"), manifest)?;
            }
            write_new(&source.join("config.json"), &image.config)?;
            let meta = ImageMeta {
                manifest_digest: image.manifest.as_ref().map(|(digest, _)| digest.clone()),
                diff_ids: image.diff_ids.clone(),
                size,
                pulled_at: jiff::Timestamp::now(),
            };
            let meta_path = source.join(META_FILE);
            write_new(&meta_path, &to_json(&meta, &meta_path)?)?;
            sync_dir(&source)?;
            fs::rename(&source, &target).context("create", &target)?;
            sync_dir(&self.store.root.join(IMAGES_DIR))?;
        }

        let mut refs = self.refs()?;
        let mut changed = false;
        for name in names {
            let previous = refs.insert(name.to_string(), image.id.clone());
            changed |= previous.as_ref() != Some(&image.id);
        }
        if changed {
            self.write_refs(&refs)?;
        }
        Ok(Commit::Done)
    }

    /// All images with their names.
    ///
    /// # Errors
    ///
    /// Fails if an image cannot be read.
    pub fn images(&self) -> Result<Vec<Image>, StoreError> {
        let refs = self.refs()?;
        let directory = self.store.root.join(IMAGES_DIR);
        let mut images = Vec::new();
        for entry in fs::read_dir(&directory).context("read", &directory)? {
            let entry = entry.context("read", &directory)?;
            let id = entry.file_name().into_string().ok();
            let Some(id) = id.and_then(|hex| format!("sha256:{hex}").parse().ok()) else {
                continue;
            };
            let Some(meta) = self.image(&id)? else {
                continue;
            };
            let names = refs
                .iter()
                .filter(|(_, target)| **target == id)
                .filter_map(|(name, _)| name.parse().ok())
                .collect();
            images.push(Image { id, meta, names });
        }
        Ok(images)
    }

    /// Config of an image, or `None` if the image is not stored.
    ///
    /// # Errors
    ///
    /// Fails if the config cannot be read.
    pub fn image_config(&self, id: &Digest) -> Result<Option<ImageConfig>, StoreError> {
        read_json(&self.store.image(id).join("config.json"))
    }

    /// Removes a name. The image itself stays.
    ///
    /// # Errors
    ///
    /// Fails if the list of names cannot be written.
    pub fn untag(&self, reference: &Reference) -> Result<(), StoreError> {
        let mut refs = self.refs()?;
        if refs.remove(&reference.to_string()).is_some() {
            self.write_refs(&refs)?;
        }
        Ok(())
    }

    /// Removes an image, its names, and the layers nothing else uses. The caller
    /// has checked that no container uses the image.
    ///
    /// The files are deleted when the result is dropped, which should happen
    /// after the store is unlocked.
    ///
    /// # Errors
    ///
    /// Fails if another image or a container cannot be read, because its layers
    /// would then be unknown.
    pub fn remove_image(&self, id: &Digest) -> Result<Trash, StoreError> {
        let containers = self.containers()?;
        if let Some(damaged) = containers.damaged.into_iter().next() {
            return Err(damaged.error);
        }
        let mut used: BTreeSet<Digest> = containers
            .readable
            .into_iter()
            .flat_map(|container| container.config.diff_ids)
            .chain(self.layers_of_builds()?)
            .collect();
        for image in self.images()? {
            if image.id != *id {
                used.extend(image.meta.diff_ids);
            }
        }

        let trash = self.trash()?;
        let mut refs = self.refs()?;
        let names = refs.len();
        refs.retain(|_, target| target != id);
        if refs.len() != names {
            self.write_refs(&refs)?;
        }
        let image = self.store.image(id);
        if image.exists() {
            trash.take(&image)?;
        }
        let directory = self.store.root.join(LAYERS_DIR);
        for entry in fs::read_dir(&directory).context("read", &directory)? {
            let entry = entry.context("read", &directory)?;
            let name = entry.file_name();
            if !used.iter().any(|diff_id| name == diff_id.hex()) {
                trash.take(&entry.path())?;
            }
        }
        Ok(trash)
    }

    fn trash(&self) -> Result<Trash, StoreError> {
        Ok(Trash {
            staging: self.staging()?,
        })
    }

    fn write_refs(&self, refs: &Refs) -> Result<(), StoreError> {
        let path = self.store.root.join(REFS_FILE);
        replace(&path, &to_json(refs, &path)?)
    }

    fn refs(&self) -> Result<Refs, StoreError> {
        Ok(read_json(&self.store.root.join(REFS_FILE))?.unwrap_or_default())
    }
}

/// Things moved out of the store. Dropping it deletes them.
#[derive(Debug)]
#[must_use = "dropping it deletes the files, preferably without the store lock"]
pub struct Trash {
    staging: Staging,
}

impl Trash {
    fn take(&self, path: &Path) -> Result<(), StoreError> {
        // Images and layers are both named by a digest; the parent directory
        // keeps them apart.
        let parent = path.parent().and_then(Path::file_name).unwrap_or_default();
        let name = path.file_name().unwrap_or_default();
        let mut target_name = parent.to_owned();
        target_name.push("-");
        target_name.push(name);
        fs::rename(path, self.staging.path.join(target_name)).context("remove", path)
    }
}

pub(crate) fn random_bytes(buffer: &mut [u8]) -> Result<(), StoreError> {
    // Requests of up to 256 bytes are never cut short.
    rustix::rand::getrandom(buffer, rustix::rand::GetRandomFlags::empty())
        .context("read", Path::new("/dev/urandom"))?;
    Ok(())
}

/// Private directory for work in progress. It is locked while in use and
/// removed when dropped.
#[derive(Debug)]
pub struct Staging {
    path: PathBuf,
    privilege: Privilege,
    lock: Option<File>,
}

impl Staging {
    /// Creates an empty file for a downloaded blob.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be created.
    pub fn create_blob(&self) -> Result<File, StoreError> {
        let path = self.blob();
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .context("create", &path)
    }

    fn blob(&self) -> PathBuf {
        self.path.join("blob")
    }

    fn layer(&self, diff_id: &Digest) -> PathBuf {
        self.path.join(LAYERS_DIR).join(diff_id.hex())
    }

    /// Whether the layer was unpacked here.
    pub fn has_layer(&self, diff_id: &Digest) -> bool {
        self.layer(diff_id).exists()
    }

    /// Unpacks the blob written to [`Self::create_blob`] and removes it.
    ///
    /// # Errors
    ///
    /// Fails if the content is unsafe, corrupt, or not the layer `diff_id`.
    pub fn unpack_blob(&self, diff_id: &Digest) -> Result<(), StoreError> {
        // Unpacked under another name, so that a layer that failed halfway can
        // never be taken for a complete one.
        let partial = self.path.join("partial");
        if partial.exists() {
            fs::remove_dir_all(&partial).context("remove", &partial)?;
        }
        create_dir(&partial)?;
        let diff = partial.join(DIFF_DIR);
        create_dir(&diff)?;
        // The mode of a layer without an entry for its root.
        fs::set_permissions(&diff, Permissions::from_mode(0o755)).context("prepare", &diff)?;

        let blob_path = self.blob();
        let blob = File::open(&blob_path).context("open", &blob_path)?;
        let content = decompress(BufReader::new(blob)).context("read", &blob_path)?;
        let mut content = HashingReader::new(content);
        let target = rustix::fs::open(
            &diff,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .context("open", &diff)?;
        let unpack_error = |source| StoreError::Unpack {
            diff_id: diff_id.clone(),
            source,
        };
        let size = unpack(&mut content, target.as_fd(), self.privilege).map_err(unpack_error)?;
        // The archive ends before the file does; the digest covers all of it.
        let actual = content
            .finish()
            .map_err(|error| unpack_error(UnpackError::Archive(error)))?;
        if actual != *diff_id {
            return Err(StoreError::LayerMismatch {
                expected: diff_id.clone(),
                actual,
            });
        }
        let meta_path = partial.join(META_FILE);
        write_new(&meta_path, &to_json(&LayerMeta { size }, &meta_path)?)?;
        fs::remove_file(&blob_path).context("remove", &blob_path)?;
        let layer = self.layer(diff_id);
        fs::rename(&partial, &layer).context("create", &layer)
    }

    /// Writes everything staged so far to disk. Must be called before the
    /// result is committed, so that a crash cannot leave empty files behind.
    ///
    /// # Errors
    ///
    /// Fails if the data cannot be written.
    pub fn sync(&self) -> Result<(), StoreError> {
        let directory = File::open(&self.path).context("open", &self.path)?;
        rustix::fs::syncfs(&directory).context("sync", &self.path)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        // The next start removes what is left if this fails.
        let _ = fs::remove_dir_all(&self.path);
        // Unlocked only now, so that nobody else cleans up at the same time.
        self.lock = None;
    }
}
