//! Space for a build: the layers it makes until they become an image.

use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{Gid, Uid};

use super::files::{Context, create_dir, read_json, to_json, write_new};
use super::pack::{clean, pack};
use super::{DIFF_DIR, LayerMeta, META_FILE, Staging, StoreError, StoreLock};
use crate::digest::{Digest, Hasher};

/// Layers that a running build needs, although no image may have them anymore.
const USES_FILE: &str = "uses.json";

/// A build in progress. Everything it has made is removed when it is dropped.
#[derive(Debug)]
pub struct Build {
    staging: Staging,
}

/// The writable layer of one step.
#[derive(Debug)]
pub struct Step {
    path: PathBuf,
    /// Mode and owner of its root directory.
    root: (u32, u32, u32),
}

impl StoreLock<'_> {
    /// Starts a build on top of these layers. They stay in the store until it
    /// ends, even if their image is removed.
    ///
    /// # Errors
    ///
    /// Fails if its directory cannot be created.
    pub fn build(&self, base: &[Digest]) -> Result<Build, StoreError> {
        let staging = self.staging()?;
        let path = staging.path.join(USES_FILE);
        write_new(&path, &to_json(&base, &path)?)?;
        Ok(Build { staging })
    }

    /// Layers in use by builds.
    pub(super) fn layers_of_builds(&self) -> Result<Vec<Digest>, StoreError> {
        let tmp = self.store.tmp();
        let mut layers = Vec::new();
        for entry in fs::read_dir(&tmp).context("read", &tmp)? {
            let path = entry.context("read", &tmp)?.path().join(USES_FILE);
            // Without the file it is something else, or a build that has ended.
            layers.extend(read_json::<Vec<Digest>>(&path)?.into_iter().flatten());
        }
        Ok(layers)
    }
}

/// ID of the containers of the build that uses this directory, if it is one.
pub(super) fn container_id(staging: &Path) -> Option<String> {
    let name = staging.file_name()?.to_str()?;
    staging
        .join(USES_FILE)
        .exists()
        .then(|| format!("build-{name}"))
}

impl Build {
    /// Identifies the containers of this build. Only one can run at a time.
    pub fn container_id(&self) -> String {
        container_id(&self.staging.path).unwrap_or_default()
    }

    /// The finished layers.
    pub fn staging(&self) -> &Staging {
        &self.staging
    }

    /// Content of a layer that this build has made.
    pub fn layer_diff(&self, diff_id: &Digest) -> Option<PathBuf> {
        let layer = self.staging.layer(diff_id);
        layer.exists().then(|| layer.join(DIFF_DIR))
    }

    /// Prepares an empty writable layer on top of the content of another one.
    ///
    /// # Errors
    ///
    /// Fails if its directories cannot be created.
    pub fn begin_step(&self, top: Option<&Path>) -> Result<Step, StoreError> {
        let path = self.staging.path.join("step");
        create_dir(&path)?;
        for name in ["upper", "work", "rootfs"] {
            create_dir(&path.join(name))?;
        }
        let root = prepare_upper(&path.join("upper"), top)?;
        Ok(Step { path, root })
    }

    /// Makes a layer of what the step has written. Empty directories named in
    /// `mountpoints` are left out. Returns `None` if nothing has changed.
    ///
    /// # Errors
    ///
    /// Fails if the files cannot be read or cannot be part of a layer.
    pub fn finish_step(
        &self,
        step: Step,
        mountpoints: &[&str],
    ) -> Result<Option<Digest>, StoreError> {
        let upper = step.upper();
        for name in mountpoints {
            // Has content only if it was not a mount point.
            let _ = fs::remove_dir(upper.join(name));
        }
        let privilege = self.staging.privilege;
        clean(&upper, privilege)?;
        let meta = fs::metadata(&upper).context("read", &upper)?;
        let mut entries = fs::read_dir(&upper).context("read", &upper)?;
        let unchanged = entries.next().is_none() && root_of(&meta) == step.root;

        let mut diff_id = None;
        if !unchanged {
            let mut hasher = Hasher::default();
            let size = pack(&upper, &mut hasher, privilege)?;
            let digest = hasher.finish();
            let layer = self.staging.layer(&digest);
            if !layer.exists() {
                let partial = self.staging.path.join("partial");
                create_dir(&partial)?;
                let diff = partial.join(DIFF_DIR);
                fs::rename(&upper, &diff).context("create", &diff)?;
                let meta_path = partial.join(META_FILE);
                write_new(&meta_path, &to_json(&LayerMeta { size }, &meta_path)?)?;
                fs::rename(&partial, &layer).context("create", &layer)?;
            }
            diff_id = Some(digest);
        }
        fs::remove_dir_all(&step.path).context("remove", &step.path)?;
        Ok(diff_id)
    }
}

impl Step {
    pub fn upper(&self) -> PathBuf {
        self.path.join("upper")
    }

    /// Scratch space of overlayfs.
    pub fn work(&self) -> PathBuf {
        self.path.join("work")
    }

    pub fn rootfs(&self) -> PathBuf {
        self.path.join("rootfs")
    }
}

fn root_of(meta: &fs::Metadata) -> (u32, u32, u32) {
    (meta.mode() & 0o7777, meta.uid(), meta.gid())
}

/// On a merged directory overlayfs shows the attributes of the upper one, so a
/// writable layer has to repeat those of the topmost image layer. Returns mode
/// and owner.
pub(super) fn prepare_upper(
    upper: &Path,
    top: Option<&Path>,
) -> Result<(u32, u32, u32), StoreError> {
    let mut mode = 0o755;
    if let Some(top) = top {
        let (top_mode, uid, gid) = root_of(&fs::metadata(top).context("inspect", top)?);
        mode = top_mode;
        let (uid, gid) = (Uid::from_raw(uid), Gid::from_raw(gid));
        rustix::fs::chown(upper, Some(uid), Some(gid)).context("prepare", upper)?;
    }
    fs::set_permissions(upper, Permissions::from_mode(mode)).context("prepare", upper)?;
    Ok(root_of(&fs::metadata(upper).context("inspect", upper)?))
}
