//! Looks after a container from the outside, for as long as it runs.

use std::cell::Cell;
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
use super::network::Network;
use super::terminal::{self, RawMode};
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
    /// Terminal of the user, if there is one.
    terminal: Option<OwnedFd>,
    /// Whether the container ends when the terminal is closed.
    follows_terminal: bool,
    policy: StopPolicy,
    /// First signal that asked to stop, with [`StopPolicy::Immediate`].
    stopped_by: Cell<Option<Signal>>,
}

/// What a request to stop means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopPolicy {
    /// The container decides, unless it is asked too often.
    Forward,
    /// The container is killed.
    Immediate,
}

impl Supervisor {
    /// From now on signals do not end this process but wait for a container. It
    /// has to be called while there is only one thread, and before anything
    /// exists that a signal must not leave behind.
    ///
    /// # Errors
    ///
    /// Fails if the kernel refuses.
    pub fn new(policy: StopPolicy) -> Result<Self, RuntimeError> {
        let wanted: Vec<Signal> = FORWARDED
            .into_iter()
            .filter(|signal| !sys::is_ignored(*signal))
            .chain([Signal::WINCH])
            .collect();
        Ok(Self {
            // `nohup` means that the container should survive the terminal.
            follows_terminal: wanted.contains(&Signal::HUP),
            signals: SignalFd::new(&wanted).context("receive signals")?,
            terminal: terminal::find().context("open the terminal")?,
            policy,
            stopped_by: Cell::new(None),
        })
    }

    /// The first signal that asked to stop, even if no container was running.
    /// Only for [`StopPolicy::Immediate`].
    ///
    /// # Errors
    ///
    /// Fails if signals cannot be received.
    pub fn stopped_by(&self) -> Result<Option<Signal>, RuntimeError> {
        while let Some(signal) = self.signals.next().context("receive signals")? {
            self.note_stop(signal);
        }
        Ok(self.stopped_by.get())
    }

    /// Whether the signal ends the container right away.
    fn note_stop(&self, signal: Signal) -> bool {
        let stops = self.policy == StopPolicy::Immediate
            && matches!(
                signal,
                Signal::HUP | Signal::INT | Signal::QUIT | Signal::TERM
            );
        if stops && self.stopped_by.get().is_none() {
            self.stopped_by.set(Some(signal));
        }
        stops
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
        check_terminal(spec.stdin, spec.tty)?;
        let cgroup = match spec.privilege {
            Privilege::Root => Some(Cgroup::create(id)?),
            Privilege::Unprivileged => None,
        };
        let (streams, theirs) = Streams::create(spec)?;
        let (mut channel, their_channel) = channel::pair().context("create a socket")?;
        let exe = own_executable().context("open the rocker executable")?;
        let argv = ["rocker", INIT_COMMAND].map(|text| CString::new(text).unwrap_or_default());

        let pidfd = sys::spawn(&sys::Spawn {
            exe: exe.as_fd(),
            argv: &argv,
            stdio: [theirs[0].as_fd(), theirs[1].as_fd(), theirs[2].as_fd()],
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
        drop((theirs, their_channel));

        // A failure to send means that init is gone, which the answer tells too.
        let _ = channel.send_spec(spec);
        let mut files = match channel.answer().context("prepare the container")? {
            Answer::Ready(files) => files.into_iter(),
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
        };
        // Changing files needs no network. Otherwise its interface comes first.
        let interface = files.next().filter(|_| spec.files.is_none());
        let network = interface
            .map(|interface| Network::start(interface, network_failed))
            .transpose()
            .context("start the network")?;
        let streams = match files.next() {
            None => streams,
            Some(controller) => {
                // Known to the command from its very first moment.
                if let Some(terminal) = &self.terminal {
                    terminal::copy_size(terminal, &controller);
                }
                Streams::Terminal {
                    controller,
                    input: spec.stdin,
                }
            }
        };
        Ok(Prepared {
            supervisor: self,
            process,
            network,
            channel,
            streams,
            changes_files: spec.files.is_some(),
        })
    }
}

/// Our side of stdin, stdout and stderr of a container.
#[derive(Debug)]
enum Streams {
    Pipes {
        input: Option<OwnedFd>,
        output: OwnedFd,
        errors: OwnedFd,
    },
    Terminal {
        controller: OwnedFd,
        /// Whether to pass on what the user types.
        input: bool,
    },
}

impl Streams {
    /// Returns our side and the side of the container. A terminal is created by
    /// the container itself, so until then this only makes pipes.
    fn create(spec: &InitSpec) -> Result<(Self, [OwnedFd; 3]), RuntimeError> {
        let pipe = || rustix::pipe::pipe_with(PipeFlags::CLOEXEC).context("create a pipe");
        let (output, their_output) = pipe()?;
        let (errors, their_errors) = pipe()?;
        let (input, their_input) = if spec.stdin && !spec.tty {
            let (theirs, ours) = pipe()?;
            (Some(ours), theirs)
        } else {
            let null = File::open("/dev/null").context("open /dev/null")?;
            (None, null.into())
        };
        let ours = Self::Pipes {
            input,
            output,
            errors,
        };
        Ok((ours, [their_input, their_output, their_errors]))
    }
}

/// A container that waits for its command to be started. Dropping it ends the
/// container.
#[derive(Debug)]
pub struct Prepared<'a> {
    supervisor: &'a Supervisor,
    process: Process,
    network: Option<Network>,
    channel: SupervisorChannel,
    streams: Streams,
    changes_files: bool,
}

impl<'a> Prepared<'a> {
    /// Starts the command.
    ///
    /// # Errors
    ///
    /// Fails if the command cannot be executed. Nothing is left running then.
    pub fn start(mut self) -> Result<Running<'a>, RuntimeError> {
        let _ = self.channel.send_go();
        // Changing files takes time, in which signals must be noticed.
        let report = if self.changes_files {
            Some(self.channel)
        } else {
            check(self.channel.answer().context("start the command")?)?;
            None
        };

