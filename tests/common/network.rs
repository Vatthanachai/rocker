//! What the network of containers has to do, with servers on this machine. Every
//! scenario runs both without root, in a user namespace, and with root.

use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::container::{Rocker, network_layer, tools_layer};
use super::layer::Layer;
use super::list;

/// Turns every scenario into a test with the given attribute.
macro_rules! test_networks {
    ($mode:expr, $attribute:tt) => {
        $crate::common::network::test_networks! { $mode, $attribute:
            data_arrives_in_both_directions,
            a_container_that_does_not_read_is_waited_for,
            resets_are_passed_on,
            unused_ports_refuse,
            many_connections_work_at_the_same_time,
            datagrams_are_answered,
            services_of_the_host_itself_are_out_of_reach,
            containers_can_use_the_same_port,
            a_container_cannot_change_its_network,
            names_of_the_container_are_known,
            network_files_never_become_part_of_an_image,
            network_files_replace_whatever_the_image_has,
            commands_of_a_build_have_a_network,
            open_connections_do_not_delay_the_end,
        }
    };
    ($mode:expr, $attribute:tt: $($name:ident,)*) => {$(
        #[test]
        # $attribute
        fn $name() {
            $crate::common::network::$name(&$crate::common::container::Rocker::new($mode));
        }
    )*};
}
pub(crate) use test_networks;

/// An address of this machine that others could use too.
pub fn host_address() -> Ipv4Addr {
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    // Reserved for documentation. This only chooses a route and sends nothing.
    socket.connect("192.0.2.1:9").unwrap();
    match socket.local_addr().unwrap().ip() {
        IpAddr::V4(address) => address,
        IpAddr::V6(_) => unreachable!(),
    }
}

fn pattern(position: u64) -> u8 {
    (position % 251) as u8
}

/// Answers the requests of `rocker-net`. Tells how each connection has ended.
pub struct Server {
    pub address: SocketAddr,
    ends: Receiver<String>,
}

impl Server {
    pub fn start(address: Ipv4Addr) -> Self {
        let listener = TcpListener::bind((address, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, ends) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let sender = sender.clone();
                thread::spawn(move || serve(stream.unwrap(), &sender));
            }
        });
        Self { address, ends }
    }

    fn end(&self) -> String {
        self.ends.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    /// Whether nobody has connected so far.
    fn is_untouched(&self) -> bool {
        self.ends.recv_timeout(Duration::from_millis(100)).is_err()
    }
}

fn serve(mut stream: TcpStream, ends: &Sender<String>) {
    let mut request = [0; 9];
    if stream.read_exact(&mut request).is_err() {
        let _ = ends.send("no request".to_owned());
        return;
    }
    let length = u64::from_le_bytes(request[1..].try_into().unwrap());
    let end = match request[0] {
        b'g' => format!("{:?}", send(&mut stream, length).map_err(|e| e.kind())),
        b'r' => {
            send(&mut stream, length).unwrap();
            // The reset would overtake what is still in the buffers here.
            thread::sleep(Duration::from_millis(300));
            let now = Some(Duration::ZERO);
            rustix::net::sockopt::set_socket_linger(&stream, now).unwrap();
            "reset".to_owned()
        }
        b'p' => {
            let received = receive(&mut stream);
            let _ = write!(stream, "got {received}");
            let _ = stream.shutdown(Shutdown::Write);
            format!("got {received}")
        }
        b'w' => {
            stream.write_all(b"x").unwrap();
            format!("{:?}", stream.read(&mut [0]).map_err(|e| e.kind()))
        }
        other => panic!("{other}"),
    };
    let _ = ends.send(end);
}

fn send(stream: &mut TcpStream, length: u64) -> std::io::Result<()> {
    let mut position = 0;
    while position < length {
        let end = length.min(position + 64 * 1024);
        let data: Vec<u8> = (position..end).map(pattern).collect();
        stream.write_all(&data)?;
        position = end;
    }
    Ok(())
}

fn receive(stream: &mut TcpStream) -> u64 {
    let mut buffer = vec![0; 64 * 1024];
    let mut position = 0;
    loop {
        let length = stream.read(&mut buffer).unwrap();
        if length == 0 {
            return position;
        }
        for byte in &buffer[..length] {
            assert_eq!(*byte, pattern(position));
            position += 1;
        }
    }
}

