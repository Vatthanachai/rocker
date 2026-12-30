//! Packets on their way to and from a container.

use std::net::SocketAddrV4;
use std::os::fd::OwnedFd;
use std::time::Instant;

use smoltcp::iface::{Config, Interface, SocketSet};
use smoltcp::phy::{
    Checksum, ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken,
};
use smoltcp::wire::{
    HardwareAddress, Icmpv4DstUnreachable, Icmpv4Packet, Icmpv4Repr, IpAddress, IpCidr, IpProtocol,
    Ipv4Packet, Ipv4Repr, TcpPacket, UdpPacket, UdpRepr,
};

use super::{ADDRESS, GATEWAY, MTU};

/// Without the headers for IP and UDP.
pub(super) const MAX_DATAGRAM: usize = MTU - 28;

/// Both ends of an exchange, as the container sees them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Flow {
    /// In the container.
    pub source: SocketAddrV4,
    pub destination: SocketAddrV4,
}

/// A packet that is worth looking at.
pub(super) enum Packet<'a> {
    Tcp {
        flow: Flow,
        /// Asks for a new connection.
        opens: bool,
    },
    Udp {
        flow: Flow,
        payload: &'a [u8],
    },
}

/// Reads a packet of the container. `None` if it is malformed or something that
/// is not supported: other protocols, fragments, and IPv6.
pub(super) fn parse(packet: &[u8]) -> Option<Packet<'_>> {
    let ip = Ipv4Packet::new_checked(packet).ok()?;
    let checksums = ChecksumCapabilities::default();
    let header = Ipv4Repr::parse(&ip, &checksums).ok()?;
    if header.src_addr != ADDRESS || ip.more_frags() || ip.frag_offset() != 0 {
        return None;
    }
    let payload = ip.payload();
    let flow = |source, destination| Flow {
        source: SocketAddrV4::new(header.src_addr, source),
        destination: SocketAddrV4::new(header.dst_addr, destination),
    };
    match header.next_header {
        IpProtocol::Tcp => {
            let tcp = TcpPacket::new_checked(payload).ok()?;
            Some(Packet::Tcp {
                flow: flow(tcp.src_port(), tcp.dst_port()),
                opens: tcp.syn() && !tcp.ack() && !tcp.rst() && !tcp.fin(),
            })
        }
        IpProtocol::Udp => {
            let udp = UdpPacket::new_checked(payload).ok()?;
            let source = IpAddress::Ipv4(header.src_addr);
            let destination = IpAddress::Ipv4(header.dst_addr);
            let ports = UdpRepr::parse(&udp, &source, &destination, &checksums).ok()?;
            Some(Packet::Udp {
                flow: flow(ports.src_port, ports.dst_port),
                payload: udp.payload(),
            })
        }
        _ => None,
    }
}

/// What an error message says about the packet that has caused it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Origin {
    header: Ipv4Repr,
    /// Enough to find the socket.
    data: [u8; 8],
}

impl Origin {
    pub(super) fn of(packet: &[u8]) -> Option<Self> {
        let packet = Ipv4Packet::new_checked(packet).ok()?;
        let header = Ipv4Repr::parse(&packet, &ChecksumCapabilities::default()).ok()?;
        let data = *packet.payload().first_chunk()?;
        Some(Self { header, data })
    }
}

/// Our side of the interface of a container.
pub(super) struct Wire<'a> {
    tun: &'a OwnedFd,
    /// For packets that are being made.
    buffer: Vec<u8>,
    start: Instant,
    /// Answers packets that belong to no connection.
    stray: Interface,
}

impl<'a> Wire<'a> {
    pub(super) fn new(tun: &'a OwnedFd) -> Self {
        let start = Instant::now();
        Self {
            tun,
            buffer: vec![0; MTU],
            start,
            stray: interface(tun, 0),
        }
    }

    pub(super) fn time(&self, time: Instant) -> smoltcp::time::Instant {
        let elapsed = time.duration_since(self.start).as_micros();
        smoltcp::time::Instant::from_micros(i64::try_from(elapsed).unwrap_or(i64::MAX))
    }

    /// An interface that takes packets for any address.
    pub(super) fn interface(&self, random_seed: u64) -> Interface {
        interface(self.tun, random_seed)
    }

    /// A device that has received one packet, or none.
    pub(super) fn device<'b>(&'b mut self, packet: Option<&'b [u8]>) -> Port<'b> {
        Port {
            tun: self.tun,
            buffer: &mut self.buffer,
            packet,
        }
    }

    /// Loses the packet if the container does not take it, which the protocols
    /// can cope with.
    fn send(&self, packet: &[u8]) {
        let _ = rustix::io::write(self.tun, packet);
    }