        let (raw_mode, input, outputs, controller) = match self.streams {
            Streams::Pipes {
                input,
                output,
                errors,
            } => {
                let outputs = vec![
                    (output, clone(rustix::stdio::stdout())?),
                    (errors, clone(rustix::stdio::stderr())?),
                ];
                (None, input, outputs, None)
            }
            Streams::Terminal { controller, input } => {
                let raw_mode = if input {
                    let terminal = clone(rustix::stdio::stdin())?;
                    Some(RawMode::enable(terminal).context("prepare the terminal")?)
                } else {
                    None
                };
                let input = input.then(|| clone(controller.as_fd())).transpose()?;
                let output = clone(controller.as_fd())?;
                let outputs = vec![(output, clone(rustix::stdio::stdout())?)];
                (raw_mode, input, outputs, Some(controller))
            }
        };

        if let Some(input) = input {
            let source = clone(rustix::stdio::stdin())?;
            // Not waited for: it may be blocked until the user types something.
            thread::spawn(move || copy(source, input));
        }
        let (done, finished) = mpsc::channel();
        let (unwritable, notify) =
            rustix::pipe::pipe_with(PipeFlags::CLOEXEC).context("create a pipe")?;
        let open_outputs = outputs.len();
        for (source, target) in outputs {
            let done: Sender<()> = done.clone();
            let notify = clone(notify.as_fd())?;
            thread::spawn(move || {
                if copy(source, target) == CopyEnd::TargetClosed {
                    let _ = rustix::io::write(&notify, &[0]);
                }
                let _ = done.send(());
            });
        }
        Ok(Running {
            supervisor: self.supervisor,
            process: self.process,
            network: self.network,
            raw_mode,
            // A pipe is closed together with its reader, which tells the
            // container. Its terminal stays open, so it has to be told.
            unwritable: controller.is_some().then_some(unwritable),
            controller,
            open_outputs,
            finished,
            report,
        })
    }
}

/// Said right away and not at the end, because the user may wait for something
/// that will never come.
fn network_failed(reason: &str) {
    eprintln!("rocker: warning: the network of the container has stopped: {reason}");
}

fn check(answer: Answer) -> Result<(), RuntimeError> {
    match answer {
        Answer::Failed(error) => Err(RuntimeError::Start {
            kind: error.kind,
            message: error.message(),
        }),
        _ => Ok(()),
    }
}