/// An image with `rocker-net`.
fn image(rocker: &Rocker) -> String {
    let config = json!({"Env": ["PATH=/bin"]});
    rocker.image("network", config, &[tools_layer(), network_layer()])
}

/// Runs `rocker-net` and returns what it says.
fn net(rocker: &Rocker, image: &str, args: &[&str]) -> String {
    let mut all = vec!["run", "--rm", image, "rocker-net"];
    all.extend(args);
    let ran = rocker.rocker(&all);
    assert_eq!(ran.stderr, "", "{ran:?}");
    ran.stdout.trim_end().to_owned()
}

/// Includes closing only one half of a connection.
pub fn data_arrives_in_both_directions(rocker: &Rocker) {
    let image = image(rocker);
    let server = Server::start(host_address());
    let address = server.address.to_string();
    for length in ["0", "1", "20000000"] {
        let expected = format!("got {length}");
        for command in ["get", "put"] {
            assert_eq!(net(rocker, &image, &[command, &address, length]), expected);
        }
    }
}

/// Neither is data lost, nor does the server get rid of all of it right away.
pub fn a_container_that_does_not_read_is_waited_for(rocker: &Rocker) {
    let image = image(rocker);
    let server = Server::start(host_address());
    let address = server.address.to_string();
    let length = 40_000_000;
    let args = [
        "run",
        "--rm",
        &image,
        "rocker-net",
        "get-late",
        &address,
        &length.to_string(),
    ];
    let start = Instant::now();
    let mut container = rocker.start(&args);
    // More than all buffers can hold.
    assert_eq!(server.end(), "Ok(())");
    assert!(start.elapsed() > Duration::from_secs(1));
    assert_eq!(container.line(), format!("got {length}"));
}

pub fn resets_are_passed_on(rocker: &Rocker) {
    let image = image(rocker);
    let server = Server::start(host_address());
    let address = server.address.to_string();
    let output = net(rocker, &image, &["get-reset", &address, "300000"]);
    assert_eq!(output, "got 300000, then ConnectionReset");
    assert_eq!(server.end(), "reset");
    assert_eq!(net(rocker, &image, &["reset", &address]), "reset");
    assert_eq!(server.end(), "Err(ConnectionReset)");
}

pub fn unused_ports_refuse(rocker: &Rocker) {
    let image = image(rocker);
    // Was free a moment ago.
    let free = TcpListener::bind((host_address(), 0)).unwrap();
    let address = free.local_addr().unwrap().to_string();
    drop(free);
    let refused = "ConnectionRefused";
    assert_eq!(net(rocker, &image, &["tcp", &address]), refused);
    assert_eq!(net(rocker, &image, &["udp", &address, "x"]), refused);
}

pub fn many_connections_work_at_the_same_time(rocker: &Rocker) {
    let image = image(rocker);
    let server = Server::start(host_address());
    let address = server.address.to_string();
    let output = net(rocker, &image, &["many", &address, "300", "300000"]);
    assert_eq!(output, "300 good");
}

pub fn datagrams_are_answered(rocker: &Rocker) {
    let image = image(rocker);
    let socket = UdpSocket::bind((host_address(), 0)).unwrap();
    let address = socket.local_addr().unwrap().to_string();
    let (sender, told) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = [0; 65535];
        while let Ok((length, from)) = socket.recv_from(&mut buffer) {
            if buffer.starts_with(b"told") {
                sender.send(length).unwrap();
            } else {
                socket.send_to(&buffer[..length], from).unwrap();
            }
        }
    });
    for length in [0, 1, 1500, 60_000] {
        let text = "x".repeat(length);
        assert_eq!(net(rocker, &image, &["udp", &address, &text]), text);
    }
    // Even if the container ends right after sending it.
    for _ in 0..5 {
        net(rocker, &image, &["tell", &address, "told"]);
        assert_eq!(told.recv_timeout(Duration::from_secs(5)), Ok(4));
    }
}

