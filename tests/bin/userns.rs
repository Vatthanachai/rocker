//! `rocker` for tests that run inside a user namespace, without root.

use std::process::ExitCode;

fn main() -> ExitCode {
    rocker::cli::main_unprivileged()
}