/// Checks that a container with this input can use the terminal of the user.
///
/// # Errors
///
/// Fails if it needs a terminal to read from and stdin is none.
pub fn check_terminal(stdin: bool, tty: bool) -> Result<(), RuntimeError> {
    if stdin && tty && !rustix::termios::isatty(rustix::stdio::stdin()) {
        return Err(RuntimeError::NoTerminal);
    }
    Ok(())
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
fn copy(source: OwnedFd, target: OwnedFd) -> CopyEnd {
    let (mut source, mut target) = (File::from(source), File::from(target));
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match source.read(&mut buffer) {
            Ok(0) => return CopyEnd::SourceClosed,
            Ok(length) => {
                if target.write_all(&buffer[..length]).is_err() {
                    return CopyEnd::TargetClosed;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // This is how a terminal reports that nobody uses it anymore.
            Err(_) => return CopyEnd::SourceClosed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyEnd {
    SourceClosed,
    TargetClosed,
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
    /// Works in the background until the container has ended.
    network: Option<Network>,
    /// Set while the terminal of the user is in raw mode.
    raw_mode: Option<RawMode>,
    /// Controlling side of the terminal of the container.
    controller: Option<OwnedFd>,
    /// Becomes readable when the output of that terminal cannot be written.
    unwritable: Option<OwnedFd>,
    open_outputs: usize,
    /// Gets one message for each output stream that has ended.
    finished: Receiver<()>,
    /// Tells what went wrong when changing files.
    report: Option<SupervisorChannel>,
}

impl Running<'_> {
    /// Waits until the container has ended and its output is written. Returns
    /// the exit code, or 128 plus the number of the signal that ended it.
    ///
    /// # Errors
    ///
    /// Fails if the container cannot be watched any longer, or if it should
    /// change files and could not.
    pub fn wait(&mut self) -> Result<u8, RuntimeError> {
        let supervisor = self.supervisor;
        let terminal = supervisor.terminal.as_ref();
        // Watched because a program in between, such as `sudo`, may not pass on
        // SIGHUP.
        let mut watched = terminal.filter(|_| supervisor.follows_terminal);
        let mut unwritable = self.unwritable.take();
        let mut stop_requests = 0;
        let mut kill_at: Option<Instant> = None;
        let mut killed = false;
        loop {
            let mut fds = vec![
                PollFd::new(&self.process.pidfd, PollFlags::IN),
                PollFd::new(&supervisor.signals, PollFlags::IN),
            ];
            // Asks for nothing, but a hangup is always reported.
            let nothing = PollFlags::empty();
            fds.extend(watched.map(|fd| PollFd::new(fd, nothing)));
            fds.extend(unwritable.iter().map(|fd| PollFd::new(fd, PollFlags::IN)));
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
                if supervisor.note_stop(signal) {
                    kill_at = Some(Instant::now());
                    continue;
                }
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
                    Signal::WINCH => {
                        if let (Some(from), Some(to)) = (terminal, &self.controller) {
                            terminal::copy_size(from, to);
                        }
                    }
                    other => self.process.signal(other),
                }
            }
            let mut extra = events[2..].iter();
            if watched.is_some() && extra.next().is_some_and(|events| !events.is_empty()) {
                watched = None;
                hung_up = true;
            }
            if let Some(events) = extra.next().filter(|events| !events.is_empty()) {
                // Closed without data if the container has given up its terminal.
                hung_up |= events.contains(PollFlags::IN);
                unwritable = None;
            }
            if hung_up && supervisor.note_stop(Signal::HUP) {
                kill_at = Some(Instant::now());
            } else if hung_up {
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
        // Everything in the container is dead, so the streams end by themselves
        // unless the reader on this side is stuck.
        for _ in 0..self.open_outputs {
            if killed {
                let _ = self.finished.recv_timeout(OUTPUT_GRACE);
            } else {
                let _ = self.finished.recv();
            }
        }
        self.raw_mode = None;
        if let Some(mut report) = self.report.take() {
            check(report.answer().context("change files")?)?;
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
        let result = self.process.clean_up();
        self.network = None;
        result
    }
}
