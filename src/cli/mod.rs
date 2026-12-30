//! Command line: parsing, output and exit codes.

mod output;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

use crate::Error;
use crate::Privilege;
use crate::engine::{self, Overrides, PullEvent, RunEvent, RunOptions};
use crate::reference::Reference;
use crate::registry::Client;
use crate::runtime::{self, Host, RuntimeError, StartFailure};
use crate::store::{Container, Store};

/// Where rocker keeps its data unless `ROCKER_ROOT` says otherwise.
const DEFAULT_ROOT: &str = "/var/lib/rocker";
/// Exit code for a command line that cannot be parsed, as in Docker.
const EXIT_USAGE: u8 = 125;

#[derive(Debug, Parser)]
#[command(name = "rocker", version, about = "Run containers without a daemon")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Download an image from a registry
    Pull {
        /// Image name, for example alpine:3.22 or quay.io/org/app
        image: String,
    },
    /// Create a container and run a command in it
    Run(RunArgs),
    /// List containers
    Ps {
        /// Also show containers that are not running
        #[arg(short, long)]
        all: bool,
    },
    /// Remove one or more containers
    Rm {
        /// Kill the container if it is running
        #[arg(short, long)]
        force: bool,
        /// Name or ID
        #[arg(required = true, value_name = "CONTAINER")]
        containers: Vec<String>,
    },
    /// List images
    Images,
    /// Remove one or more images
    Rmi {
        /// Name or ID
        #[arg(required = true, value_name = "IMAGE")]
        images: Vec<String>,
    },
}

