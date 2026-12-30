use super::containers::recover;
use crate::Privilege;
use crate::digest::Digest;
use crate::error::Error;
use crate::reference::{Reference, Version};
use crate::store::{Image, Store, StoreLock, Trash};

/// One line of `rocker images`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRow {
    /// `None` if the image has no name.
    pub repository: Option<String>,
    pub tag: Option<String>,
    pub id: Digest,
    pub created: Option<jiff::Timestamp>,
    pub size: u64,
}

/// Lists images, newest first. An image with several names appears once for
/// each of them.
///
/// # Errors
///
/// Fails if the store cannot be read.
pub fn list_images(store: &Store) -> Result<Vec<ImageRow>, Error> {
    let lock = store.lock()?;
    let mut rows = Vec::new();
    for image in lock.images()? {
        let created = lock
            .image_config(&image.id)?
            .and_then(|config| config.created());
        let row = |repository, tag| ImageRow {
            repository,
            tag,
            id: image.id.clone(),
            created,
            size: image.meta.size,
        };
        if image.names.is_empty() {
            rows.push(row(None, None));
        }
        for name in &image.names {
            let tag = match name.version() {
                Version::Tag(tag) => Some(tag.clone()),
                Version::Digest(_) => None,
            };
            rows.push(row(Some(name.familiar_repository()), tag));
        }
    }
    rows.sort_by(|a, b| {
        (b.created, &a.repository, &a.tag, &a.id).cmp(&(a.created, &b.repository, &b.tag, &b.id))
    });
    Ok(rows)
}

/// What `rocker rmi` did for one argument.
#[derive(Debug)]
pub struct RemovedImage {
    /// Names that no longer exist.
    pub untagged: Vec<Reference>,
    /// The image, if it was removed too.
    pub deleted: Option<Digest>,
}

/// Removes a name, and the image itself with its last name.
///
/// # Errors
///
/// Fails if the image does not exist, is used by a container, or was given by
/// ID while it has several names.
pub fn remove_image(store: &Store, input: &str) -> Result<RemovedImage, Error> {
    let lock = store.lock()?;
    let (removed, trash) = remove(&lock, store.privilege(), input)?;
    // Deleting many files takes time that others should not wait for.
    drop(lock);
    drop(trash);
    Ok(removed)
}

fn remove(
    lock: &StoreLock<'_>,
    privilege: Privilege,
    input: &str,
) -> Result<(RemovedImage, Option<Trash>), Error> {
    let (image, name) = find_image(lock, input)?;
    let containers = recover(lock, privilege)?;
    if let Some((_, error)) = containers.damaged.into_iter().next() {
        // It may use this image.
        return Err(error);
    }
    let users: Vec<String> = containers
        .readable
        .iter()
        .filter(|container| container.config.image_id == image.id)
        .map(|container| {
            format!(
                "{} ({})",
                container.config.name,
                container.config.short_id()
            )
        })
        .collect();
    if !users.is_empty() {
        return Err(Error::ImageInUse {
            image: input.to_owned(),
            containers: users.join(", "),
        });
    }

    match name {
        Some(name) if image.names.len() > 1 => {
            lock.untag(&name)?;
            let removed = RemovedImage {
                untagged: vec![name],
                deleted: None,
            };
            Ok((removed, None))
        }
        None if image.names.len() > 1 => Err(Error::ImageHasSeveralNames {
            image: input.to_owned(),
            names: image
                .names
                .iter()
                .map(Reference::familiar)
                .collect::<Vec<_>>()
                .join(", "),
        }),
        _ => {
            let trash = lock.remove_image(&image.id)?;
            let removed = RemovedImage {
                untagged: image.names,
                deleted: Some(image.id),
            };
            Ok((removed, Some(trash)))
        }
    }
}

/// Finds an image by name or by the start of its ID. The name is returned if it
/// was found by name.
pub(super) fn find_image(
    lock: &StoreLock<'_>,
    input: &str,
) -> Result<(Image, Option<Reference>), Error> {
    let mut images = lock.images()?;
    if let Ok(name) = input.parse::<Reference>()
        && let Some(index) = images.iter().position(|image| image.names.contains(&name))
    {
        return Ok((images.swap_remove(index), Some(name)));
    }
    let prefix = input.strip_prefix("sha256:").unwrap_or(input);
    let mut matches = images
        .into_iter()
        .filter(|image| !prefix.is_empty() && image.id.hex().starts_with(prefix));
    match (matches.next(), matches.next()) {
        (Some(image), None) => Ok((image, None)),
        (Some(_), Some(_)) => Err(Error::AmbiguousId(input.to_owned())),
        (None, _) => Err(Error::ImageNotFound(input.to_owned())),
    }
}
