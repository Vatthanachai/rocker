//! PID 1 of a container, until it becomes the command of the user.

use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::Path;
use std::process::ExitCode;

use rustix::fs::Mode;
use rustix::process::{Gid, Signal, Uid};
use rustix::pty::OpenptFlags;
use rustix::thread::{CapabilitySet, CapabilitySets};

use super::channel::{InitChannel, InitError, StartFailure};
use super::files::{FileTask, Worker};
use super::user::{self, User};
use super::{InitSpec, network, rootfs};
use crate::{Privilege, sys};

/// What root may do in a container: the default of Docker without `MKNOD`,
/// which would give access to the disks of the host.
const CAPABILITIES: CapabilitySet = CapabilitySet::AUDIT_WRITE
    .union(CapabilitySet::CHOWN)
    .union(CapabilitySet::DAC_OVERRIDE)
    .union(CapabilitySet::FOWNER)
    .union(CapabilitySet::FSETID)
    .union(CapabilitySet::KILL)
    .union(CapabilitySet::NET_BIND_SERVICE)
    .union(CapabilitySet::NET_RAW)
    .union(CapabilitySet::SETFCAP)
    .union(CapabilitySet::SETGID)
    .union(CapabilitySet::SETPCAP)
    .union(CapabilitySet::SETUID)
    .union(CapabilitySet::SYS_CHROOT);

/// Runs init. Never returns if the command could be started.
#[allow(unsafe_code)]
pub fn main() -> ExitCode {
    // SAFETY: this is the first thing the process does.
    let Some(socket) = (unsafe { sys::take_channel() }) else {
        eprintln!("rocker: this command is only for internal use");
        return ExitCode::from(125);
    };
    let mut channel = InitChannel::new(socket);
    match start(&mut channel) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // If the supervisor is gone there is nobody left to tell.
            let _ = channel.fail(&error);
            ExitCode::from(125)
        }
    }
}

fn setup(step: &str) -> impl FnOnce(io::Error) -> InitError {
    move |error| InitError::setup(step, &error)
}

/// Only returns `Ok` after changing files, because a command replaces this
/// process.
fn start(channel: &mut InitChannel) -> Result<(), InitError> {
    sys::close_on_exec_from(sys::CHANNEL_FD).map_err(setup("close files"))?;
    let spec = channel
        .receive_spec()
        .map_err(setup("read the container configuration"))?;

    rustix::process::umask(Mode::from_raw_mode(0o022));
    rustix::process::setsid().map_err(|e| InitError::setup("start a session", &e.into()))?;
    sys::unshare_cgroup().map_err(setup("create a cgroup namespace"))?;
    rustix::system::sethostname(spec.hostname.as_bytes())
        .map_err(|e| InitError::setup("set the host name", &e.into()))?;
    if let Some(task) = &spec.files {
        return change_files(channel, &spec, task);
    }
    // Both need files of the host.
    let network = network::create_interface().map_err(setup("create the network interface"))?;
    let etc = [
        ("resolv.conf", network::resolv_conf(&host_resolver()?)),
        ("hosts", network::hosts(&spec.hostname)),
    ];
    rootfs::enter(&spec, &etc)?;
    // In the order in which the supervisor expects them.
    let mut files = vec![network];
    if spec.tty {
        files.push(open_terminal().map_err(setup("open a terminal"))?);
    }
    if !spec.stdin && !spec.tty {
        // From here and not from the host, whose device could be changed through
        // it.
        File::open("/dev/null")
            .and_then(|null| Ok(rustix::stdio::dup2_stdin(null)?))
            .map_err(setup("open /dev/null"))?;
    }

    let user = find_user(&spec.user)?;
    enter_working_dir(&spec.working_dir).map_err(setup(&format!("enter {}", spec.working_dir)))?;
    give_stdio_to(&user, &spec).map_err(setup("change the owner of the output"))?;
    drop_privileges(&user, spec.privilege).map_err(setup("drop privileges"))?;

    wait_for_go(channel, files)?;
    Err(execute(&spec, &user))
}