/// Other ways to write a packet are covered by the tests of
/// `runtime::network::stack`.
pub fn services_of_the_host_itself_are_out_of_reach(rocker: &Rocker) {
    let image = image(rocker);
    let server = Server::start(Ipv4Addr::LOCALHOST);
    let everywhere = Server::start(Ipv4Addr::UNSPECIFIED);
    let datagrams = UdpSocket::bind("127.0.0.1:0").unwrap();
    let wait = Some(Duration::from_millis(100));
    datagrams.set_read_timeout(wait).unwrap();
    for host in [
        "127.0.0.1",
        "127.0.0.53",
        "0.0.0.0",
        "10.0.2.2",
        "10.0.2.3",
        "10.255.255.254",
        "[::1]",
        "[::ffff:127.0.0.1]",
        "[::ffff:10.0.2.2]",
    ] {
        if host == "10.255.255.254" && !is_loopback(host) {
            // Only WSL2 has it. Elsewhere it may be a machine of somebody.
            continue;
        }
        for port in [server.address.port(), everywhere.address.port(), 53] {
            let address = format!("{host}:{port}");
            if host == "10.0.2.3" && port == 53 {
                // The one exception.
                continue;
            }
            let output = net(rocker, &image, &["tcp", &address]);
            assert_eq!(output, "ConnectionRefused", "{address}");
        }
        if !host.starts_with('[') {
            let port = datagrams.local_addr().unwrap().port();
            net(rocker, &image, &["udp", &format!("{host}:{port}"), "x"]);
        }
    }
    assert!(server.is_untouched());
    assert!(everywhere.is_untouched());
    assert!(datagrams.recv(&mut [0]).is_err());
    // As with Docker, what everybody can reach stays reachable.
    let address = SocketAddr::from((host_address(), everywhere.address.port()));
    let output = net(rocker, &image, &["tcp", &address.to_string()]);
    assert_eq!(output, "connected");
}

fn is_loopback(address: &str) -> bool {
    let routes = fs::read_to_string("/proc/net/fib_trie").unwrap();
    routes.contains(address)
}

/// AC-011-3
pub fn containers_can_use_the_same_port(rocker: &Rocker) {
    let image = image(rocker);
    // Fails if something else already uses it, which is just as good.
    let _host = TcpListener::bind("0.0.0.0:8080");
    let args = ["run", "--rm", &image, "rocker-net", "listen", "8080"];
    let mut containers = [rocker.start(&args), rocker.start(&args)];
    for container in &mut containers {
        assert_eq!(container.line(), "listening");
    }
    assert!(containers.iter_mut().all(|c| c.is_running()));
}

pub fn a_container_cannot_change_its_network(rocker: &Rocker) {
    let image = image(rocker);
    let script = "ls /dev/net || echo no device; \
                  for fd in /proc/self/fd/* /proc/1/fd/*; do readlink $fd; done; \
                  while read name value; do [ $name != CapBnd: ] || echo caps $value; done \
                  < /proc/self/status; cat /sys/class/net/eth0/tx_queue_len; \
                  echo 1400 > /sys/class/net/eth0/mtu || echo read-only";
    let output = rocker.rocker(&["run", "--rm", &image, "sh", "-c", script]);
    let output = output.ok();
    assert!(output.starts_with("no device\n"), "{output}");
    assert!(!output.contains("tun"), "{output}");
    assert!(output.ends_with("10000\nread-only\n"), "{output}");
    let caps = output.lines().find_map(|line| line.strip_prefix("caps "));
    let caps = u64::from_str_radix(caps.unwrap(), 16).unwrap();
    let net_admin = 1 << 12;
    assert_eq!(caps & net_admin, 0);
}

pub fn names_of_the_container_are_known(rocker: &Rocker) {
    let image = image(rocker);
    let script = "rocker-net lookup localhost; rocker-net lookup $(hostname); \
                  cat /etc/resolv.conf; stat -c '%a %u:%g' /etc/hosts /etc/resolv.conf";
    let output = rocker.rocker(&["run", "--rm", &image, "sh", "-c", script]);
    let output = output.ok();
    let lines: Vec<&str> = output.lines().collect();
    assert!(lines[0].contains("127.0.0.1"), "{output}");
    assert_eq!(lines[1], "10.0.2.100");
    assert_eq!(lines[2], "nameserver 10.0.2.3");
    assert!(output.ends_with("644 0:0\n644 0:0\n"), "{output}");
    // Nobody else sees the changes of a container.
    let script = "echo changed > /etc/hosts; cat /etc/hosts";
    let run = ["run", "--rm", &image, "sh", "-c", script];
    assert_eq!(rocker.rocker(&run).ok(), "changed\n");
    let output = rocker.rocker(&["run", "--rm", &image, "cat", "/etc/hosts"]);
    assert!(output.ok().contains("localhost"));
}

