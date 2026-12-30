use std::thread;
use std::time::{Duration, Instant};

use crate::Privilege;
use crate::error::Error;
use crate::runtime;
use crate::store::{Container, ContainerState, OwnedContainer, Status, Store, StoreLock};

/// Exit code of a container whose supervisor could not record the real one.
const UNKNOWN_EXIT_CODE: u8 = 255;
/// How long a supervisor may take to tidy up after its container was killed.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Containers of the store after their states were corrected.
#[derive(Debug, Default)]
pub struct ContainerList {
    pub readable: Vec<Container>,
    /// IDs of containers that cannot be used, with the reason. They can still be
    /// removed by ID.
    pub damaged: Vec<(String, Error)>,
}

/// Lists containers, newest first. Without `all` only those that are running.
/// Damaged containers are always returned.
///
/// # Errors
///
/// Fails if the store cannot be read.
pub fn list_containers(store: &Store, all: bool) -> Result<ContainerList, Error> {
    let lock = store.lock()?;
    let mut containers = recover(&lock, store.privilege())?;
    containers
        .readable
        .retain(|container| all || container.state.status == Status::Running);
    containers.readable.reverse();
    Ok(containers)
}

/// Removes a container and returns its name. A running container is only removed
/// with `force`, which kills it.
///
/// # Errors
///
/// Fails if the container does not exist, is running, or cannot be removed.
pub fn remove_container(store: &Store, input: &str, force: bool) -> Result<String, Error> {
    let lock = store.lock()?;
    let containers = recover(&lock, store.privilege())?;
    let (id, name) = find(&containers, input)?;
    if let Some(container) = lock.own_container(&id)? {
        remove_owned(store, lock, container)?;
        return Ok(name);
    }
    drop(lock);
    if !force {
        return Err(Error::ContainerRunning(input.to_owned()));
    }

    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        // Repeated, because a container that was just created may not have
        // started when the first attempt was made.
        runtime::kill_container(&id)?;
        let lock = store.lock()?;
        if !lock.has_container(&id) {
            // Its supervisor has removed it.
            return Ok(name);
        }
        if let Some(container) = lock.own_container(&id)? {
            remove_owned(store, lock, container)?;
            return Ok(name);
        }
        drop(lock);
        if Instant::now() >= deadline {
            return Err(Error::ContainerNotStopped(input.to_owned()));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Removes a container that has no supervisor.
fn remove_owned(
    store: &Store,
    lock: StoreLock<'_>,
    container: OwnedContainer,
) -> Result<(), Error> {
    // The recovery does this too, but not for damaged containers.
    remove_cgroup(store.privilege(), container.id())?;
    let trash = lock.remove_container(container)?;
    // Deleting many files takes time that others should not wait for.
    drop(lock);
    drop(trash);
    Ok(())
}

/// ID and name of the container meant by a name, an ID or the start of an ID. A
/// damaged container is only known by its ID.
pub(super) fn find(containers: &ContainerList, input: &str) -> Result<(String, String), Error> {
    let readable = || {
        containers
            .readable
            .iter()
            .map(|container| (&container.config.id, &container.config.name))
    };
    if let Some((id, name)) = readable().find(|(_, name)| *name == input) {
        return Ok((id.clone(), name.clone()));
    }
    let damaged = containers.damaged.iter().map(|(id, _)| (id, id));
    let mut matches = readable()
        .chain(damaged)
        .filter(|(id, _)| !input.is_empty() && id.starts_with(input));
    match (matches.next(), matches.next()) {
        (Some((id, name)), None) => Ok((id.clone(), name.clone())),
        (Some(_), Some(_)) => Err(Error::AmbiguousId(input.to_owned())),
        (None, _) => Err(Error::ContainerNotFound(input.to_owned())),
    }
}

fn remove_cgroup(privilege: Privilege, id: &str) -> Result<(), Error> {
    match privilege {
        Privilege::Root => Ok(runtime::remove_cgroup(id)?),
        Privilege::Unprivileged => Ok(()),
    }
}

/// Corrects the state of containers whose supervisor is gone, because it was
/// killed or the host was restarted. Returns all containers that exist
/// afterwards.
pub(super) fn recover(lock: &StoreLock<'_>, privilege: Privilege) -> Result<ContainerList, Error> {
    let found = lock.containers()?;
    let damaged = found.damaged.into_iter();
    let mut result = ContainerList {
        readable: Vec::new(),
        damaged: damaged
            .map(|entry| (entry.id, entry.error.into()))
            .collect(),
    };
    for container in found.readable {
        if container.state.status == Status::Exited {
            result.readable.push(container);
            continue;
        }
        let id = container.config.id.clone();
        match recover_one(lock, privilege, container) {
            Ok(container) => result.readable.extend(container),
            // One container must not make the others unusable.
            Err(error) => result.damaged.push((id, error)),
        }
    }
    Ok(result)
}

/// `None` if the container was meant to be removed when it ends.
fn recover_one(
    lock: &StoreLock<'_>,
    privilege: Privilege,
    container: Container,
) -> Result<Option<Container>, Error> {
    let id = container.config.id.clone();
    let Some(owned) = lock.own_container(&id)? else {
        // Its supervisor is alive.
        return Ok(Some(container));
    };
    // It may have ended normally since the state was read.
    let mut container = lock.container(&id)?;
    if container.state.status == Status::Exited {
        return Ok(Some(container));
    }
    remove_cgroup(privilege, &id)?;
    if container.config.auto_remove {
        drop(lock.remove_container(owned)?);
        return Ok(None);
    }
    if container.state.status == Status::Running {
        container.state = ContainerState {
            status: Status::Exited,
            finished_at: Some(jiff::Timestamp::now()),
            exit_code: Some(UNKNOWN_EXIT_CODE),
            ..container.state
        };
        owned.write_state(&container.state)?;
    }
    Ok(Some(container))
}
