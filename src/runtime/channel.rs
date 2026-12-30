//! Messages between a supervisor and its init, over a socket pair.
//!
//! The supervisor sends the length and JSON of an [`InitSpec`]. Init answers
//! with `READY`, waits for `GO`, and replaces itself, which closes the socket.
//! Instead of `READY` or closing, it may send `FAILED` and the JSON of an
//! [`InitError`].

use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketFlags, SocketType, socketpair,
};
use serde::{Deserialize, Serialize};

use super::InitSpec;

const READY: u8 = b'r';
const GO: u8 = b'g';
const FAILED: u8 = b'e';
/// The interface and the terminal of a container.
const MAX_FILES: usize = 2;

/// Why a container did not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartFailure {
    /// The container could not be prepared.
    Setup,
    /// The command exists but cannot be executed.
    NotExecutable,
    /// There is no such command.
    NotFound,
}

/// What init reports before it gives up.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct InitError {
    pub kind: StartFailure,
    /// What failed, for example `mount /proc`.
    pub step: String,
    pub errno: Option<i32>,
}

impl InitError {
    pub(super) fn setup(step: impl Into<String>, error: &io::Error) -> Self {
        Self {
            kind: StartFailure::Setup,
            step: step.into(),
            errno: error.raw_os_error(),
        }
    }

    pub(super) fn message(&self) -> String {
        match self.errno {
            Some(errno) => format!("{}: {}", self.step, io::Error::from_raw_os_error(errno)),
            None => self.step.clone(),
        }
    }
}

/// Answer of init.
#[derive(Debug)]
pub(super) enum Answer {
    /// Everything is prepared. Comes with what [`InitChannel::wait_for_go`] was
    /// given.
    Ready(Vec<OwnedFd>),
    Failed(InitError),
    /// The socket was closed: the command runs, or init has died.
    Closed,
}

/// The end of the supervisor.
#[derive(Debug)]
pub(super) struct SupervisorChannel(File);

/// The end of init.
#[derive(Debug)]
pub(super) struct InitChannel(File);

/// Creates both ends. The one of init is still a plain descriptor, to be passed
/// on.
pub(super) fn pair() -> io::Result<(SupervisorChannel, OwnedFd)> {
    let (ours, theirs) = socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    Ok((SupervisorChannel(File::from(ours)), theirs))
}

impl SupervisorChannel {
    pub(super) fn send_spec(&mut self, spec: &InitSpec) -> io::Result<()> {
        let json = serde_json::to_vec(spec)?;
        let length = u32::try_from(json.len()).map_err(io::Error::other)?;
        self.0.write_all(&length.to_le_bytes())?;
        self.0.write_all(&json)
    }

    pub(super) fn send_go(&mut self) -> io::Result<()> {
        self.0.write_all(&[GO])
    }

    /// Waits for init.
    pub(super) fn answer(&mut self) -> io::Result<Answer> {
        let mut kind = [0];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FILES))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let received = rustix::net::recvmsg(
            &self.0,
            &mut [IoSliceMut::new(&mut kind)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        );
        let length = match received {
            // Init died with our message unread.
            Err(Errno::CONNRESET) => 0,
            received => received?.bytes,
        };
        let files = control.drain().filter_map(|message| match message {
            RecvAncillaryMessage::ScmRights(files) => Some(files),
            _ => None,
        });
        let files = files.flatten().collect();
        match (length, kind[0]) {
            (0, _) => Ok(Answer::Closed),
            (_, READY) => Ok(Answer::Ready(files)),
            (_, FAILED) => {
                let mut json = Vec::new();
                self.0.read_to_end(&mut json)?;
                Ok(Answer::Failed(serde_json::from_slice(&json)?))
            }
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

impl InitChannel {
    pub(super) fn new(socket: OwnedFd) -> Self {
        Self(File::from(socket))
    }

    pub(super) fn receive_spec(&mut self) -> io::Result<InitSpec> {
        let mut length = [0; 4];
        self.0.read_exact(&mut length)?;
        let mut json = vec![0; u32::from_le_bytes(length) as usize];
        self.0.read_exact(&mut json)?;
        Ok(serde_json::from_slice(&json)?)
    }

    /// Says that everything is prepared, hands over files, and waits for
    /// permission to start. Fails if the supervisor is gone.
    pub(super) fn wait_for_go(&mut self, files: Vec<OwnedFd>) -> io::Result<()> {
        let borrowed: Vec<BorrowedFd<'_>> = files.iter().map(AsFd::as_fd).collect();
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FILES))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !files.is_empty() && !control.push(SendAncillaryMessage::ScmRights(&borrowed)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        rustix::net::sendmsg(
            &self.0,
            &[IoSlice::new(&[READY])],
            &mut control,
            SendFlags::NOSIGNAL,
        )?;
        drop(files);
        self.0.read_exact(&mut [0])
    }

    pub(super) fn fail(&mut self, error: &InitError) -> io::Result<()> {
        let mut message = vec![FAILED];
        serde_json::to_writer(&mut message, error)?;
        self.0.write_all(&message)
    }
}
