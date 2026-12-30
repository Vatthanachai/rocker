//! UDP exchanges of a container.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::Instant;

use rustix::net::SocketType;
use smoltcp::wire::Icmpv4DstUnreachable;

use super::connect;
use super::wire::{Flow, MAX_DATAGRAM, Origin, Wire};

/// Datagrams to read before others get their turn.
const BATCH: usize = 64;

/// All datagrams between two addresses.
#[derive(Debug)]
pub(super) struct Exchange {
    pub(super) socket: UdpSocket,
    pub(super) last_used: Instant,
    /// The last packet from the container, for errors that come later.
    last_packet: Option<Origin>,
}

impl Exchange {
    pub(super) fn new(target: SocketAddr) -> io::Result<Self> {
        let socket = connect(SocketType::DGRAM, target)?;
        Ok(Self {
            socket: socket.into(),
            last_used: Instant::now(),
            last_packet: None,
        })
    }

    /// Passes a datagram of the container on.
    pub(super) fn send(&mut self, wire: &Wire<'_>, packet: &[u8], payload: &[u8]) {
        self.last_used = Instant::now();
        self.last_packet = Origin::of(packet);
        let mut result = self.socket.send(payload);
        if matches!(&result, Err(error) if error.kind() == io::ErrorKind::ConnectionRefused) {
            // That was the answer to an earlier one.
            result = self.socket.send(payload);
        }
        match result {
            // A full buffer loses packets, as anywhere else.
            Err(error) if error.kind() != io::ErrorKind::WouldBlock => {
                wire.refuse(self.last_packet, unreachable(&error));
            }
            _ => {}
        }
    }

    /// Passes answers to the container.
    pub(super) fn receive(&mut self, wire: &Wire<'_>, flow: Flow, buffer: &mut [u8]) {
        let buffer = &mut buffer[..MAX_DATAGRAM];
        for _ in 0..BATCH {
            match self.socket.recv(buffer) {
                Ok(length) => {
                    self.last_used = Instant::now();
                    wire.send_udp(flow, &buffer[..length]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                Err(error) => {
                    wire.refuse(self.last_packet, unreachable(&error));
                    return;
                }
            }
        }
    }
}

/// What to tell the container about an error of a socket.
pub(super) fn unreachable(error: &io::Error) -> Icmpv4DstUnreachable {
    match error.kind() {
        io::ErrorKind::ConnectionRefused => Icmpv4DstUnreachable::PortUnreachable,
        io::ErrorKind::NetworkUnreachable => Icmpv4DstUnreachable::NetUnreachable,
        _ => Icmpv4DstUnreachable::HostUnreachable,
    }
}
