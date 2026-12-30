//! Handles all packets of one container.
//!
//! Nothing here grows without limit: [`Limits`] says how many connections and
//! exchanges there are, each with one descriptor and buffers of a fixed size.
//! Malformed packets are dropped.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use smoltcp::wire::Icmpv4DstUnreachable;

use super::MTU;
use super::target::Targets;
use super::tcp::Connection;
use super::udp::{Exchange, unreachable};
use super::wire::{Flow, Origin, Packet, Wire, parse};

/// How much a container can use at the same time.
#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    /// More have to wait, because the container repeats its request.
    pub connections: usize,
    /// The one that was not used for the longest time makes room.
    pub exchanges: usize,
}

impl Default for Limits {
    /// Together below the usual limit of 1024 descriptors.
    fn default() -> Self {
        Self {
            connections: 512,
            exchanges: 256,
        }
    }
}

/// How long the answer to a datagram may take.
const EXCHANGE_IDLE: Duration = Duration::from_secs(60);
/// Packets to read before others get their turn.
const BATCH: usize = 64;
/// How long to pass on data after the container has ended.
const FLUSH: Duration = Duration::from_secs(1);

/// Works until `stop` is closed or the interface is gone.
///
/// # Errors
///
/// Fails if packets can no longer be received.
pub(super) fn run(tun: &OwnedFd, stop: &OwnedFd, limits: Limits) -> io::Result<()> {
    let mut stack = Stack {
        limits,
        targets: Targets::default(),
        wire: Wire::new(tun),
        connections: HashMap::new(),
        exchanges: HashMap::new(),
    };
    let mut buffer = vec![0; MTU];
    loop {
        let events = stack.wait(tun, stop)?;
        // First, because the last packets of a container matter too.
        let gone = stack.receive(tun, &mut buffer)?;
        if gone || events.stopped {
            stack.flush();
            return Ok(());
        }
        for flow in events.answers {
            if let Some(exchange) = stack.exchanges.get_mut(&flow) {
                exchange.receive(&stack.wire, flow, &mut buffer);
            }
        }
        for flow in events.connections {
            stack.advance(flow);
        }
        stack
            .exchanges
            .retain(|_, exchange| exchange.last_used.elapsed() < EXCHANGE_IDLE);
    }
}

struct Stack<'a> {
    limits: Limits,
    targets: Targets,
    wire: Wire<'a>,
    connections: HashMap<Flow, Connection>,
    exchanges: HashMap<Flow, Exchange>,
}

/// What to look after.
struct Events {
    stopped: bool,
    connections: Vec<Flow>,
    answers: Vec<Flow>,
}