    /// Answers a TCP packet as if nobody used the port.
    pub(super) fn refuse_tcp(&mut self, packet: &[u8]) {
        let now = self.time(Instant::now());
        let mut port = Port {
            tun: self.tun,
            buffer: &mut self.buffer,
            packet: Some(packet),
        };
        let mut nothing = SocketSet::new(Vec::new());
        self.stray.poll_ingress_single(now, &mut port, &mut nothing);
    }

    /// Reports that a packet could not be delivered.
    pub(super) fn refuse(&self, origin: Option<Origin>, reason: Icmpv4DstUnreachable) {
        let Some(Origin { header, data }) = origin else {
            return;
        };
        let checksums = ChecksumCapabilities::default();
        let icmp = Icmpv4Repr::DstUnreachable {
            reason,
            header,
            data: &data,
        };
        let ip = Ipv4Repr {
            src_addr: header.dst_addr,
            dst_addr: header.src_addr,
            next_header: IpProtocol::Icmp,
            payload_len: icmp.buffer_len(),
            hop_limit: 64,
        };
        let mut message = vec![0; ip.buffer_len() + icmp.buffer_len()];
        ip.emit(&mut Ipv4Packet::new_unchecked(&mut message[..]), &checksums);
        let mut body = Icmpv4Packet::new_unchecked(&mut message[ip.buffer_len()..]);
        icmp.emit(&mut body, &checksums);
        self.send(&message);
    }

    /// Sends a datagram to the container as if it came from the destination.
    pub(super) fn send_udp(&self, flow: Flow, payload: &[u8]) {
        let checksums = ChecksumCapabilities::default();
        let udp = UdpRepr {
            src_port: flow.destination.port(),
            dst_port: flow.source.port(),
        };
        let ip = Ipv4Repr {
            src_addr: *flow.destination.ip(),
            dst_addr: *flow.source.ip(),
            next_header: IpProtocol::Udp,
            payload_len: udp.header_len() + payload.len(),
            hop_limit: 64,
        };
        let mut message = vec![0; ip.buffer_len() + ip.payload_len];
        ip.emit(&mut Ipv4Packet::new_unchecked(&mut message[..]), &checksums);
        udp.emit(
            &mut UdpPacket::new_unchecked(&mut message[ip.buffer_len()..]),
            &IpAddress::Ipv4(ip.src_addr),
            &IpAddress::Ipv4(ip.dst_addr),
            payload.len(),
            |target| target.copy_from_slice(payload),
            &checksums,
        );
        self.send(&message);
    }
}

fn interface(tun: &OwnedFd, random_seed: u64) -> Interface {
    let mut config = Config::new(HardwareAddress::Ip);
    config.random_seed = random_seed;
    let mut port = Port {
        tun,
        buffer: &mut Vec::new(),
        packet: None,
    };
    let mut interface = Interface::new(config, &mut port, smoltcp::time::Instant::ZERO);
    // The whole world is one network, so no routes are needed.
    interface.update_ip_addrs(|addresses| {
        // Has room for two.
        let _ = addresses.push(IpCidr::new(IpAddress::Ipv4(GATEWAY), 0));
    });
    interface.set_any_ip(true);
    interface
}

/// The interface as `smoltcp` wants to see it.
pub(super) struct Port<'a> {
    tun: &'a OwnedFd,
    buffer: &'a mut Vec<u8>,
    packet: Option<&'a [u8]>,
}

impl Device for Port<'_> {
    type RxToken<'b>
        = Received<'b>
    where
        Self: 'b;
    type TxToken<'b>
        = Sender<'b>
    where
        Self: 'b;

    fn receive(
        &mut self,
        _: smoltcp::time::Instant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let packet = self.packet.take()?;
        Some((Received(packet), Sender(self.tun, self.buffer)))
    }

    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<Self::TxToken<'_>> {
        Some(Sender(self.tun, self.buffer))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ip;
        capabilities.max_transmission_unit = MTU;
        // Nothing on the way damages packets, and this is most of the work. The
        // kernel of the container insists on correct ones.
        capabilities.checksum.tcp = Checksum::Tx;
        capabilities
    }
}

pub(super) struct Received<'a>(&'a [u8]);

impl RxToken for Received<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, use_packet: F) -> R {
        use_packet(self.0)
    }
}

pub(super) struct Sender<'a>(&'a OwnedFd, &'a mut Vec<u8>);

impl TxToken for Sender<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, length: usize, fill: F) -> R {
        let Self(tun, buffer) = self;
        if buffer.len() < length {
            buffer.resize(length, 0);
        }
        let result = fill(&mut buffer[..length]);
        let _ = rustix::io::write(tun, &buffer[..length]);
        result
    }
}
