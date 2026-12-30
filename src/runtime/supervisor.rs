//! Looks after a container from the outside, for as long as it runs.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::CWD;
use rustix::mount::OpenTreeFlags;
use rustix::pipe::PipeFlags;
use rustix::process::{Signal, WaitId, WaitIdOptions};

use super::cgroup::Cgroup;
use super::channel::{self, Answer, StartFailure, SupervisorChannel};
use super::{Context, INIT_COMMAND, InitSpec, RuntimeError};
use crate::Privilege;
use crate::sys::{self, SignalFd};

/// Signals that are passed on to the container.
const FORWARDED: [Signal; 6] = [
    Signal::HUP,
    Signal::INT,
    Signal::QUIT,
    Signal::TERM,
    Signal::USR1,
    Signal::USR2,
];
/// The kernel does not deliver SIGINT and SIGTERM to a PID 1 that has no handler
/// for them. This many requests to stop end the container anyway.
const STOP_REQUESTS: u32 = 3;
/// How long a container may live on after its terminal was closed.
const HANGUP_GRACE: Duration = Duration::from_secs(10);
/// How long to wait for a blocked output after a container was killed.
const OUTPUT_GRACE: Duration = Duration::from_secs(1);

/// Receives the signals of this process on behalf of a container.
#[derive(Debug)]
pub struct Supervisor {
    signals: SignalFd,
    /// Terminal of the user, if there is one. Watched because a program in
    /// between, such as `sudo`, may not pass on SIGHUP.
    terminal: Option<OwnedFd>,
}

impl Supervisor {
    /// From now on signals do not end this process but wait for a container. It
    /// has to be called while there is only one thread, and before anything
    /// exists that a signal must not leave behind.
    ///
    /// # Errors
    ///
    /// Fails if the kernel refuses.
    pub fn new() -> Result<Self, RuntimeError> {
        let wanted: Vec<Signal> = FORWARDED
            .into_iter()
            .filter(|signal| !sys::is_ignored(*signal))
            .collect();
        // `nohup` means that the container should survive the terminal.
        let terminal = if wanted.contains(&Signal::HUP) {
            let candidates = [
                rustix::stdio::stdin(),
                rustix::stdio::stdout(),
                rustix::stdio::stderr(),
            ];
            candidates
                .into_iter()
                .find(|fd| rustix::termios::isatty(fd))
                .map(|fd| fd.try_clone_to_owned())
                .transpose()
                .context("open the terminal")?
        } else {
            None
        };
        Ok(Self {
            signals: SignalFd::new(&wanted).context("receive signals")?,
            terminal,
        })
    }

    /// Creates the processes and file systems of a container, up to the point
    /// where only its command is missing. Has to be called from the main thread,
    /// because the container ends together with the calling thread.
    ///
    /// # Errors
    ///
    /// Fails if the container could not be prepared. Nothing is left running
    /// then.
    pub fn prepare(&self, id: &str, spec: &InitSpec) -> Result<Prepared<'_>, RuntimeError> {
        let cgroup = match spec.privilege {
            Privilege::Root => Some(Cgroup::create(id)?),
            Privilege::Unprivileged => None,
        };
        let pipe = || rustix::pipe::pipe_with(PipeFlags::CLOEXEC).context("create a pipe");
        let (output, their_output) = pipe()?;
        let (errors, their_errors) = pipe()?;
        let (input, their_input) = if spec.stdin {
            let (theirs, ours) = pipe()?;
            (Some(ours), theirs)
        } else {
            let null = File::open("/dev/null").context("open /dev/null")?;
            (None, null.into())
        };
        let (mut channel, their_channel) = channel::pair().context("create a socket")?;
        let exe = own_executable().context("open the rocker executable")?;
        let argv = ["rocker", INIT_COMMAND].map(|text| CString::new(text).unwrap_or_default());

        let pidfd = sys::spawn(&sys::Spawn {
            exe: exe.as_fd(),
            argv: &argv,
            stdio: [
                their_input.as_fd(),
                their_output.as_fd(),
                their_errors.as_fd(),
            ],
            channel: their_channel.as_fd(),
            cgroup: cgroup.as_ref().map(AsFd::as_fd),
        })
        .context("create the container process")?;
        let process = Process {
            pidfd,
            cgroup,
            reaped: false,
        };
        // As long as these are open here, nobody would notice the end of the
        // container.
        drop((their_input, their_output, their_errors, their_channel));

