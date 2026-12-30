//! Plays the terminal of a user.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags};
use rustix::pty::OpenptFlags;
use rustix::termios::{Termios, Winsize};

use super::container::Rocker;

/// A command that runs in a terminal of its own.
pub struct Session {
    pub child: Child,
    /// What the user sees and types on. `None` after the window was closed.
    window: Option<File>,
    /// Keeps the terminal alive after the command, like a shell would.
    terminal: OwnedFd,
    /// Attributes before the command was started.
    pub original: Termios,
    seen: Arc<Mutex<String>>,
    closing: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl Session {
    /// The command is in the foreground of its terminal, as if typed by a user.
    pub fn start(rocker: &Rocker, args: &[&str]) -> Self {
        Self::with(rocker, args, Command::new("setsid").arg("--ctty"))
    }

    /// The command can use the terminal, but gets no signals from it.
    pub fn start_without_signals(rocker: &Rocker, args: &[&str]) -> Self {
        Self::with(rocker, args, &mut Command::new("env"))
    }

    fn with(rocker: &Rocker, args: &[&str], command: &mut Command) -> Self {
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
        let window = rustix::pty::openpt(flags).unwrap();
        rustix::pty::unlockpt(&window).unwrap();
        let terminal = rustix::pty::ioctl_tiocgptpeer(&window, flags).unwrap();
        resize(&window, 30, 100);

        let inner = rocker.command(args);
        command.arg(inner.get_program()).args(inner.get_args());
        for (name, value) in inner.get_envs() {
            command.env(name, value.unwrap());
        }
        let original = rustix::termios::tcgetattr(&terminal).unwrap();
        let stdio = || terminal.try_clone().unwrap();
        let child = command
            .stdin(stdio())
            .stdout(stdio())
            .stderr(stdio())
            .spawn()
            .unwrap();

        let window = File::from(window);
        let mut reader = window.try_clone().unwrap();
        let seen = Arc::new(Mutex::new(String::new()));
        let output = Arc::clone(&seen);
        let closing = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&closing);
        let reader = thread::spawn(move || {
            let mut buffer = [0; 4096];
            let pause = rustix::event::Timespec {
                tv_sec: 0,
                tv_nsec: 50_000_000,
            };
            while !stop.load(Ordering::SeqCst) {
                let ready = {
                    let mut fds = [PollFd::new(&reader, PollFlags::IN)];
                    rustix::event::poll(&mut fds, Some(&pause)).unwrap()
                };
                if ready == 0 {
                    continue;
                }
                let Ok(length @ 1..) = reader.read(&mut buffer) else {
                    return;
                };
                let text = String::from_utf8_lossy(&buffer[..length]);
                output.lock().unwrap().push_str(&text);
            }
        });
        Self {
            child,
            window: Some(window),
            terminal,
            original,
            seen,
            closing,
            reader: Some(reader),
        }
    }

    /// Closes the window, which hangs up the terminal.
    pub fn close(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        // The reader has the window open as well.
        self.reader.take().unwrap().join().unwrap();
        self.window = None;
    }

    pub fn type_text(&self, text: &str) {
        self.window
            .as_ref()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    pub fn resize(&self, rows: u16, columns: u16) {
        resize(self.window.as_ref().unwrap(), rows, columns);
    }

    pub fn attributes(&self) -> Termios {
        rustix::termios::tcgetattr(&self.terminal).unwrap()
    }

    /// Waits until the text appears and forgets everything up to it.
    #[track_caller]
    pub fn expect(&self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            {
                let mut seen = self.seen.lock().unwrap();
                if let Some(start) = seen.find(text) {
                    seen.drain(..start + text.len());
                    return;
                }
                assert!(Instant::now() < deadline, "no {text:?} in {seen:?}");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[track_caller]
    pub fn wait(&mut self, limit: Duration) -> Option<i32> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(Instant::now() < deadline, "still running after {limit:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn resize(window: impl AsFd, rows: u16, columns: u16) {
    let size = Winsize {
        ws_row: rows,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    rustix::termios::tcsetwinsize(window, size).unwrap();
}
