//! One TCP connection of a container.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use rustix::event::PollFlags;
use rustix::net::{SocketType, sockopt};
use smoltcp::iface::{Interface, SocketHandle, SocketSet};
use smoltcp::socket::tcp::{RecvError, Socket, SocketBuffer, State};
use smoltcp::wire::IpListenEndpoint;

use super::connect;
use super::wire::{Flow, Wire};

/// Data on its way in each direction. This is what a slow reader makes us keep.
const BUFFER: usize = 128 * 1024;
/// How long the container may take to complete a connection.
const HANDSHAKE: Duration = Duration::from_secs(30);

/// Both halves of a connection: with the container, and with the real
/// destination.
pub(super) struct Connection {
    interface: Interface,
    /// Holds only the socket for the container.
    sockets: SocketSet<'static>,
    socket: SocketHandle,
    pub(super) stream: TcpStream,
    /// The request of the container, for as long as the destination has not
    /// accepted it. The container gets no answer before that, so it notices when
    /// nobody is there.
    request: Option<Vec<u8>>,
    /// The container has sent everything.
    container_done: bool,
    /// The destination has sent everything.
    destination_done: bool,
    /// The destination has broken the connection.
    broken: bool,
    /// When something has to be done even if nothing happens.
    pub(super) due: Option<Instant>,
}

impl Connection {
    /// Starts to connect to the destination.
    pub(super) fn new(
        wire: &Wire<'_>,
        flow: Flow,
        target: SocketAddr,
        request: &[u8],
    ) -> io::Result<Self> {
        let stream = connect(SocketType::STREAM, target)?;
        // Otherwise a destination that has vanished would never be noticed.
        sockopt::set_socket_keepalive(&stream, true)?;
        sockopt::set_tcp_nodelay(&stream, true)?;

        let buffer = || SocketBuffer::new(vec![0; BUFFER]);
        let mut socket = Socket::new(buffer(), buffer());
        // The programs on both ends have already decided what to send when.
        socket.set_nagle_enabled(false);
        socket.set_ack_delay(None);
        socket.set_timeout(Some(HANDSHAKE.into()));
        let endpoint = IpListenEndpoint {
            addr: Some((*flow.destination.ip()).into()),
            port: flow.destination.port(),
        };
        socket
            .listen(endpoint)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut sockets = SocketSet::new(Vec::with_capacity(1));
        let socket = sockets.add(socket);
        let mut seed = [0; 8];
        rustix::rand::getrandom(&mut seed, rustix::rand::GetRandomFlags::empty())?;
        Ok(Self {
            interface: wire.interface(u64::from_ne_bytes(seed)),
            sockets,
            socket,
            stream: stream.into(),
            request: Some(request.to_vec()),
            container_done: false,
            destination_done: false,
            broken: false,
            due: None,
        })
    }

    /// Whether the destination has not answered yet.
    pub(super) fn is_opening(&self) -> bool {
        self.request.is_some()
    }

    /// Events of the stream that allow to go on.
    pub(super) fn wanted(&self) -> PollFlags {
        if self.request.is_some() {
            return PollFlags::OUT;
        }
        let socket = self.sockets.get::<Socket<'_>>(self.socket);
        let mut wanted = PollFlags::empty();
        if !self.destination_done && socket.can_send() {
            wanted |= PollFlags::IN;
        }
        if !self.broken && socket.recv_queue() > 0 {
            wanted |= PollFlags::OUT;
        }
        wanted
    }

    /// Takes a packet of the container.
    pub(super) fn receive(&mut self, wire: &mut Wire<'_>, packet: &[u8]) {
        // Until then the container can only repeat its request.
        if self.request.is_none() {
            let now = wire.time(Instant::now());
            self.interface.poll_ingress_single(
                now,
                &mut wire.device(Some(packet)),
                &mut self.sockets,
            );
        }
    }

    /// Moves data and does everything that is due. Returns `false` when the
    /// connection has ended.
    ///
    /// # Errors
    ///
    /// Fails with the request of the container if the destination cannot be
    /// reached.
    pub(super) fn advance(&mut self, wire: &mut Wire<'_>) -> Result<bool, (Vec<u8>, io::Error)> {
        if let Some(request) = self.request.take() {
            if let Some(error) = self.stream.take_error().unwrap_or_else(Some) {
                return Err((request, error));
            }
            self.receive(wire, &request);
        }
        self.send_to_destination();
        self.send_to_container();

        let now = Instant::now();
        let time = wire.time(now);
        self.interface
            .poll(time, &mut wire.device(None), &mut self.sockets);
        let delay = self.interface.poll_delay(time, &self.sockets);
        self.due = delay.map(|delay| now + Duration::from(delay));

        let socket = self.sockets.get_mut::<Socket<'_>>(self.socket);
        if socket.state() != State::SynReceived {
            // It would also end connections that are just not used.
            socket.set_timeout(None);
        }
        // It listens again if the container takes its request back.
        let ended = matches!(
            socket.state(),
            State::Closed | State::TimeWait | State::Listen
        ) && (self.broken || socket.recv_queue() == 0);
        if ended && !(self.container_done && self.destination_done) {
            // Closing the stream then tells the destination to give up too.
            let _ = sockopt::set_socket_linger(&self.stream, Some(Duration::ZERO));
        }
        Ok(!ended)
    }

    /// Whether the destination has not yet got everything.
    pub(super) fn has_data(&self) -> bool {
        let socket = self.sockets.get::<Socket<'_>>(self.socket);
        self.request.is_none() && !self.broken && socket.recv_queue() > 0
    }

    pub(super) fn send_to_destination(&mut self) {
        let socket = self.sockets.get_mut::<Socket<'_>>(self.socket);
        while socket.can_recv() {
            let written = socket.recv(|data| {
                if self.broken {
                    return (data.len(), Ok(()));
                }
                match self.stream.write(data) {
                    Ok(length) => (length, Ok(())),
                    Err(error) => (0, Err(error)),
                }
            });
            match written {
                Ok(Ok(())) => {}
                Ok(Err(error)) if error.kind() == io::ErrorKind::WouldBlock => return,
                Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
                Ok(Err(_)) => self.broken = true,
                Err(_) => break,
            }
        }
        if !self.container_done && socket.recv(|_| (0, ())) == Err(RecvError::Finished) {
            self.container_done = true;
            let _ = self.stream.shutdown(Shutdown::Write);
        }
    }

    fn send_to_container(&mut self) {
        let socket = self.sockets.get_mut::<Socket<'_>>(self.socket);
        while !self.destination_done && socket.can_send() {
            let read = socket.send(|space| match self.stream.read(space) {
                Ok(length) => (length, Ok(length)),
                Err(error) => (0, Err(error)),
            });
            match read {
                Ok(Ok(0)) => self.destination_done = true,
                Ok(Ok(_)) => {}
                Ok(Err(error)) if error.kind() == io::ErrorKind::WouldBlock => return,
                Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
                Ok(Err(_)) => {
                    self.broken = true;
                    self.destination_done = true;
                }
                Err(_) => break,
            }
        }
        if !self.destination_done {
            return;
        }
        if !self.broken {
            socket.close();
        } else if socket.send_queue() == 0 {
            // Only now, because it discards what is still on its way.
            socket.abort();
        }
    }
}
