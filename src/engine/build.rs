use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use super::images::find_image;
use super::pull::{PullEvent, pull};
use super::stage::{Action, Arguments, Stage};
use crate::context::BuildContext;
use crate::digest::Digest;
use crate::dockerfile::{self, Problem};
use crate::error::Error;
use crate::reference::{Reference, Version};
use crate::registry::Client;
use crate::runtime::{CopyTask, FileTask, Host, InitSpec, MOUNTPOINTS, StopPolicy, Supervisor};
use crate::store::{Build, Commit, NewImage, Step, Store};

/// What to build.
#[derive(Clone, Debug, Default)]
pub struct BuildOptions {
    /// Directory with the files that `COPY` can use.
    pub context: PathBuf,
    /// `Dockerfile` in the context if missing.
    pub dockerfile: Option<PathBuf>,
    /// Names for the image.
    pub tags: Vec<String>,
    /// `NAME=VALUE`, or `NAME` to take the value from the host.
    pub args: Vec<String>,
}

/// What happens besides the output of the commands.
#[derive(Debug)]
pub enum BuildEvent<'a> {
    Warning(&'a str),
    /// A step begins. Numbers start at 1.
    Step {
        number: usize,
        total: usize,
        text: &'a str,
    },
    /// The base image is not on this machine and will be downloaded.
    ImageMissing(&'a str),
    Pull(PullEvent<'a>),
    /// A step has ended, but tidying up after it has failed.
    CleanupFailed(&'a Error),
    Finished {
        id: &'a Digest,
        names: &'a [Reference],
    },
}

/// Builds an image and returns its ID. Has to be called from the main thread.
///
/// # Errors
///
/// Fails if the Dockerfile is wrong, a step fails, or a signal asks to stop. No
/// name has been changed then.
pub fn build(
    store: &Store,
    client: &Client,
    host: &Host,
    options: &BuildOptions,
    events: &mut dyn FnMut(BuildEvent<'_>),
) -> Result<Digest, Error> {
    let names = parse_names(&options.tags)?;
    let given = parse_args(&options.args)?;
    let path = options
        .dockerfile
        .clone()
        .unwrap_or_else(|| options.context.join("Dockerfile"));
    let content = fs::read(&path).map_err(|source| Error::DockerfileUnreadable {
        path: path.clone(),
        source,
    })?;
    // For messages.
    let file = path.file_name().unwrap_or(path.as_os_str());
    let file = file.to_string_lossy().into_owned();
    let wrong = |problems| Error::Dockerfile {
        file: file.clone(),
        problems,
    };
    let content = String::from_utf8(content)
        .map_err(|_| wrong(vec![Problem::new(1, "the file is not valid UTF-8")]))?;
    let parsed = dockerfile::parse(&content).map_err(wrong)?;
    for warning in &parsed.warnings {
        let message = format!("{file}:{}: {}", warning.line, warning.message);
        events(BuildEvent::Warning(&message));
    }
    let dockerfile = parsed.dockerfile;
    let arguments = Arguments::new(given, &dockerfile);
    for name in arguments.unused(&dockerfile) {
        let message = format!("--build-arg {name} is not used, because no ARG declares it");
        events(BuildEvent::Warning(&message));
    }
    let context = BuildContext::open(&options.context, &path)?;
    host.check()?;

    let failed = |line, instruction: &str, error| Error::BuildStep {
        file: file.clone(),
        line,
        instruction: instruction.to_owned(),
        source: Box::new(error),
    };
    let total = dockerfile.steps.len() + 1;
    events(BuildEvent::Step {
        number: 1,
        total,
        text: &dockerfile.from_text,
    });
    let base = arguments.base(&dockerfile);
    let (supervisor, build, stage) = begin(store, client, &base, arguments, events)
        .map_err(|error| failed(dockerfile.from_line, &dockerfile.from_text, error))?;
    let mut builder = Builder {
        store,
        supervisor,
        build,
        stage,
        context,
    };
    for (index, step) in dockerfile.steps.iter().enumerate() {
        builder.check_stopped()?;
        events(BuildEvent::Step {
            number: index + 2,
            total,
            text: &step.text,
        });
        let mut warnings = Vec::new();
        let result = builder.perform(step, &mut warnings, events);
        for warning in warnings {
            let message = format!("{file}:{}: {warning}", step.line);
            events(BuildEvent::Warning(&message));
        }
        // A command that was killed looks as if it had failed.
        builder.check_stopped()?;
        result.map_err(|error| failed(step.line, &step.text, error))?;
    }
    builder.finish(&names, events)
}

fn parse_names(tags: &[String]) -> Result<Vec<Reference>, Error> {
    tags.iter()
        .map(|tag| {
            let name = parse_name(tag)?;
            match name.version() {
                Version::Tag(_) => Ok(name),
                Version::Digest(_) => Err(Error::TagWithDigest(tag.clone())),
            }
        })
        .collect()
}

fn parse_name(name: &str) -> Result<Reference, Error> {
    name.parse().map_err(|source| Error::InvalidReference {
        input: name.to_owned(),
        source,
    })
}

fn parse_args(args: &[String]) -> Result<BTreeMap<String, String>, Error> {
    let mut parsed = BTreeMap::new();
    for arg in args {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        if name.is_empty() {
            return Err(Error::InvalidBuildArgument(arg.clone()));
        }
        if let Some(value) = value.or_else(|| std::env::var(name).ok()) {
            parsed.insert(name.to_owned(), value);
        }
    }
    Ok(parsed)
}

/// Finds the base image, pulls it if it is missing, and starts to use it.
fn begin(
    store: &Store,
    client: &Client,
    base: &str,
    arguments: Arguments,
    events: &mut dyn FnMut(BuildEvent<'_>),
) -> Result<(Supervisor, Build, Stage), Error> {
    let mut pulled = false;
    loop {
        let lock = store.lock()?;
        match find_image(&lock, base) {
            // It could be removed again right after the pull.
            Err(Error::ImageNotFound(_)) if !pulled => {}
            Err(error) => return Err(error),
            Ok((image, _)) => {
                let config = lock.image_config(&image.id)?.unwrap_or_default();
                let triggers = config.config.as_ref().and_then(|c| c.on_build.as_ref());
                if triggers.is_some_and(|triggers| !triggers.is_empty()) {
                    return Err(Error::OnBuildUnsupported(base.to_owned()));
                }
                // From here on a signal must not end this process, because
                // nobody else would tidy up.
                let supervisor = Supervisor::new(StopPolicy::Immediate)?;
                let build = lock.build(&image.meta.diff_ids)?;
                let stage = Stage::new(arguments, config, image.meta.diff_ids);
                return Ok((supervisor, build, stage));
            }
        }
        drop(lock);
        let reference = parse_name(base)?;
        events(BuildEvent::ImageMissing(base));
        pull(store, client, &reference, &mut |event| {
            events(BuildEvent::Pull(event));
        })?;
        pulled = true;
    }
}

struct Builder<'a> {
    store: &'a Store,
    supervisor: Supervisor,
    build: Build,
    stage: Stage,
    context: BuildContext,
}

/// What a step does in its container.
enum Task {
    Command { argv: Vec<String>, env: Vec<String> },
    Files(FileTask),
}

impl Builder<'_> {
    fn check_stopped(&self) -> Result<(), Error> {
        match self.supervisor.stopped_by()? {
            Some(signal) => Err(Error::Interrupted(signal.as_raw())),
            None => Ok(()),
        }
    }

    fn perform(
        &mut self,
        step: &dockerfile::Step,
        warnings: &mut Vec<String>,
        events: &mut dyn FnMut(BuildEvent<'_>),
    ) -> Result<(), Error> {
        let action = self.stage.apply(&step.instruction);
        warnings.append(&mut self.stage.warnings);
        let mut diff_id = None;
        if let Some(task) = self.task(action.map_err(Error::InvalidInstruction)?, warnings)? {
            let mountpoints: &[&str] = match &task {
                Task::Command { .. } => &MOUNTPOINTS,
                Task::Files(_) => &[],
            };
            let top = self.stage.layers.last().map(|layer| self.layer_diff(layer));
            let layer = self.build.begin_step(top.as_deref())?;
            match self.run(&self.spec(&layer, task), events)? {
                0 => diff_id = self.build.finish_step(layer, mountpoints)?,
                code => return Err(Error::CommandFailed(code)),
            }
        }
        self.stage
            .record(&step.text, diff_id, jiff::Timestamp::now());
        Ok(())
    }

    fn task(&self, action: Action, warnings: &mut Vec<String>) -> Result<Option<Task>, Error> {
        Ok(Some(match action {
            Action::Nothing => return Ok(None),
            Action::Run { argv, env } => Task::Command { argv, env },
            Action::CreateDirectory { path, owner } => {
                Task::Files(FileTask::CreateDirectory { path, owner })
            }
            Action::Copy {
                sources,
                destination,
                into_directory,
                owner,
                mode,
            } => {
                let mut found = Vec::new();
                for source in &sources {
                    let matches = self.context.find(source)?;
                    if matches.is_empty() {
                        warnings.push(format!("{source:?} matches no files and copies nothing"));
                    }
                    if matches.len() > 1 && !into_directory {
                        return Err(Error::InvalidInstruction(format!(
                            "{source:?} matches several files, so the destination has to end with /"
                        )));
                    }
                    found.extend(matches);
                }
                Task::Files(FileTask::Copy(CopyTask {
                    context: self.context.root().to_owned(),
                    sources: found,
                    destination,
                    into_directory,
                    owner,
                    mode,
                }))
            }
        }))
    }

    /// Layers of the base image are in the store, new ones are not yet.
    fn layer_diff(&self, layer: &Digest) -> PathBuf {
        self.build
            .layer_diff(layer)
            .unwrap_or_else(|| self.store.layer_diff(layer))
    }

    fn spec(&self, layer: &Step, task: Task) -> InitSpec {
        let (argv, env, files) = match task {
            Task::Command { argv, env } => (argv, env, None),
            Task::Files(files) => (Vec::new(), Vec::new(), Some(files)),
        };
        let layers = self.stage.layers.iter().rev();
        InitSpec {
            privilege: self.store.privilege(),
            hostname: "rocker-build".to_owned(),
            layers: layers.map(|layer| self.layer_diff(layer)).collect(),
            upper: layer.upper(),
            work: layer.work(),
            rootfs: layer.rootfs(),
            argv,
            env,
            working_dir: self.stage.working_dir().to_owned(),
            user: self.stage.user().to_owned(),
            stdin: false,
            tty: false,
            files,
        }
    }

    /// Returns the exit code.
    fn run(&self, spec: &InitSpec, events: &mut dyn FnMut(BuildEvent<'_>)) -> Result<u8, Error> {
        let prepared = self.supervisor.prepare(&self.build.container_id(), spec)?;
        let mut running = prepared.start()?;
        let code = running.wait();
        if let Err(error) = running.clean_up() {
            events(BuildEvent::CleanupFailed(&error.into()));
        }
        Ok(code?)
    }

    fn finish(
        self,
        names: &[Reference],
        events: &mut dyn FnMut(BuildEvent<'_>),
    ) -> Result<Digest, Error> {
        self.build.staging().sync()?;
        self.check_stopped()?;
        for instruction in self.stage.defaults().without_effect() {
            events(BuildEvent::Warning(&not_effective(instruction)));
        }
        let diff_ids = self.stage.layers.clone();
        let config = self.stage.finish(jiff::Timestamp::now());
        let config = serde_json::to_vec(&config)
            .map_err(|error| Error::ImageConfig(io::Error::from(error)))?;
        let image = NewImage {
            id: Digest::of(&config),
            manifest: None,
            config,
            diff_ids,
        };
        let lock = self.store.lock()?;
        if let Commit::MissingLayers(layers) = lock.commit(self.build.staging(), &image, names)? {
            return Err(Error::LayersMissing(layers.len()));
        }
        drop(lock);
        events(BuildEvent::Finished {
            id: &image.id,
            names,
        });
        Ok(image.id)
    }
}

/// Warning for something that is recorded but not implemented yet.
pub(super) fn not_effective(instruction: &str) -> String {
    format!("{instruction} is recorded in the image but not yet effective at run time")
}
