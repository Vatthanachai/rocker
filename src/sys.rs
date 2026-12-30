//! System calls that `rustix` does not offer as safe functions. This is the only
//! module with `unsafe` code.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_int};
use std::fs::File;
use std::io::{self, Read};
use std::mem::MaybeUninit;
use std::net::Ipv4Addr;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;

use rustix::process::Signal;

/// Where a new init finds its end of the control socket.
pub(crate) const CHANNEL_FD: RawFd = 3;

fn check(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// What a new init gets from its supervisor.
pub(crate) struct Spawn<'a> {
    /// Program to run.
    pub exe: BorrowedFd<'a>,
    pub argv: &'a [CString],
    pub stdio: [BorrowedFd<'a>; 3],
    /// Becomes [`CHANNEL_FD`].
    pub channel: BorrowedFd<'a>,
    /// Cgroup directory to start in.
    pub cgroup: Option<BorrowedFd<'a>>,
}

/// Starts a program as PID 1 of new namespaces and returns its pidfd.
///
/// It has to be called from a thread that lives as long as the container,
/// because the kernel sends the parent death signal when that thread ends.
pub(crate) fn spawn(spawn: &Spawn<'_>) -> io::Result<OwnedFd> {
    // Numbers above the targets, so that no dup2 overwrites a later source.
    let raise = |fd: BorrowedFd<'_>| rustix::io::fcntl_dupfd_cloexec(fd, 10);
    let exe = raise(spawn.exe)?;
    let sources = [
        raise(spawn.stdio[0])?,
        raise(spawn.stdio[1])?,
        raise(spawn.stdio[2])?,
        raise(spawn.channel)?,
    ];
    let argv = pointers(spawn.argv);
    let environment = [ptr::null::<libc::c_char>()];

    let mut pidfd: c_int = -1;
    // SAFETY: all fields are integers, for which zero is a valid value.
    let mut args: libc::clone_args = unsafe { MaybeUninit::zeroed().assume_init() };
    args.flags = (libc::CLONE_NEWPID
        | libc::CLONE_NEWNS
        | libc::CLONE_NEWUTS
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWNET
        | libc::CLONE_PIDFD) as u64;
    args.pidfd = &raw mut pidfd as u64;
    args.exit_signal = libc::SIGCHLD as u64;
    if let Some(cgroup) = &spawn.cgroup {
        args.flags |= libc::CLONE_INTO_CGROUP;
        args.cgroup = cgroup.as_raw_fd() as u64;
    }

    // SAFETY: `args` is valid for its size and `pidfd` outlives the call. There
    // is no CLONE_VM, so the child works on a copy of this memory. Other threads
    // do not exist in the child and may have held locks, so until it is replaced
    // it only makes system calls that are async-signal-safe and allocates
    // nothing; every pointer it uses was prepared above.
    let pid = unsafe {
        let pid = libc::syscall(
            libc::SYS_clone3,
            &raw mut args,
            size_of::<libc::clone_args>(),
        );
        if pid == 0 {
            for (target, source) in sources.iter().enumerate() {
                if libc::dup2(source.as_raw_fd(), target as c_int) < 0 {
                    libc::_exit(125);
                }
            }
            libc::execveat(
                exe.as_raw_fd(),
                c"".as_ptr(),
                argv.as_ptr().cast(),
                environment.as_ptr().cast(),
                libc::AT_EMPTY_PATH,
            );
            libc::_exit(125);
        }
        pid
    };
    check(pid)?;
    // SAFETY: the kernel has just created this descriptor for us.
    Ok(unsafe { OwnedFd::from_raw_fd(pidfd) })
}

/// Array of pointers as C expects it, ending with null.
fn pointers(strings: &[CString]) -> Vec<*const libc::c_char> {
    strings
        .iter()
        .map(|string| string.as_ptr())
        .chain([ptr::null()])
        .collect()
}

/// Takes the control socket passed by [`spawn`]. Returns `None` if there is no
/// socket, which means that a user has started the internal command.
///
/// # Safety
///
/// May be called once, before anything else opens a file.
pub(crate) unsafe fn take_channel() -> Option<OwnedFd> {
    // SAFETY: the descriptor is only borrowed for the check.
    let borrowed = unsafe {
        if libc::fcntl(CHANNEL_FD, libc::F_GETFD) < 0 {
            return None;
        }
        BorrowedFd::borrow_raw(CHANNEL_FD)
    };
    let stat = rustix::fs::fstat(borrowed).ok()?;
    if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::Socket {
        return None;
    }
    // SAFETY: it is open, and by contract nobody else owns it.
    Some(unsafe { OwnedFd::from_raw_fd(CHANNEL_FD) })
}

/// Replaces this process. Only returns if that failed. Unlike the functions of
/// the C library it never falls back to a shell.
pub(crate) fn exec(path: &CStr, argv: &[CString], environment: &[CString]) -> io::Error {
    let (argv, environment) = (pointers(argv), pointers(environment));
    // SAFETY: both arrays end with null and point to strings that outlive the
    // call.
    unsafe { libc::execve(path.as_ptr(), argv.as_ptr(), environment.as_ptr()) };
    io::Error::last_os_error()
}

/// Marks every descriptor from `first` on to be closed on exec.
pub(crate) fn close_on_exec_from(first: RawFd) -> io::Result<()> {
    // SAFETY: this only sets a flag; no descriptor is closed now.
    let result = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    check(result).map(drop)
}

/// Moves this process into a new cgroup namespace, rooted at its cgroup.
pub(crate) fn unshare_cgroup() -> io::Result<()> {
    // SAFETY: only CLONE_FILES could affect memory safety, by invalidating
    // descriptors of other threads.
    check(unsafe { libc::unshare(libc::CLONE_NEWCGROUP) }.into()).map(drop)
}

/// Makes a mount read-only that is not attached yet.
pub(crate) fn set_read_only(mount: BorrowedFd<'_>) -> io::Result<()> {
    let attributes = libc::mount_attr {
        attr_set: libc::MOUNT_ATTR_RDONLY,
        attr_clr: 0,
        propagation: 0,
        userns_fd: 0,
    };
    // SAFETY: the path and `attributes` are valid for the duration of the call,
    // which only reads them.
    let result = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            mount.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            &raw const attributes,
            size_of::<libc::mount_attr>(),
        )
    };
    check(result).map(drop)
}