pub fn network_files_never_become_part_of_an_image(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nRUN cat /etc/hosts\nRUN echo x >> /etc/hosts\n\
         RUN echo x > /etc/resolv.conf && echo y > /etc/other\nRUN chmod 750 /etc\nCOPY f /etc/hosts"
    );
    let output = rocker.build_with(&dockerfile, &[("f", "f")], &[]).ok();
    assert!(output.contains("\trocker-build\n"), "{output}");
    let layers = rocker.inspect("app:1")["RootFS"]["Layers"].take();
    let etc: Vec<Vec<String>> = layers
        .as_array()
        .unwrap()
        .iter()
        .map(|layer| {
            let hex = layer.as_str().unwrap().trim_start_matches("sha256:");
            list(&rocker.root().join("layers").join(hex).join("diff/etc"))
        })
        .collect();
    let expected = [&["group", "passwd"][..], &["other"], &[], &["hosts"]];
    assert_eq!(etc, expected);
    let output = rocker.shell("stat -c %a /etc; cat /etc/hosts").ok();
    assert!(output.starts_with("750\n127.0.0.1"), "{output}");
}

pub fn network_files_replace_whatever_the_image_has(rocker: &Rocker) {
    let config = json!({"Env": ["PATH=/bin"]});
    let files = Layer::new()
        .file("etc/hosts", "old\n")
        .file("etc/resolv.conf", "old\n")
        .finish();
    let deleted = Layer::new()
        .file("etc/.wh.hosts", "")
        .file("etc/.wh.resolv.conf", "")
        .finish();
    let symlinks = Layer::new()
        .symlink("etc/hosts", "/run/nowhere")
        .symlink("etc/resolv.conf", "../run/nowhere")
        .finish();
    let no_etc = Layer::new().file(".wh.etc", "").finish();
    for (name, layers) in [
        ("files", vec![files.clone()]),
        ("deleted", vec![files.clone(), deleted]),
        ("symlinks", vec![symlinks]),
        ("no-etc", vec![files, no_etc]),
    ] {
        let mut all = vec![tools_layer()];
        all.extend(layers);
        let image = rocker.image(name, config.clone(), &all);
        let script = "cat /etc/hosts /etc/resolv.conf; ls /run || echo no run";
        let ran = rocker.rocker(&["run", "--rm", &image, "sh", "-c", script]);
        let output = ran.ok();
        assert!(output.contains("localhost"), "{name}: {output}");
        assert!(output.contains("nameserver 10.0.2.3\n"), "{name}: {output}");
        assert!(!output.contains("old"), "{name}: {output}");
        assert!(output.ends_with("no run\n"), "{name}: {output}");
    }
    // An image without a usable directory still runs.
    let file = Layer::new().file(".wh.etc", "").finish();
    let odd = Layer::new().symlink("etc", "/bin").finish();
    let image = rocker.image("odd", config, &[tools_layer(), file, odd]);
    rocker
        .rocker(&["run", "--rm", &image, "ls", "/etc/ls"])
        .ok();
}

/// REQ-011 for `RUN`
pub fn commands_of_a_build_have_a_network(rocker: &Rocker) {
    let image = image(rocker);
    let server = Server::start(host_address());
    let address = server.address;
    let dockerfile = format!(
        "FROM {image}\nRUN rocker-net get {address} 100000 && rocker-net put {address} 100000\n\
         RUN readlink /proc/self/ns/net"
    );
    let ran = rocker.build(&dockerfile);
    assert_eq!(ran.stderr, "", "{ran:?}");
    let output = ran.ok();
    assert_eq!(output.matches("got 100000\n").count(), 2, "{output}");
    let host = fs::read_link("/proc/self/ns/net").unwrap();
    assert!(!output.contains(host.to_str().unwrap()), "{output}");
}

pub fn open_connections_do_not_delay_the_end(rocker: &Rocker) {
    let image = image(rocker);
    let server = Server::start(host_address());
    let endless = format!("{} 1000000000000", server.address);
    let script = format!("rocker-net get {endless} & rocker-net put {endless} & sleep 0.5; exit 7");
    let start = Instant::now();
    let ran = rocker.rocker(&["run", "--rm", &image, "sh", "-c", &script]);
    assert_eq!((ran.code, ran.stderr.as_str()), (Some(7), ""));
    assert!(start.elapsed() < Duration::from_secs(5));
    // The server notices as well.
    server.end();
}