#[derive(Debug, Args)]
struct RunArgs {
    /// Remove the container when it exits
    #[arg(long)]
    rm: bool,
    /// Name of the container
    #[arg(long)]
    name: Option<String>,
    /// Set an environment variable, or take its value from the host
    #[arg(short, long, value_name = "NAME[=VALUE]")]
    env: Vec<String>,
    /// Working directory inside the container
    #[arg(short, long, value_name = "DIR")]
    workdir: Option<String>,
    /// User or UID, optionally with :group or :gid
    #[arg(short, long)]
    user: Option<String>,
    /// Program to run instead of the entrypoint of the image
    #[arg(long, value_name = "PROGRAM")]
    entrypoint: Option<String>,
    /// Pass stdin to the container
    #[arg(short, long)]
    interactive: bool,
    /// Give the container a terminal
    #[arg(short, long)]
    tty: bool,
    /// Image name or ID
    image: String,
    /// Command and arguments. Everything after the image belongs to it
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

/// Runs the program with the arguments of this process.
pub fn main() -> ExitCode {
    run(std::env::args_os(), Privilege::Root)
}

/// Like [`main`], but inside a user namespace. For tests only.
pub fn main_unprivileged() -> ExitCode {
    run(std::env::args_os(), Privilege::Unprivileged)
}

fn run(args: impl IntoIterator<Item = OsString>, privilege: Privilege) -> ExitCode {
    let args: Vec<OsString> = args.into_iter().collect();
    if args.get(1).is_some_and(|arg| arg == runtime::INIT_COMMAND) {
        return runtime::init_main();
    }
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            // Nothing useful can be done when the terminal is gone.
            let _ = error.print();
            return if error.use_stderr() {
                ExitCode::from(EXIT_USAGE)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let failure = match cli.command {
        // Other codes could come from the command in the container.
        Command::Run(_) => ExitCode::from(EXIT_USAGE),
        _ => ExitCode::FAILURE,
    };
    execute(cli.command, privilege).unwrap_or_else(|error| {
        report(&error);
        match error {
            Error::Runtime(RuntimeError::Start { kind, .. }) => ExitCode::from(match kind {
                StartFailure::Setup => EXIT_USAGE,
                StartFailure::NotExecutable => 126,
                StartFailure::NotFound => 127,
            }),
            _ => failure,
        }
    })
}

fn report(error: &Error) {
    let _ = writeln!(io::stderr(), "rocker: {error}");
}

fn execute(command: Command, privilege: Privilege) -> Result<ExitCode, Error> {
    // Checked before anything else so that a refused command changes nothing.
    if !rustix::process::geteuid().is_root() {
        return Err(Error::NotRoot);
    }
    let open_store = || Store::open(data_root(), privilege);
    match command {
        Command::Pull { image } => {
            let reference = parse_reference(&image)?;
            engine::pull(&open_store()?, &Client::new(), &reference, &mut |event| {
                print_event(&mut io::stdout(), event)
            })?;
        }
        Command::Run(args) => {
            let options = RunOptions {
                image: args.image,
                name: args.name,
                overrides: Overrides {
                    entrypoint: args.entrypoint,
                    args: args.args,
                    env: args.env,
                    working_dir: args.workdir,
                    user: args.user,
                },
                stdin: args.interactive,
                tty: args.tty,
                auto_remove: args.rm,
            };
            // Stdout belongs to the container.
            let code = engine::run(
                &open_store()?,
                &Client::new(),
                &Host::detect(),
                &options,
                &mut |event| match event {
                    RunEvent::ImageMissing(image) => {
                        print(writeln!(
                            io::stderr(),
                            "rocker: image {image} is not on this machine"
                        ));
                    }
                    RunEvent::Pull(event) => print_event(&mut io::stderr(), event),
                    RunEvent::CleanupFailed(error) => {
                        print(writeln!(io::stderr(), "rocker: warning: {error}"));
                    }
                },
            )?;
            return Ok(ExitCode::from(code));
        }
        Command::Ps { all } => {
            let containers = engine::list_containers(&open_store()?, all)?;
            for (id, error) in &containers.damaged {
                print(writeln!(
                    io::stderr(),
                    "rocker: warning: container {id}: {error}"
                ));
            }
            print(output::print_table(&container_table(&containers.readable)));
        }
        Command::Rm { force, containers } => {
            let store = open_store()?;
            return Ok(for_each(&containers, |container| {
                engine::remove_container(&store, container, force)?;
                print(writeln!(io::stdout(), "{container}"));
                Ok(())
            }));
        }
        Command::Images => {
            let rows = engine::list_images(&open_store()?)?;
            print(output::print_table(&image_table(&rows)));
        }
        Command::Rmi { images } => {
            let store = open_store()?;
            return Ok(for_each(&images, |image| {
                let removed = engine::remove_image(&store, image)?;
                for name in removed.untagged {
                    print(writeln!(io::stdout(), "Untagged: {}", name.familiar()));
                }
                if let Some(id) = removed.deleted {
                    print(writeln!(io::stdout(), "Deleted: {id}"));
                }
                Ok(())
            }));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Does the same for every argument. A failure does not stop the others.
fn for_each(arguments: &[String], mut action: impl FnMut(&str) -> Result<(), Error>) -> ExitCode {
    let mut code = ExitCode::SUCCESS;
    for argument in arguments {
        if let Err(error) = action(argument) {
            report(&error);
            code = ExitCode::FAILURE;
        }
    }
    code
}

/// Ends output to stdout. A reader that went away, such as `head`, is not a
/// reason to fail.
fn print(result: io::Result<()>) {
    let _ = result;
}

fn container_table(containers: &[Container]) -> Vec<[String; 6]> {
    let now = jiff::Timestamp::now();
    let header = [
        "CONTAINER ID",
        "IMAGE",
        "COMMAND",
        "CREATED",
        "STATUS",
        "NAMES",
    ]
    .map(str::to_owned);
    std::iter::once(header)
        .chain(containers.iter().map(|container| {
            let config = &container.config;
            [
                config.short_id().to_owned(),
                config.image.clone(),
                output::command(&config.argv),
                output::age(config.created_at, now),
                output::status(&container.state, now),
                config.name.clone(),
            ]
        }))
        .collect()
}

fn image_table(rows: &[engine::ImageRow]) -> Vec<[String; 5]> {
    let now = jiff::Timestamp::now();
    let or_none = |text: &Option<String>| text.clone().unwrap_or_else(|| "<none>".to_owned());
    let header = ["REPOSITORY", "TAG", "IMAGE ID", "CREATED", "SIZE"].map(str::to_owned);
    std::iter::once(header)
        .chain(rows.iter().map(|row| {
            [
                or_none(&row.repository),
                or_none(&row.tag),
                row.id.short().to_owned(),
                row.created
                    .map_or_else(|| "N/A".to_owned(), |created| output::age(created, now)),
                output::size(row.size),
            ]
        }))
        .collect()
}

fn parse_reference(input: &str) -> Result<Reference, Error> {
    input.parse().map_err(|source| Error::InvalidReference {
        input: input.to_owned(),
        source,
    })
}

fn data_root() -> PathBuf {
    std::env::var_os("ROCKER_ROOT")
        .filter(|root| !root.is_empty())
        .map_or_else(|| PathBuf::from(DEFAULT_ROOT), PathBuf::from)
}

/// Shows the progress of a pull.
fn print_event(out: &mut dyn Write, event: PullEvent<'_>) {
    print(match event {
        PullEvent::Started(reference) => writeln!(out, "Pulling {}", reference.familiar()),
        PullEvent::LayerExists(layer) => writeln!(out, "{}: Already exists", layer.short()),
        PullEvent::LayerDownloading { layer, size } => {
            writeln!(out, "{}: Downloading {}", layer.short(), output::size(size))
        }
        PullEvent::LayerComplete(layer) => writeln!(out, "{}: Pull complete", layer.short()),
        PullEvent::Finished {
            reference,
            manifest,
        } => writeln!(out, "Digest: {manifest}\nPulled {}", reference.familiar()),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_definition_is_consistent() {
        Cli::command().debug_assert();
    }
}
