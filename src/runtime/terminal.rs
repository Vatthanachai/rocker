//! The terminal of the user.

use std::io;
use std::os::fd::{AsFd, OwnedFd};

use rustix::termios::{OptionalActions, Termios};

/// Finds the terminal behind the standard streams.
pub(super) fn find() -> io::Result<Option<OwnedFd>> {
    let candidates = [
        rustix::stdio::stdout(),
        rustix::stdio::stdin(),
        rustix::stdio::stderr(),
    ];
    candidates
        .into_iter()
        .find(|fd| rustix::termios::isatty(fd))
        .map(|fd| fd.try_clone_to_owned())
        .transpose()
}

/// Gives one terminal the size of another. A missing size is not worth an error.
pub(super) fn copy_size(from: impl AsFd, to: impl AsFd) {
    if let Ok(size) = rustix::termios::tcgetwinsize(from) {
        let _ = rustix::termios::tcsetwinsize(to, size);
    }
}

/// Passes every key to the container instead of interpreting it here. Dropping
/// it restores the terminal, so the program must not end in a way that skips
/// destructors.
#[derive(Debug)]
pub(super) struct RawMode {
    terminal: OwnedFd,
    original: Termios,
}

impl RawMode {
    pub(super) fn enable(terminal: OwnedFd) -> io::Result<Self> {
        let original = rustix::termios::tcgetattr(&terminal)?;
        let mut raw = original.clone();
        raw.make_raw();
        rustix::termios::tcsetattr(&terminal, OptionalActions::Now, &raw)?;
        Ok(Self { terminal, original })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // Fails if the terminal is gone, and then there is nothing to restore.
        let _ = rustix::termios::tcsetattr(&self.terminal, OptionalActions::Now, &self.original);
    }
}
