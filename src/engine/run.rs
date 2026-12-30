use std::collections::HashSet;

use super::build::not_effective;
use super::containers::recover;
use super::images::find_image;
use super::names;
use super::pull::{PullEvent, pull};
use super::settings::{self, Overrides};
use crate::Privilege;
use crate::error::Error;
use crate::image::RunDefaults;
use crate::reference::Reference;
use crate::registry::Client;
use crate::runtime::{self, Host, InitSpec, StopPolicy, Supervisor};
use crate::store::{
    ContainerConfig, ContainerState, OwnedContainer, Status, Store, StoreLock, new_id,
};

/// What to run and how.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// Name or ID.
    pub image: String,
    /// Made up if missing.
    pub name: Option<String>,
    pub overrides: Overrides,
    /// Pass stdin to the container.
    pub stdin: bool,
    /// Give the container a terminal.
    pub tty: bool,
    /// Remove the container when it has ended.
    pub auto_remove: bool,
}

/// What happens besides the output of the container.
#[derive(Debug)]
pub enum RunEvent<'a> {
    /// The image is not on this machine and will be downloaded.
    ImageMissing(&'a str),
    Pull(PullEvent<'a>),
    Warning(&'a str),
    /// The container has ended, but tidying up after it has failed.
    CleanupFailed(&'a Error),
}

/// Runs a container until it ends and returns its exit code. Has to be called
/// from the main thread.
///
/// # Errors
///
/// Fails if the container could not be started. If it had been created by then
/// it is kept, unless it should be removed automatically.
pub fn run(
    store: &Store,
    client: &Client,
    host: &Host,
    options: &RunOptions,
    events: &mut dyn FnMut(RunEvent<'_>),
) -> Result<u8, Error> {
    host.check()?;
    runtime::check_terminal(options.stdin, options.tty)?;
    if let Some(name) = &options.name {
        names::check(name)?;
    }

    let mut pulled = false;
    let (supervisor, container, config, unused) = loop {
        let lock = store.lock()?;
        match find_image(&lock, &options.image) {
            // It could be removed again right after the pull.
            Err(Error::ImageNotFound(_)) if !pulled => {}
            Err(error) => return Err(error),
            Ok((image, _)) => {
                let defaults = lock
                    .image_config(&image.id)?
                    .unwrap_or_default()
                    .run_defaults();
                let unused = defaults.without_effect();
                let config = configure(&lock, store.privilege(), image, defaults, options)?;
                // From here on a signal must not end this process, because
                // nobody else would tidy up.
                let supervisor = Supervisor::new(StopPolicy::Forward)?;
                let container = lock.create_container(&config)?;
                break (supervisor, container, config, unused);
            }
        }
        drop(lock);
        let reference: Reference =
            options
                .image
                .parse()
                .map_err(|source| Error::InvalidReference {
                    input: options.image.clone(),
                    source,
                })?;
        events(RunEvent::ImageMissing(&options.image));
        pull(store, client, &reference, &mut |event| {
            events(RunEvent::Pull(event));
        })?;
        pulled = true;
    };

    for instruction in unused {
        events(RunEvent::Warning(&not_effective(instruction)));
    }
    let result = supervise(&supervisor, store, &container, &config, events);
    let end = match &result {
        _ if options.auto_remove => remove(store, container),
        Ok(state) => container.write_state(state).map_err(Error::from),
        // Never ran, so it stays as it was created.
        Err(_) => Ok(()),
    };
    if let Err(error) = end {
        events(RunEvent::CleanupFailed(&error));
    }
    result.map(|state| state.exit_code.unwrap_or(255))
}

fn configure(
    lock: &StoreLock<'_>,
    privilege: Privilege,
    image: crate::store::Image,
    defaults: RunDefaults,
    options: &RunOptions,
) -> Result<ContainerConfig, Error> {
    let containers = recover(lock, privilege)?;
    let taken: HashSet<&str> = containers
        .readable
        .iter()
        .map(|container| container.config.name.as_str())
        .collect();
    let name = match &options.name {
        Some(name) if taken.contains(name.as_str()) => {
            return Err(Error::ContainerNameTaken(name.clone()));
        }
        Some(name) => name.clone(),
        None => names::generate(&taken)?,
    };

    let id = new_id()?;
    let hostname = id[..12].to_owned();
    let host_env = |name: &str| std::env::var(name).ok();
    let settings = settings::combine(
        defaults,
        &options.overrides,
        &hostname,
        options.tty,
        host_env,
    )?;
    Ok(ContainerConfig {
        id,
        name,
        image_id: image.id,
        image: options.image.clone(),
        diff_ids: image.meta.diff_ids,
        argv: settings.argv,
        env: settings.env,
        working_dir: settings.working_dir,
        user: settings.user,
        hostname,
        tty: options.tty,
        stdin: options.stdin,
        auto_remove: options.auto_remove,
        created_at: jiff::Timestamp::now(),
    })
}

/// Returns the final state of a container that was started.
fn supervise(
    supervisor: &Supervisor,
    store: &Store,
    container: &OwnedContainer,
    config: &ContainerConfig,
    events: &mut dyn FnMut(RunEvent<'_>),
) -> Result<ContainerState, Error> {
    let layers = config.diff_ids.iter().rev();
    let spec = InitSpec {
        privilege: store.privilege(),
        hostname: config.hostname.clone(),
        layers: layers.map(|diff_id| store.layer_diff(diff_id)).collect(),
        upper: container.upper(),
        work: container.work(),
        rootfs: container.rootfs(),
        argv: config.argv.clone(),
        env: config.env.clone(),
        working_dir: config.working_dir.clone(),
        user: config.user.clone(),
        stdin: config.stdin,
        tty: config.tty,
        files: None,
    };
    let prepared = supervisor.prepare(&config.id, &spec)?;
    let mut state = ContainerState {
        status: Status::Running,
        started_at: Some(jiff::Timestamp::now()),
        ..ContainerState::created()
    };
    // Before the command can do anything, so that a container that has run never
    // looks as if it had not.
    container.write_state(&state)?;
    let mut running = match prepared.start() {
        Ok(running) => running,
        Err(error) => {
            container.write_state(&ContainerState::created())?;
            return Err(error.into());
        }
    };
    let result = running.wait();
    state = ContainerState {
        status: Status::Exited,
        finished_at: Some(jiff::Timestamp::now()),
        exit_code: Some(*result.as_ref().unwrap_or(&255)),
        ..state
    };
    for error in [result.err(), running.clean_up().err()]
        .into_iter()
        .flatten()
    {
        events(RunEvent::CleanupFailed(&error.into()));
    }
    Ok(state)
}

fn remove(store: &Store, container: OwnedContainer) -> Result<(), Error> {
    let lock = store.lock()?;
    let trash = lock.remove_container(container)?;
    drop(lock);
    drop(trash);
    Ok(())
}