impl Stack<'_> {
    fn wait(&self, tun: &OwnedFd, stop: &OwnedFd) -> io::Result<Events> {
        let mut fds = vec![
            PollFd::new(stop, PollFlags::IN),
            PollFd::new(tun, PollFlags::IN),
        ];
        let mut flows = Vec::new();
        for (flow, connection) in &self.connections {
            let wanted = connection.wanted();
            // Otherwise a hangup, which is always reported, would keep us busy.
            if !wanted.is_empty() {
                fds.push(PollFd::new(&connection.stream, wanted));
                flows.push(*flow);
            }
        }
        let connections = flows.len();
        for (flow, exchange) in &self.exchanges {
            fds.push(PollFd::new(&exchange.socket, PollFlags::IN));
            flows.push(*flow);
        }
        let due = self.connections.values().filter_map(|c| c.due).min();
        let timeout = due.map(|due| timespec(due.saturating_duration_since(Instant::now())));
        match poll(&mut fds, timeout.as_ref()) {
            Err(Errno::INTR) => {}
            result => {
                result?;
            }
        }

        let ready: Vec<bool> = fds.iter().map(|fd| !fd.revents().is_empty()).collect();
        let mut events = Events {
            stopped: ready[0],
            connections: Vec::new(),
            answers: Vec::new(),
        };
        for (index, flow) in flows.into_iter().enumerate() {
            if ready[index + 2] {
                if index < connections {
                    events.connections.push(flow);
                } else {
                    events.answers.push(flow);
                }
            }
        }
        let now = Instant::now();
        for (flow, connection) in &self.connections {
            if connection.due.is_some_and(|due| due <= now) {
                events.connections.push(*flow);
            }
        }
        Ok(events)
    }

    /// Handles packets of the container. Returns `true` if its interface is gone.
    fn receive(&mut self, tun: &OwnedFd, buffer: &mut [u8]) -> io::Result<bool> {
        let mut changed = HashSet::new();
        let mut gone = false;
        for _ in 0..BATCH {
            match rustix::io::read(tun, &mut *buffer) {
                Ok(0) | Err(Errno::BADFD) => {
                    gone = true;
                    break;
                }
                Ok(length) => changed.extend(self.handle(&buffer[..length])),
                Err(Errno::AGAIN) => break,
                Err(Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
        for flow in changed {
            self.advance(flow);
        }
        Ok(gone)
    }

    /// Returns the connection that the packet belongs to.
    fn handle(&mut self, packet: &[u8]) -> Option<Flow> {
        match parse(packet)? {
            Packet::Tcp { flow, opens } => {
                if let Some(connection) = self.connections.get_mut(&flow) {
                    connection.receive(&mut self.wire, packet);
                    return (!connection.is_opening()).then_some(flow);
                }
                if opens {
                    self.connect(flow, packet);
                } else {
                    self.wire.refuse_tcp(packet);
                }
                None
            }
            Packet::Udp { flow, payload } => {
                self.send(flow, packet, payload);
                None
            }
        }
    }

    fn connect(&mut self, flow: Flow, packet: &[u8]) {
        if self.connections.len() >= self.limits.connections {
            return;
        }
        let Some(target) = self.targets.find(flow.destination) else {
            self.wire.refuse_tcp(packet);
            return;
        };
        match Connection::new(&self.wire, flow, target, packet) {
            Ok(connection) => {
                self.connections.insert(flow, connection);
            }
            Err(error) => self.refuse(packet, &error),
        }
    }

    fn send(&mut self, flow: Flow, packet: &[u8], payload: &[u8]) {
        if !self.exchanges.contains_key(&flow) {
            let Some(target) = self.targets.find(flow.destination) else {
                let reason = Icmpv4DstUnreachable::PortUnreachable;
                self.wire.refuse(Origin::of(packet), reason);
                return;
            };
            let exchange = match Exchange::new(target) {
                Ok(exchange) => exchange,
                Err(error) => return self.refuse(packet, &error),
            };
            if self.exchanges.len() >= self.limits.exchanges {
                let oldest = self.exchanges.iter().min_by_key(|(_, e)| e.last_used);
                if let Some(oldest) = oldest.map(|(flow, _)| *flow) {
                    self.exchanges.remove(&oldest);
                }
            }
            self.exchanges.insert(flow, exchange);
        }
        if let Some(exchange) = self.exchanges.get_mut(&flow) {
            exchange.send(&self.wire, packet, payload);
        }
    }

    /// Tells the container why the destination cannot be reached.
    fn refuse(&mut self, packet: &[u8], error: &io::Error) {
        match error.kind() {
            io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset => {
                self.wire.refuse_tcp(packet);
            }
            // The container has its own idea of how long to wait. Neither is it
            // the fault of the destination if we have no descriptors left.
            io::ErrorKind::TimedOut => {}
            _ if matches!(
                Errno::from_io_error(error),
                Some(Errno::MFILE | Errno::NFILE | Errno::NOBUFS | Errno::NOMEM)
            ) => {}
            _ => self.wire.refuse(Origin::of(packet), unreachable(error)),
        }
    }

    fn advance(&mut self, flow: Flow) {
        let Some(connection) = self.connections.get_mut(&flow) else {
            return;
        };
        match connection.advance(&mut self.wire) {
            Ok(true) => {}
            Ok(false) => {
                self.connections.remove(&flow);
            }
            Err((request, error)) => {
                self.connections.remove(&flow);
                self.refuse(&request, &error);
            }
        }
    }

    /// Passes on what the container was told has arrived.
    fn flush(&mut self) {
        let deadline = Instant::now() + FLUSH;
        loop {
            self.connections.retain(|_, connection| {
                connection.send_to_destination();
                connection.has_data()
            });
            let left = deadline.saturating_duration_since(Instant::now());
            if self.connections.is_empty() || left.is_zero() {
                return;
            }
            let streams = self.connections.values();
            let mut fds: Vec<_> = streams
                .map(|connection| PollFd::new(&connection.stream, PollFlags::OUT))
                .collect();
            let _ = poll(&mut fds, Some(&timespec(left)));
        }
    }
}

fn timespec(time: Duration) -> Timespec {
    Timespec {
        tv_sec: time.as_secs().try_into().unwrap_or(i64::MAX),
        tv_nsec: time.subsec_nanos().into(),
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, TcpListener, UdpSocket};
    use std::os::fd::AsFd;

    use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
    use smoltcp::phy::ChecksumCapabilities;
    use smoltcp::wire::{
        IpAddress, IpProtocol, Ipv4Packet, Ipv4Repr, TcpControl, TcpPacket, TcpRepr, TcpSeqNumber,
        UdpPacket, UdpRepr,
    };

    use super::super::ADDRESS;
    use super::*;

    /// The place of a container, for packets that no kernel would send.
    struct Container {
        interface: OwnedFd,
        stop: Option<OwnedFd>,
        thread: Option<std::thread::JoinHandle<io::Result<()>>>,
    }

    impl Container {
        fn new(limits: Limits) -> Self {
            // Keeps packets apart, like an interface.
            let (interface, tun) = socketpair(
                AddressFamily::UNIX,
                SocketType::SEQPACKET,
                SocketFlags::CLOEXEC,
                None,
            )
            .unwrap();
            rustix::io::ioctl_fionbio(&tun, true).unwrap();
            let (stopped, stop) = rustix::pipe::pipe().unwrap();
            let thread = std::thread::spawn(move || run(&tun, &stopped, limits));
            Self {
                interface,
                stop: Some(stop),
                thread: Some(thread),
            }
        }

        fn send(&self, packet: &[u8]) {
            rustix::io::write(&self.interface, packet).unwrap();
        }

        /// The next packet, if one comes in time.
        fn receive(&self, limit: Duration) -> Option<Vec<u8>> {
            let mut fds = [PollFd::new(&self.interface, PollFlags::IN)];
            let events = poll(&mut fds, Some(&timespec(limit))).unwrap();
            (events > 0).then(|| {
                let mut buffer = vec![0; MTU];
                let length = rustix::io::read(&self.interface, &mut buffer[..]).unwrap();
                buffer.truncate(length);
                buffer
            })
        }

        /// Waits for an answer and describes it.
        fn answer(&self) -> String {
            describe(&self.receive(Duration::from_secs(5)).expect("no answer"))
        }

        fn stop(mut self) {
            self.stop = None;
            self.thread.take().unwrap().join().unwrap().unwrap();
        }
    }

    fn describe(packet: &[u8]) -> String {
        let ip = Ipv4Packet::new_checked(packet).unwrap();
        assert!(ip.verify_checksum());
        assert_eq!(ip.dst_addr(), ADDRESS);
        match ip.next_header() {
            IpProtocol::Tcp => {
                let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
                format!("tcp syn={} rst={}", tcp.syn(), tcp.rst())
            }
            IpProtocol::Icmp => format!("icmp {} {}", ip.payload()[0], ip.payload()[1]),
            other => format!("{other} from {}", ip.src_addr()),
        }
    }

    const REFUSED: &str = "tcp syn=false rst=true";
    const ACCEPTED: &str = "tcp syn=true rst=false";
    const UNREACHABLE: &str = "icmp 3 3";

    fn address(ip: Ipv4Addr, port: u16) -> SocketAddrV4 {
        SocketAddrV4::new(ip, port)
    }

    fn ip_packet(to: Ipv4Addr, protocol: IpProtocol, payload: &[u8]) -> Vec<u8> {
        let header = Ipv4Repr {
            src_addr: ADDRESS,
            dst_addr: to,
            next_header: protocol,
            payload_len: payload.len(),
            hop_limit: 64,
        };
        let mut packet = vec![0; 20 + payload.len()];
        let checksums = ChecksumCapabilities::default();
        header.emit(&mut Ipv4Packet::new_unchecked(&mut packet[..]), &checksums);
        packet[20..].copy_from_slice(payload);
        packet
    }

    fn tcp_packet(
        from: u16,
        to: SocketAddrV4,
        control: TcpControl,
        numbers: (i32, Option<i32>),
        payload: &[u8],
    ) -> Vec<u8> {
        let tcp = TcpRepr {
            src_port: from,
            dst_port: to.port(),
            control,
            seq_number: TcpSeqNumber(numbers.0),
            ack_number: numbers.1.map(TcpSeqNumber),
            window_len: 60_000,
            window_scale: None,
            max_seg_size: None,
            sack_permitted: false,
            sack_ranges: [None; 3],
            timestamp: None,
            payload,
        };
        let mut bytes = vec![0; tcp.buffer_len()];
        tcp.emit(
            &mut TcpPacket::new_unchecked(&mut bytes[..]),
            &IpAddress::Ipv4(ADDRESS),
            &IpAddress::Ipv4(*to.ip()),
            &ChecksumCapabilities::default(),
        );
        ip_packet(*to.ip(), IpProtocol::Tcp, &bytes)
    }

    fn syn(from: u16, to: SocketAddrV4) -> Vec<u8> {
        tcp_packet(from, to, TcpControl::Syn, (1000, None), &[])
    }

    fn udp_packet(from: u16, to: SocketAddrV4, payload: &[u8]) -> Vec<u8> {
        let udp = UdpRepr {
            src_port: from,
            dst_port: to.port(),
        };
        let mut bytes = vec![0; 8 + payload.len()];
        udp.emit(
            &mut UdpPacket::new_unchecked(&mut bytes[..]),
            &IpAddress::Ipv4(ADDRESS),
            &IpAddress::Ipv4(*to.ip()),
            payload.len(),
            |target| target.copy_from_slice(payload),
            &ChecksumCapabilities::default(),
        );
        ip_packet(*to.ip(), IpProtocol::Udp, &bytes)
    }

    /// An address of this machine that a container may use.
    fn host() -> Ipv4Addr {
        let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
        // Reserved for documentation. This only chooses a route.
        socket.connect("192.0.2.1:9").unwrap();
        match socket.local_addr().unwrap().ip() {
            IpAddr::V4(address) => address,
            IpAddr::V6(_) => unreachable!(),
        }
    }

    fn listen(ip: Ipv4Addr) -> (TcpListener, SocketAddrV4) {
        let listener = TcpListener::bind((ip, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, address(ip, port))
    }

    /// The kernel of a container would not even send most of these, but its
    /// root can.
    #[test]
    fn the_host_itself_is_out_of_reach() {
        let container = Container::new(Limits::default());
        let (listener, everywhere) = listen(Ipv4Addr::UNSPECIFIED);
        let port = everywhere.port();
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        let udp_port = socket.local_addr().unwrap().port();
        let mut targets = vec![
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(127, 0, 0, 53),
            Ipv4Addr::new(127, 255, 255, 254),
            Ipv4Addr::new(0, 1, 2, 3),
            Ipv4Addr::new(10, 0, 2, 2),
            Ipv4Addr::new(10, 0, 2, 3),
            Ipv4Addr::new(10, 0, 2, 100),
        ];
        let loopback = crate::sys::loopback_networks().unwrap();
        targets.extend(loopback.iter().map(|(address, _)| *address));
        for ip in targets {
            container.send(&syn(2000, address(ip, port)));
            container.send(&udp_packet(2000, address(ip, udp_port), b"x"));
            // Unspecified and multicast addresses get no answer to TCP.
            if ip != Ipv4Addr::UNSPECIFIED {
                assert_eq!(container.answer(), REFUSED, "{ip}");
            }
            assert_eq!(container.answer(), UNREACHABLE, "{ip}");
        }
        for ip in [Ipv4Addr::BROADCAST, Ipv4Addr::new(224, 0, 0, 1)] {
            container.send(&syn(2000, address(ip, port)));
            container.send(&udp_packet(2000, address(ip, udp_port), b"x"));
        }

        // IPv6 for ::1 and ::ffff:127.0.0.1.
        let original = syn(2000, address(Ipv4Addr::LOCALHOST, port));
        for target in [
            Ipv4Addr::LOCALHOST.to_ipv6_mapped(),
            std::net::Ipv6Addr::LOCALHOST,
        ] {
            let tcp = &original[20..];
            let mut packet = vec![0x60, 0, 0, 0, 0, tcp.len() as u8, 6, 64];
            packet.extend(ADDRESS.to_ipv6_mapped().octets());
            packet.extend(target.octets());
            packet.extend(tcp);
            container.send(&packet);
        }

        // Works afterwards, so everything before was handled.
        container.send(&syn(2001, address(host(), port)));
        while container.answer() != ACCEPTED {}
        assert_eq!(listener.accept().unwrap().1.ip(), IpAddr::V4(host()));
        assert!(listener.accept().is_err());
        assert!(socket.recv(&mut [0]).is_err());
        container.stop();
    }

    #[test]
    fn only_whole_packets_of_the_container_count() {
        let container = Container::new(Limits::default());
        let (listener, target) = listen(host());
        let packet = syn(3000, target);
        let change = |change: &dyn Fn(&mut Ipv4Packet<&mut [u8]>)| {
            let mut packet = packet.clone();
            let mut ip = Ipv4Packet::new_unchecked(&mut packet[..]);
            change(&mut ip);
            ip.fill_checksum();
            packet
        };
        for malformed in [
            change(&|ip| ip.set_src_addr(Ipv4Addr::new(10, 0, 2, 7))),
            change(&|ip| ip.set_more_frags(true)),
            change(&|ip| ip.set_frag_offset(8)),
            change(&|ip| ip.set_version(5)),
            // The checksum is not looked at with a header longer than the packet.
            [&[0x4f], &packet[1..]].concat(),
            change(&|ip| ip.set_total_len(30)),
            change(&|ip| ip.set_total_len(9000)),
            change(&|ip| ip.set_next_header(IpProtocol::Icmp)),
            change(&|ip| ip.set_next_header(IpProtocol::Unknown(200))),
            packet[..packet.len() - 1].to_vec(),
            packet[..10].to_vec(),
            vec![0],
        ] {
            container.send(&malformed);
        }
        assert_eq!(container.receive(Duration::from_millis(200)), None);
        assert!(listener.accept().is_err());
        container.send(&packet);
        assert_eq!(container.answer(), ACCEPTED);
        container.stop();
    }

    /// Always the same, so that a failure can be repeated.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, limit: usize) -> usize {
            (self.next() % limit as u64) as usize
        }
    }

    /// Root handles these packets, so none of them may cause a panic.
    #[test]
    fn random_packets_do_no_harm() {
        let limits = Limits {
            connections: 20,
            exchanges: 20,
        };
        let container = Container::new(limits);
        let (listener, target) = listen(host());
        let socket = UdpSocket::bind((host(), 0)).unwrap();
        let udp_target = address(host(), socket.local_addr().unwrap().port());
        let accept = std::thread::spawn(move || {
            // Answers a bit, so that connections get into every state.
            let mut streams = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok((mut stream, _)) = listener.accept() {
                    let _ = io::Write::write(&mut stream, &[7; 5000]);
                    streams.push(stream);
                }
                if streams.len() > 10 {
                    streams.clear();
                }
            }
        });

        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let mut last: HashMap<u16, (i32, i32)> = HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut count = 0;
        while Instant::now() < deadline {
            count += 1;
            // Learns the numbers of the other side, to get past simple checks.
            while let Some(answer) = container.receive(Duration::ZERO) {
                let ip = Ipv4Packet::new_checked(&answer[..]).unwrap();
                if ip.next_header() == IpProtocol::Tcp {
                    let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
                    let next = tcp.seq_number().0.wrapping_add(tcp.segment_len() as i32);
                    last.insert(tcp.dst_port(), (tcp.ack_number().0, next));
                }
            }
            let port = 4000 + random.below(30) as u16;
            let (sequence, acknowledged) = last.get(&port).copied().unwrap_or((1001, 1));
            let mut data = vec![0; random.below(3000)];
            data.fill_with(|| random.next() as u8);
            let offset = |random: &mut Random| match random.below(4) {
                0 => random.next() as i32,
                1 => random.below(200_000) as i32 - 100_000,
                _ => 0,
            };
            let numbers = (
                sequence.wrapping_add(offset(&mut random)),
                Some(acknowledged.wrapping_add(offset(&mut random))),
            );
            let mut packet = match random.below(12) {
                0 => syn(port, target),
                1 => udp_packet(port, udp_target, &data),
                2 => tcp_packet(port, target, TcpControl::Fin, numbers, &data),
                3 => tcp_packet(port, target, TcpControl::Rst, numbers, &[]),
                4 => tcp_packet(port, target, TcpControl::Syn, numbers, &data),
                5 => tcp_packet(port, target, TcpControl::Psh, numbers, &data),
                6 => data.clone(),
                _ => tcp_packet(port, target, TcpControl::None, numbers, &data),
            };
            if random.below(3) == 0 && packet.len() > 40 {
                let end = packet.len().min(80);
                for _ in 0..=random.below(4) {
                    // Not the destination: these must not reach anybody else.
                    let index = [0, 1, 2, 3, 6, 7, 8]
                        .get(random.below(20))
                        .copied()
                        .unwrap_or_else(|| 24 + random.below(end.max(25) - 24));
                    packet[index.min(end - 1)] = random.next() as u8;
                }
                if packet[0] & 0x0f == 5 {
                    packet[22..24].copy_from_slice(&target.port().to_be_bytes());
                    packet[16..20].copy_from_slice(&target.ip().octets());
                } else {
                    // With options the ports are elsewhere.
                    packet[16..20].copy_from_slice(&[127, 0, 0, 1]);
                }
                if random.below(4) > 0 && usize::from(packet[0] & 0x0f) * 4 <= packet.len() {
                    Ipv4Packet::new_unchecked(&mut packet[..]).fill_checksum();
                }
            }
            if !packet.is_empty() {
                container.send(&packet);
            }
        }
        assert!(count > 1000, "{count}");
        accept.join().unwrap();
        // Nothing has stopped.
        let (_listener, target) = listen(Ipv4Addr::LOCALHOST);
        container.send(&syn(9999, target));
        assert!(!container.thread.as_ref().unwrap().is_finished());
        container.stop();
    }

    #[test]
    fn connections_are_limited() {
        let limits = Limits {
            connections: 3,
            exchanges: 3,
        };
        let container = Container::new(limits);
        let (_listener, target) = listen(host());
        for port in 0..10 {
            container.send(&syn(5000 + port, target));
        }
        for _ in 0..3 {
            assert_eq!(container.answer(), ACCEPTED);
        }
        // Neither answered nor refused, so the container would try again.
        assert_eq!(container.receive(Duration::from_millis(200)), None);
        let reset = tcp_packet(5000, target, TcpControl::Rst, (1001, None), &[]);
        container.send(&reset);
        container.send(&syn(5009, target));
        assert_eq!(container.answer(), ACCEPTED);
        container.stop();
    }

    #[test]
    fn the_oldest_exchange_makes_room() {
        let limits = Limits {
            connections: 3,
            exchanges: 3,
        };
        let container = Container::new(limits);
        let socket = UdpSocket::bind((host(), 0)).unwrap();
        let target = address(host(), socket.local_addr().unwrap().port());
        let mut senders = Vec::new();
        for port in 0..5 {
            container.send(&udp_packet(6000 + port, target, b"x"));
            senders.push(socket.recv_from(&mut [0]).unwrap().1);
        }
        // Reach nobody, except the last one.
        for sender in senders {
            let _ = socket.send_to(b"answer", sender);
        }
        for _ in 0..3 {
            assert_eq!(container.answer(), format!("UDP from {}", host()));
        }
        assert_eq!(container.receive(Duration::from_millis(200)), None);
        container.stop();
    }

    /// A destination that does not read must not fill up our memory.
    #[test]
    fn data_that_cannot_be_delivered_is_not_accepted() {
        let container = Container::new(Limits::default());
        let (listener, target) = listen(host());
        container.send(&syn(7000, target));
        let answer = container.receive(Duration::from_secs(5)).unwrap();
        let ip = Ipv4Packet::new_checked(&answer[..]).unwrap();
        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
        let acknowledged = tcp.seq_number().0.wrapping_add(1);
        let _stream = listener.accept().unwrap();

        let data = [0; 32 * 1024];
        let mut sequence = 1001_i32;
        let mut window = usize::from(tcp.window_len());
        // Far more than the sockets on the way can hold.
        while sequence < 100_000_000 {
            let length = window.min(data.len());
            if length > 0 {
                container.send(&tcp_packet(
                    7000,
                    target,
                    TcpControl::None,
                    (sequence, Some(acknowledged)),
                    &data[..length],
                ));
            }
            let Some(answer) = container.receive(Duration::from_millis(500)) else {
                break;
            };
            let ip = Ipv4Packet::new_checked(&answer[..]).unwrap();
            let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
            sequence = tcp.ack_number().0;
            // Without scaling, because the request did not offer it.
            window = usize::from(tcp.window_len());
        }
        assert_eq!(window, 0);
        assert!(sequence < 50_000_000, "{sequence}");
        container.stop();
    }

    #[test]
    fn the_end_of_the_interface_is_no_error() {
        let container = Container::new(Limits::default());
        rustix::net::shutdown(container.interface.as_fd(), rustix::net::Shutdown::Write).unwrap();
        container.thread.as_ref().unwrap();
        container.stop();
    }
}
