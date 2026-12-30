//! Sets up interfaces in the network namespace of this process, with messages
//! of `rtnetlink`.

use std::io;
use std::net::Ipv4Addr;
use std::os::fd::OwnedFd;

use rustix::fs::{CWD, Mode, OFlags};
use rustix::io::Errno;
use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType, netdevice};

use super::{ADDRESS, GATEWAY, MTU, PREFIX_LENGTH};
use crate::sys;

/// Missing if the kernel has no support for it.
const DEVICE: &str = "/dev/net/tun";
const LOOPBACK: &str = "lo";
const NAME: &str = "eth0";
/// Lost packets would slow a connection down a lot. With this many places the
/// queue never runs full in practice; the default of 500 does.
const QUEUE_LENGTH: u32 = 10_000;

/// Creates the interface of a container and starts it together with the loopback
/// interface. Returns its other side.
pub(in crate::runtime) fn create() -> io::Result<OwnedFd> {
    let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let tun = rustix::fs::openat(CWD, DEVICE, flags, Mode::empty())
        .map_err(|error| io::Error::other(format!("{DEVICE}: {error}")))?;
    sys::create_tun(&tun, NAME)?;

    let kernel = Kernel::connect()?;
    let loopback = kernel.index(LOOPBACK)?;
    kernel.ask(start(loopback))?;
    let interface = kernel.index(NAME)?;
    kernel.ask(
        start(interface)
            .number(libc::IFLA_MTU, MTU as u32)
            .number(libc::IFLA_TXQLEN, QUEUE_LENGTH),
    )?;
    kernel.ask(address(interface, ADDRESS))?;
    kernel.ask(default_route(interface, GATEWAY))?;
    Ok(tun)
}

fn start(interface: u32) -> Message {
    let up = libc::IFF_UP as u32;
    // `struct ifinfomsg`: family, type, index, flags, and which flags to change.
    Message::new(libc::RTM_NEWLINK, 0)
        .bytes(&[0; 4])
        .bytes(&interface.to_ne_bytes())
        .bytes(&up.to_ne_bytes())
        .bytes(&up.to_ne_bytes())
}

fn address(interface: u32, address: Ipv4Addr) -> Message {
    // `struct ifaddrmsg`: family, prefix length, flags, scope, index.
    Message::new(libc::RTM_NEWADDR, libc::NLM_F_CREATE | libc::NLM_F_EXCL)
        .bytes(&[libc::AF_INET as u8, PREFIX_LENGTH, 0, 0])
        .bytes(&interface.to_ne_bytes())
        .attribute(libc::IFA_LOCAL, address.octets())
        .attribute(libc::IFA_ADDRESS, address.octets())
}

fn default_route(interface: u32, gateway: Ipv4Addr) -> Message {
    // `struct rtmsg`: family, two prefix lengths, service, table, protocol,
    // scope, type, flags.
    Message::new(libc::RTM_NEWROUTE, libc::NLM_F_CREATE | libc::NLM_F_EXCL)
        .bytes(&[libc::AF_INET as u8, 0, 0, 0])
        .bytes(&[
            libc::RT_TABLE_MAIN,
            libc::RTPROT_BOOT,
            libc::RT_SCOPE_UNIVERSE,
            libc::RTN_UNICAST,
        ])
        .bytes(&[0; 4])
        .attribute(libc::RTA_GATEWAY, gateway.octets())
        .number(libc::RTA_OIF, interface)
}

/// A request, without the length at its beginning.
struct Message(Vec<u8>);

impl Message {
    fn new(kind: u16, flags: libc::c_int) -> Self {
        let flags = (flags | libc::NLM_F_REQUEST | libc::NLM_F_ACK) as u16;
        // `struct nlmsghdr`. Only one request is open at a time, so it needs no
        // number.
        Self(vec![0; 4])
            .bytes(&kind.to_ne_bytes())
            .bytes(&flags.to_ne_bytes())
            .bytes(&[0; 8])
    }

    fn bytes(mut self, bytes: &[u8]) -> Self {
        self.0.extend(bytes);
        self
    }

    /// Values of four bytes need no padding.
    fn attribute(self, kind: u16, value: [u8; 4]) -> Self {
        self.bytes(&8_u16.to_ne_bytes())
            .bytes(&kind.to_ne_bytes())
            .bytes(&value)
    }

    fn number(self, kind: u16, value: u32) -> Self {
        self.attribute(kind, value.to_ne_bytes())
    }
}

struct Kernel(OwnedFd);

impl Kernel {
    fn connect() -> io::Result<Self> {
        let socket = rustix::net::socket_with(
            AddressFamily::NETLINK,
            SocketType::RAW,
            SocketFlags::CLOEXEC,
            // Stands for NETLINK_ROUTE.
            None,
        )?;
        Ok(Self(socket))
    }

    fn index(&self, name: &str) -> io::Result<u32> {
        Ok(netdevice::name_to_index(&self.0, name)?)
    }

    fn ask(&self, message: Message) -> io::Result<()> {
        let mut message = message.0;
        let length = u32::try_from(message.len()).map_err(io::Error::other)?;
        message[..4].copy_from_slice(&length.to_ne_bytes());
        rustix::net::send(&self.0, &message, SendFlags::empty())?;
        // The answer is a header, an error number, and our own message.
        let mut answer = [0; 512];
        let (length, _) = rustix::net::recv(&self.0, &mut answer[..], RecvFlags::empty())?;
        let error = answer[..length]
            .get(16..)
            .and_then(|rest| rest.first_chunk());
        match error.map(|error| i32::from_ne_bytes(*error)) {
            Some(0) => Ok(()),
            Some(error) => Err(Errno::from_raw_os_error(-error).into()),
            None => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}