/// Turns a descriptor of `/dev/net/tun` into the other side of a new interface
/// that carries bare IP packets.
pub(crate) fn create_tun(device: &OwnedFd, name: &str) -> io::Result<()> {
    // SAFETY: all fields are integers or pointers, for which zero is valid.
    let mut request: libc::ifreq = unsafe { MaybeUninit::zeroed().assume_init() };
    // The last byte stays zero.
    if name.len() >= request.ifr_name.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for (target, byte) in request.ifr_name.iter_mut().zip(name.bytes()) {
        *target = byte as libc::c_char;
    }
    request.ifr_ifru.ifru_flags = (libc::IFF_TUN | libc::IFF_NO_PI) as libc::c_short;
    // SAFETY: the kernel reads and writes no more than an `ifreq`, and this
    // request uses none of its pointers.
    let result = unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            libc::TUNSETIFF as libc::Ioctl,
            &raw mut request,
        )
    };
    check(result.into()).map(drop)
}

/// Address and mask of the networks that only this host itself can reach.
pub(crate) fn loopback_networks() -> io::Result<Vec<(Ipv4Addr, Ipv4Addr)>> {
    let mut list = ptr::null_mut();
    // SAFETY: on success `list` is a linked list that is ours until freed.
    check(unsafe { libc::getifaddrs(&raw mut list) }.into())?;
    let mut networks = Vec::new();
    let mut next = list;
    // SAFETY: every entry and the addresses it points to are valid until the
    // list is freed, which happens after the last use. An address has the type
    // that its family says.
    unsafe {
        while let Some(entry) = next.as_ref() {
            next = entry.ifa_next;
            if entry.ifa_flags & libc::IFF_LOOPBACK as libc::c_uint == 0 {
                continue;
            }
            let read = |address: *const libc::sockaddr| {
                let family = address.as_ref()?.sa_family;
                (family == libc::AF_INET as libc::sa_family_t).then(|| {
                    let address = address.cast::<libc::sockaddr_in>().read_unaligned();
                    Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr))
                })
            };
            if let Some(address) = read(entry.ifa_addr) {
                let mask = read(entry.ifa_netmask).unwrap_or(Ipv4Addr::BROADCAST);
                networks.push((address, mask));
            }
        }
        libc::freeifaddrs(list);
    }
    Ok(networks)
}

/// Undoes what the Rust runtime and the supervisor did to signals, because both
/// ignored and blocked signals survive exec.
pub(crate) fn reset_signals() {
    for signal in 1..=64 {
        // SAFETY: SIG_DFL is always a valid handler. The signals that cannot be
        // changed are refused, which is harmless.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
    let empty = signal_set(&[]);
    // SAFETY: the set is initialized; the old one is not asked for.
    unsafe { libc::sigprocmask(libc::SIG_SETMASK, &raw const empty, ptr::null_mut()) };
}

fn signal_set(signals: &[Signal]) -> libc::sigset_t {
    let mut set = MaybeUninit::uninit();
    // SAFETY: sigemptyset initializes the set, and sigaddset fails for numbers
    // that are not signals.
    unsafe {
        libc::sigemptyset(set.as_mut_ptr());
        for signal in signals {
            libc::sigaddset(set.as_mut_ptr(), signal.as_raw());
        }
        set.assume_init()
    }
}

/// Whether a signal is ignored, as `nohup` does for SIGHUP.
pub(crate) fn is_ignored(signal: Signal) -> bool {
    let mut action = MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: a null new action only asks for the current one, which is written
    // to `action`. All-zero is a valid value should the call fail.
    unsafe {
        libc::sigaction(signal.as_raw(), ptr::null(), action.as_mut_ptr());
        action.assume_init().sa_sigaction == libc::SIG_IGN
    }
}

/// Signals that arrive as data instead of interrupting the process.
#[derive(Debug)]
pub(crate) struct SignalFd(File);

impl SignalFd {
    /// Redirects signals of this thread and of threads it starts later. This has
    /// to happen while there is only one thread, and stays until the process
    /// ends.
    pub(crate) fn new(signals: &[Signal]) -> io::Result<Self> {
        let set = signal_set(signals);
        // SAFETY: the set is initialized, and the returned descriptor is new.
        unsafe {
            let error = libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, ptr::null_mut());
            if error != 0 {
                return Err(io::Error::from_raw_os_error(error));
            }
            let fd = libc::signalfd(-1, &raw const set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            check(fd.into())?;
            Ok(Self(File::from(OwnedFd::from_raw_fd(fd))))
        }
    }

    /// The next signal, if one has arrived.
    pub(crate) fn next(&self) -> io::Result<Option<Signal>> {
        let mut info = [0_u8; size_of::<libc::signalfd_siginfo>()];
        match (&self.0).read(&mut info) {
            Ok(_) => {
                // `ssi_signo` is the first field.
                let number = u32::from_ne_bytes([info[0], info[1], info[2], info[3]]);
                Ok(Signal::from_named_raw(number as i32))
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl AsFd for SignalFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