        // A failure to send means that init is gone, which the answer tells too.
        let _ = channel.send_spec(spec);
        match channel.answer().context("prepare the container")? {
            Answer::Ready => {}
            Answer::Failed(error) => {
                return Err(RuntimeError::Start {
                    kind: error.kind,
                    message: error.message(),
                });
            }
            Answer::Closed => {
                return Err(RuntimeError::Start {
                    kind: StartFailure::Setup,
                    message: "the container process stopped before it was ready".to_owned(),
                });
            }
        }
        Ok(Prepared {
            supervisor: self,
            process,
            channel,
            input,
            output,
            errors,
        })
    }
}

/// A container that waits for its command to be started. Dropping it ends the
/// container.
#[derive(Debug)]
pub struct Prepared<'a> {
    supervisor: &'a Supervisor,
    process: Process,
    channel: SupervisorChannel,
    /// Our ends of the pipes of the container.
    input: Option<OwnedFd>,
    output: OwnedFd,
    errors: OwnedFd,
}

impl<'a> Prepared<'a> {
    /// Starts the command.
    ///
    /// # Errors
    ///
    /// Fails if the command cannot be executed. Nothing is left running then.
    pub fn start(mut self) -> Result<Running<'a>, RuntimeError> {
        let _ = self.channel.send_go();
        if let Answer::Failed(error) = self.channel.answer().context("start the command")? {
            return Err(RuntimeError::Start {
                kind: error.kind,
                message: error.message(),
            });
        }

        let (done, finished) = mpsc::channel();
        if let Some(input) = self.input {
            let source = clone(rustix::stdio::stdin())?;
            // Not waited for: it may be blocked until the user types something.
            thread::spawn(move || copy(source, input));
        }
        for (source, target) in [
            (self.output, clone(rustix::stdio::stdout())?),
            (self.errors, clone(rustix::stdio::stderr())?),
        ] {
            let done: Sender<()> = done.clone();
            thread::spawn(move || {
                copy(source, target);
                let _ = done.send(());
            });
        }
        Ok(Running {
            supervisor: self.supervisor,
            process: self.process,
            output: finished,
        })
    }
}

/// A read-only view of this program. A container can reach the program that
/// started it through `/proc`, and would otherwise be able to overwrite it.
fn own_executable() -> io::Result<OwnedFd> {
    let exe = rustix::mount::open_tree(
        CWD,
        "/proc/self/exe",
        OpenTreeFlags::OPEN_TREE_CLONE | OpenTreeFlags::OPEN_TREE_CLOEXEC,
    )?;
    sys::set_read_only(exe.as_fd())?;
    Ok(exe)
}

fn clone(fd: BorrowedFd<'_>) -> Result<OwnedFd, RuntimeError> {
    fd.try_clone_to_owned().context("open the standard streams")
}

