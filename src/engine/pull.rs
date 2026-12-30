use std::collections::HashSet;
use std::io::Seek;

use crate::digest::Digest;
use crate::error::{Error, PullError};
use crate::reference::Reference;
use crate::registry::Client;
use crate::store::{Commit, NewImage, Store};

/// Progress of a pull.
#[derive(Clone, Copy, Debug)]
pub enum PullEvent<'a> {
    Started(&'a Reference),
    /// The layer is already on this machine.
    LayerExists(&'a Digest),
    LayerDownloading {
        layer: &'a Digest,
        /// Compressed size in bytes.
        size: u64,
    },
    LayerComplete(&'a Digest),
    Finished {
        reference: &'a Reference,
        manifest: &'a Digest,
    },
}

/// Downloads an image for `linux/amd64` and returns its ID.
///
/// The image becomes available under `reference` only after everything was
/// downloaded and verified. If the name pointed at another image, that image
/// stays in the store without the name.
///
/// # Errors
///
/// Fails if the image cannot be downloaded, verified or stored. The images in
/// the store are then unchanged.
pub fn pull(
    store: &Store,
    client: &Client,
    reference: &Reference,
    events: &mut dyn FnMut(PullEvent<'_>),
) -> Result<Digest, Error> {
    try_pull(store, client, reference, events).map_err(|source| Error::Pull {
        reference: reference.clone(),
        source: Box::new(source),
    })
}

fn try_pull(
    store: &Store,
    client: &Client,
    reference: &Reference,
    events: &mut dyn FnMut(PullEvent<'_>),
) -> Result<Digest, PullError> {
    events(PullEvent::Started(reference));
    let mut session = client.session(reference);
    let remote = session.resolve()?;
    let image = NewImage {
        id: remote.id,
        manifest: Some((remote.digest.clone(), remote.manifest)),
        config: remote.config,
        diff_ids: remote
            .layers
            .iter()
            .map(|layer| layer.diff_id.clone())
            .collect(),
    };

    let lock = store.lock()?;
    let staging = lock.staging()?;
    let mut present: HashSet<Digest> = image
        .diff_ids
        .iter()
        .filter(|diff_id| lock.has_layer(diff_id))
        .cloned()
        .collect();
    drop(lock);
    for diff_id in &present {
        events(PullEvent::LayerExists(diff_id));
    }

    loop {
        for layer in &remote.layers {
            // An image may contain the same layer twice.
            if present.contains(&layer.diff_id) || staging.has_layer(&layer.diff_id) {
                continue;
            }
            events(PullEvent::LayerDownloading {
                layer: &layer.diff_id,
                size: layer.blob.size,
            });
            let mut blob = staging.create_blob()?;
            session.download(&layer.blob, &mut blob, |blob| {
                blob.set_len(0)?;
                blob.rewind()
            })?;
            staging.unpack_blob(&layer.diff_id)?;
            events(PullEvent::LayerComplete(&layer.diff_id));
        }
        staging.sync()?;
        match store
            .lock()?
            .commit(&staging, &image, std::slice::from_ref(reference))?
        {
            Commit::Done => break,
            // Removed by another command since the check above.
            Commit::MissingLayers(missing) => {
                for diff_id in &missing {
                    present.remove(diff_id);
                }
            }
        }
    }
    events(PullEvent::Finished {
        reference,
        manifest: &remote.digest,
    });
    Ok(image.id)
}
