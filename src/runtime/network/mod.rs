//! Network of a container without any change to the host.
//!
//! Init creates a TUN interface in the network namespace of the container and
//! gives its descriptor to the supervisor. There a thread ends every TCP
//! connection and UDP exchange of the container and repeats it with an ordinary
//! socket of the host, so to the host a container is just a program that uses
//! the network.
//!
//! All packets come from the container, which may not be trusted, and are
//! handled by root. What they can use is limited: see [`stack`].

mod interface;
mod stack;
mod target;
mod tcp;
mod udp;
mod wire;

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::OwnedFd;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::thread::{self, JoinHandle};

use rustix::io::Errno;
use rustix::net::{AddressFamily, SocketFlags, SocketType};
use rustix::pipe::PipeFlags;
use stack::Limits;

pub(super) use interface::create as create_interface;

/// Every container has the same address, because none can reach another.
const ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 100);
const PREFIX_LENGTH: u8 = 24;
const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
/// Stand for the name servers of the host, in the same order. A resolver uses no
/// more than three.
const NAME_SERVERS: [Ipv4Addr; 3] = [
    Ipv4Addr::new(10, 0, 2, 3),
    Ipv4Addr::new(10, 0, 2, 4),
    Ipv4Addr::new(10, 0, 2, 5),
];
/// The largest possible packet. The fewer there are, the faster.
const MTU: usize = 65535;

/// `/etc/resolv.conf` for a container, made from the one of the host.
pub(super) fn resolv_conf(host: &str) -> String {
    let count = target::name_servers(host).len();
    let servers = NAME_SERVERS[..count]
        .iter()
        .map(|address| format!("nameserver {address}\n"));
    let others = host
        .lines()
        .filter(|line| {
            let keyword = line.split_whitespace().next();
            matches!(keyword, Some("search" | "domain" | "options"))
        })
        .map(|line| format!("{line}\n"));
    servers.chain(others).collect()
}

/// `/etc/hosts` for a container.
pub(super) fn hosts(hostname: &str) -> String {
    format!(
        "127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n{ADDRESS}\t{hostname}\n"
    )
}

/// Passes traffic on for as long as it exists.
#[derive(Debug)]
pub(super) struct Network {
    /// Closed to ask the thread to end.
    stop: Option<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl Network {
    /// Starts a thread for the other side of a TUN interface. `failed` is called
    /// there with a reason if it cannot go on. The container then has no network
    /// anymore, but is not disturbed otherwise.
    pub(super) fn start(
        tun: OwnedFd,
        failed: impl FnOnce(&str) + Send + 'static,
    ) -> io::Result<Self> {
        let (stopped, stop) = rustix::pipe::pipe_with(PipeFlags::CLOEXEC)?;
        let thread = thread::Builder::new()
            .name("network".to_owned())
            .spawn(move || {
                // Nothing is used after a panic but the message.
                let end = catch_unwind(AssertUnwindSafe(|| {
                    stack::run(&tun, &stopped, Limits::default())
                }));
                // Without its other side the interface disappears, so that
                // programs notice.
                drop(tun);
                match end {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => failed(&error.to_string()),
                    Err(_) => failed("internal error"),
                }
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Network {
    /// Waits until what the container has sent is passed on, but not for long.
    fn drop(&mut self) {
        self.stop = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Starts to connect a new socket without waiting for the result. It never binds
/// the socket itself, because that is slow in WSL2.
fn connect(kind: SocketType, target: SocketAddr) -> io::Result<OwnedFd> {
    let family = match target {
        SocketAddr::V4(_) => AddressFamily::INET,
        SocketAddr::V6(_) => AddressFamily::INET6,
    };
    let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
    let socket = rustix::net::socket_with(family, kind, flags, None)?;
    match rustix::net::connect(&socket, &target) {
        Ok(()) | Err(Errno::INPROGRESS) => Ok(socket),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn resolver_settings_follow_the_host() {
        let host = "# comment\nnameserver 10.255.255.254\n  nameserver ::1\nsearch a b\n\
                    options ndots:2\nnameserver 1.1.1.1\nnameserver 8.8.8.8\nsortlist 1.2.3.4\n";
        assert_eq!(
            resolv_conf(host),
            "nameserver 10.0.2.3\nnameserver 10.0.2.4\nnameserver 10.0.2.5\nsearch a b\n\
             options ndots:2\n"
        );
        // The resolver of a host without settings asks the host itself.
        assert_eq!(resolv_conf(""), "nameserver 10.0.2.3\n");
    }

    #[test]
    fn a_failure_is_reported_and_does_not_block() {
        let (sender, receiver) = mpsc::channel();
        // Not a packet device: reading from a directory fails.
        let broken = File::open("/").unwrap();
        let network = Network::start(broken.into(), move |reason| {
            sender.send(reason.to_owned()).unwrap();
        });
        let reason = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(reason.contains("directory"), "{reason}");
        drop(network.unwrap());
    }
}