/// Copies until one side is closed. Closing the other side then tells the
/// container, for example when the output goes to `head`.
fn copy(source: OwnedFd, target: OwnedFd) {
    let (mut source, mut target) = (File::from(source), File::from(target));
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match source.read(&mut buffer) {
            Ok(0) => return,
            Ok(length) => {
                if target.write_all(&buffer[..length]).is_err() {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// The main process of a container and everything it has started.
#[derive(Debug)]
struct Process {
    pidfd: OwnedFd,
    cgroup: Option<Cgroup>,
    reaped: bool,
}

impl Process {
    fn signal(&self, signal: Signal) {
        // Fails only if the process has ended, which is noticed elsewhere.
        let _ = rustix::process::pidfd_send_signal(&self.pidfd, signal);
    }

    fn kill(&self) {
        // The kernel kills the whole PID namespace together with its PID 1. The
        // cgroup would also catch processes that escaped from it.
        self.signal(Signal::KILL);
        if let Some(cgroup) = &self.cgroup {
            let _ = cgroup.kill();
        }
    }

    /// Exit code of a process that has ended.
    fn reap(&mut self) -> Result<u8, RuntimeError> {
        let status = loop {
            let id = WaitId::PidFd(self.pidfd.as_fd());
            match rustix::process::waitid(id, WaitIdOptions::EXITED) {
                Err(rustix::io::Errno::INTR) => {}
                result => break result.context("wait for the container")?,
            }
        };
        self.reaped = true;
        let status = status.as_ref();
        let code = match status.and_then(|status| status.terminating_signal()) {
            Some(signal) => 128 + signal,
            None => status
                .and_then(|status| status.exit_status())
                .unwrap_or(255),
        };
        Ok(u8::try_from(code).unwrap_or(255))
    }

    fn clean_up(&mut self) -> Result<(), RuntimeError> {
        if !self.reaped {
            self.kill();
            self.reap()?;
        }
        match &mut self.cgroup {
            Some(cgroup) => cgroup.remove(),
            None => Ok(()),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.clean_up();
        }
    }
}

/// A container whose command has been started. Dropping it ends the container.
#[derive(Debug)]
pub struct Running<'a> {
    supervisor: &'a Supervisor,
    process: Process,
    /// Gets one message for each output stream that has ended.
    output: Receiver<()>,
}

impl Running<'_> {
    /// Waits until the container has ended and its output is written. Returns
    /// the exit code, or 128 plus the number of the signal that ended it.
    ///
    /// # Errors
    ///
    /// Fails if the container cannot be watched any longer.
    pub fn wait(&mut self) -> Result<u8, RuntimeError> {
        let supervisor = self.supervisor;
        let mut terminal = supervisor.terminal.as_ref();
        let mut stop_requests = 0;
        let mut kill_at: Option<Instant> = None;
        let mut killed = false;
        loop {
            let mut fds = vec![
                PollFd::new(&self.process.pidfd, PollFlags::IN),
                PollFd::new(&supervisor.signals, PollFlags::IN),
            ];
            // Asks for nothing, but a hangup is always reported.
            fds.extend(terminal.map(|fd| PollFd::new(fd, PollFlags::empty())));
            let timeout = kill_at.map(|at| {
                // Rounded up, so that the time has passed after waking up.
                let left = at.saturating_duration_since(Instant::now());
                let left = left + Duration::from_millis(1);
                Timespec {
                    tv_sec: left.as_secs().try_into().unwrap_or(i64::MAX),
                    tv_nsec: left.subsec_nanos().into(),
                }
            });
            match rustix::event::poll(&mut fds, timeout.as_ref()) {
                Err(rustix::io::Errno::INTR) => continue,
                result => result.context("wait for the container")?,
            };
            let events: Vec<PollFlags> = fds.iter().map(PollFd::revents).collect();

            if !events[0].is_empty() {
                break;
            }
            let mut hung_up = false;
            while let Some(signal) = supervisor.signals.next().context("receive signals")? {
                match signal {
                    Signal::HUP => hung_up = true,
                    Signal::INT | Signal::TERM => {
                        stop_requests += 1;
                        if stop_requests >= STOP_REQUESTS {
                            kill_at = Some(Instant::now());
                        } else {
                            self.process.signal(signal);
                        }
                    }
                    other => self.process.signal(other),
                }
            }
            if events.get(2).is_some_and(|events| !events.is_empty()) {
                terminal = None;
                hung_up = true;
            }
            if hung_up {
                self.process.signal(Signal::HUP);
                kill_at.get_or_insert_with(|| Instant::now() + HANGUP_GRACE);
            }
            if kill_at.is_some_and(|at| at <= Instant::now()) {
                self.process.kill();
                killed = true;
                kill_at = None;
            }
        }

        let code = self.process.reap()?;
        // Everything in the container is dead, so both streams end by themselves
        // unless the reader on this side is stuck.
        for _ in 0..2 {
            if killed {
                let _ = self.output.recv_timeout(OUTPUT_GRACE);
            } else {
                let _ = self.output.recv();
            }
        }
        Ok(code)
    }

    /// Removes what the container needed while it was running. Ends it first if
    /// it is still running.
    ///
    /// # Errors
    ///
    /// Fails if something could not be removed. The container is not running
    /// anymore even then, unless the kernel cannot end it.
    pub fn clean_up(mut self) -> Result<(), RuntimeError> {
        self.process.clean_up()
    }
}