/// Settings of the resolver of the host. It works without any.
fn host_resolver() -> Result<String, InitError> {
    match fs::read("/etc/resolv.conf") {
        Ok(content) => Ok(String::from_utf8_lossy(&content).into_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(InitError::setup(
            "read /etc/resolv.conf of the host",
            &error,
        )),
    }
}

fn wait_for_go(channel: &mut InitChannel, files: Vec<OwnedFd>) -> Result<(), InitError> {
    // Changing the user resets this, so it has to come late.
    rustix::process::set_parent_process_death_signal(Some(Signal::KILL))
        .map_err(|e| InitError::setup("follow the supervisor", &e.into()))?;
    // Also notices a supervisor that died before the line above.
    channel
        .wait_for_go(files)
        .map_err(setup("wait for the supervisor"))
}

/// Does the work of a build step that runs no command.
fn change_files(
    channel: &mut InitChannel,
    spec: &InitSpec,
    task: &FileTask,
) -> Result<(), InitError> {
    let context = match task {
        FileTask::Copy(copy) => Some(rootfs::open_context(&copy.context)?),
        FileTask::CreateDirectory { .. } => None,
    };
    rootfs::enter_bare(spec)?;
    let owner = find_user(task.owner())?;
    let root = find_user("0:0")?;
    drop_privileges(&root, spec.privilege).map_err(setup("drop privileges"))?;
    wait_for_go(channel, Vec::new())?;
    let worker = Worker {
        uid: owner.uid,
        gid: owner.gid,
        privilege: spec.privilege,
        context,
    };
    worker
        .perform(task)
        .map_err(|error| InitError::setup(error.action, &error.source))
}

/// Creates a terminal of the container, makes it the one of this session and
/// returns its controlling side.
fn open_terminal() -> io::Result<OwnedFd> {
    let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
    let controller = rustix::pty::openpt(flags)?;
    rustix::pty::unlockpt(&controller)?;
    let terminal = rustix::pty::ioctl_tiocgptpeer(&controller, flags)?;
    rustix::process::ioctl_tiocsctty(&terminal)?;
    rustix::stdio::dup2_stdin(&terminal)?;
    rustix::stdio::dup2_stdout(&terminal)?;
    rustix::stdio::dup2_stderr(&terminal)?;
    rootfs::add_console(&rustix::pty::ptsname(&controller, Vec::new())?)?;
    Ok(controller)
}

fn find_user(user: &str) -> Result<User, InitError> {
    let read = |path: &str| match fs::read(path) {
        Ok(content) => Ok(String::from_utf8_lossy(&content).into_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(InitError::setup(format!("read {path}"), &error)),
    };
    user::resolve(user, &read("/etc/passwd")?, &read("/etc/group")?).map_err(|step| InitError {
        kind: StartFailure::Setup,
        step,
        errno: None,
    })
}

fn enter_working_dir(path: &str) -> io::Result<()> {
    let path = Path::new("/").join(path);
    fs::create_dir_all(&path)?;
    rustix::process::chdir(&path)?;
    // Fails if the directory is not below the root, which a path such as
    // /proc/self/fd/N could achieve if a descriptor of the host were open.
    std::env::current_dir().map(drop)
}

/// Lets the user open `/dev/stdout`, which needs access to what is behind it.
fn give_stdio_to(user: &User, spec: &InitSpec) -> io::Result<()> {
    let uid = Uid::from_raw(user.uid);
    // Terminals stay in the group tty.
    let gid = (!spec.tty).then(|| Gid::from_raw(user.gid));
    let own = |fd: BorrowedFd<'_>| rustix::fs::fchown(fd, Some(uid), gid);
    // Without one of these it is /dev/null, which belongs to root.
    if spec.stdin || spec.tty {
        own(rustix::stdio::stdin())?;
    }
    own(rustix::stdio::stdout())?;
    own(rustix::stdio::stderr())?;
    Ok(())
}

fn drop_privileges(user: &User, privilege: Privilege) -> io::Result<()> {
    // The bounding set limits what set-user-ID programs can get back.
    for bit in 0..u64::BITS {
        let capability = CapabilitySet::from_bits_retain(1 << bit);
        match rustix::thread::capability_is_in_bounding_set(capability) {
            Ok(true) if !CAPABILITIES.contains(capability) => {
                rustix::thread::remove_capability_from_bounding_set(capability)?;
            }
            Ok(_) => {}
            // The kernel does not know this one or any after it.
            Err(rustix::io::Errno::INVAL) => break,
            Err(error) => return Err(error.into()),
        }
    }

    // Not allowed in a user namespace made by an ordinary user.
    if privilege == Privilege::Root {
        // The group of the process is one of them too. Otherwise a program could
        // lose access that a file denies to its group.
        let own = Some(user.gid).filter(|gid| !user.groups.contains(gid));
        let groups = own.iter().chain(&user.groups);
        let groups: Vec<Gid> = groups.map(|gid| Gid::from_raw(*gid)).collect();
        rustix::thread::set_thread_groups(&groups)?;
    }
    let (uid, gid) = (Uid::from_raw(user.uid), Gid::from_raw(user.gid));
    rustix::thread::set_thread_res_gid(gid, gid, gid)?;
    rustix::thread::set_thread_res_uid(uid, uid, uid)?;

    let allowed = if uid.is_root() {
        CAPABILITIES
    } else {
        CapabilitySet::empty()
    };
    rustix::thread::set_capabilities(
        None,
        CapabilitySets {
            effective: allowed,
            permitted: allowed,
            inheritable: CapabilitySet::empty(),
        },
    )?;
    Ok(())
}

/// Becomes the command. Only returns if that is not possible.
fn execute(spec: &InitSpec, user: &User) -> InitError {
    let mut environment = spec.env.clone();
    if !environment.iter().any(|entry| entry.starts_with("HOME=")) {
        environment.push(format!("HOME={}", user.home));
    }
    let (Some(argv), Some(environment)) = (c_strings(&spec.argv), c_strings(&environment)) else {
        return InitError {
            kind: StartFailure::Setup,
            step: "the command or its environment contains a NUL character".to_owned(),
            errno: None,
        };
    };
    let program = spec.argv.first().map_or("", String::as_str);

    let candidates: Vec<String> = if program.contains('/') {
        vec![program.to_owned()]
    } else {
        spec.env
            .iter()
            .find_map(|entry| entry.strip_prefix("PATH="))
            .unwrap_or_default()
            .split(':')
            .filter(|directory| directory.starts_with('/'))
            .map(|directory| format!("{directory}/{program}"))
            .collect()
    };

    sys::reset_signals();
    let mut failure = None;
    for path in candidates.iter().filter(|_| !program.is_empty()) {
        // Has no NUL because its parts were converted above.
        let Ok(path) = CString::new(path.as_str()) else {
            continue;
        };
        let error = sys::exec(&path, &argv, &environment);
        let missing = matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        );
        if !missing {
            // Like a shell, prefer the first program that at least exists.
            failure.get_or_insert(error);
        }
    }
    match failure {
        Some(error) => InitError {
            kind: StartFailure::NotExecutable,
            step: format!("cannot execute {program:?}"),
            errno: error.raw_os_error(),
        },
        None => InitError {
            kind: StartFailure::NotFound,
            step: if program.contains('/') {
                format!("command {program:?} not found")
            } else {
                format!("command {program:?} not found in PATH")
            },
            errno: None,
        },
    }
}

fn c_strings(strings: &[String]) -> Option<Vec<CString>> {
    strings
        .iter()
        .map(|string| CString::new(string.as_str()).ok())
        .collect()
}
