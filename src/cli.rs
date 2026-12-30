//! Command line: parsing, output and exit codes.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::Error;
use crate::engine::{self, PullEvent};
use crate::reference::Reference;
use crate::registry::Client;
use crate::store::{Privilege, Store};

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
}

/// Runs the program with the arguments of this process.
pub fn main() -> ExitCode {
    run(std::env::args_os())
}

fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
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
    match execute(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "rocker: {error}");
            ExitCode::FAILURE
        }
    }
}

fn execute(command: Command) -> Result<(), Error> {
    // Checked before anything else so that a refused command changes nothing.
    if !rustix::process::geteuid().is_root() {
        return Err(Error::NotRoot);
    }
    match command {
        Command::Pull { image } => pull(image),
    }
}

fn pull(image: String) -> Result<(), Error> {
    let reference: Reference = match image.parse() {
        Ok(reference) => reference,
        Err(source) => {
            return Err(Error::InvalidReference {
                input: image,
                source,
            });
        }
    };
    let store = Store::open(data_root(), Privilege::Root)?;
    engine::pull(&store, &Client::new(), &reference, &mut print_event)?;
    Ok(())
}

fn data_root() -> PathBuf {
    std::env::var_os("ROCKER_ROOT")
        .filter(|root| !root.is_empty())
        .map_or_else(|| PathBuf::from(DEFAULT_ROOT), PathBuf::from)
}

/// Prints progress. A closed stdout must not abort a pull, so errors are
/// ignored.
fn print_event(event: PullEvent<'_>) {
    let mut out = io::stdout();
    let _ = match event {
        PullEvent::Started(reference) => {
            writeln!(out, "Pulling {}", reference.familiar())
        }
        PullEvent::LayerExists(layer) => writeln!(out, "{}: Already exists", layer.short()),
        PullEvent::LayerDownloading { layer, size } => {
            writeln!(out, "{}: Downloading {size} bytes", layer.short())
        }
        PullEvent::LayerComplete(layer) => writeln!(out, "{}: Pull complete", layer.short()),
        PullEvent::Finished {
            reference,
            manifest,
        } => writeln!(out, "Digest: {manifest}\nPulled {}", reference.familiar()),
    };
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
