//! Uses the network from inside a container, for tests. The other side is
//! `tests/common/network.rs`.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let number = |text: &str| text.parse().unwrap();
    let result = match args[..] {
        ["tcp", address] => TcpStream::connect(address).map(|_| "connected".to_owned()),
        ["udp", address, text] => ask(address, text),
        ["tell", address, text] => tell(address, text),
        ["lookup", name] => lookup(name),
        ["get", address, length] => get(address, number(length), Duration::ZERO),
        ["get-late", address, length] => get(address, number(length), Duration::from_secs(1)),
        ["put", address, length] => put(address, number(length)),
        ["get-reset", address, length] => get_reset(address, number(length)),
        ["reset", address] => reset(address),
        ["many", address, count, length] => many(address, number(count), number(length)),
        ["listen", port] => listen(port),
        _ => panic!("unknown arguments: {args:?}"),
    };
    match result {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!("{:?}", error.kind());
            ExitCode::FAILURE
        }
    }
}

fn tell(address: &str, text: &str) -> io::Result<String> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.send_to(text.as_bytes(), address)?;
    Ok("sent".to_owned())
}

fn ask(address: &str, text: &str) -> io::Result<String> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.connect(address)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.send(text.as_bytes())?;
    let mut buffer = vec![0; 65535];
    let length = socket.recv(&mut buffer)?;
    Ok(String::from_utf8_lossy(&buffer[..length]).into_owned())
}

fn lookup(name: &str) -> io::Result<String> {
    let addresses = (name, 0).to_socket_addrs()?;
    let addresses: Vec<String> = addresses.map(|a| a.ip().to_string()).collect();
    Ok(addresses.join(" "))
}

fn request(address: &str, kind: u8, length: u64) -> io::Result<TcpStream> {
    let mut stream = TcpStream::connect(address)?;
    let mut message = vec![kind];
    message.extend(length.to_le_bytes());
    stream.write_all(&message)?;
    Ok(stream)
}

/// What the byte at this position has to be.
fn pattern(position: u64) -> u8 {
    (position % 251) as u8
}

/// Reads until the end. Returns how much there was and how it ended.
fn check(stream: &mut TcpStream) -> (u64, io::Result<()>) {
    let mut buffer = vec![0; 64 * 1024];
    let mut position = 0;
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return (position, Ok(())),
            Ok(length) => {
                for byte in &buffer[..length] {
                    assert_eq!(*byte, pattern(position), "at {position}");
                    position += 1;
                }
            }
            Err(error) => return (position, Err(error)),
        }
    }
}

fn get(address: &str, length: u64, pause: Duration) -> io::Result<String> {
    let mut stream = request(address, b'g', length)?;
    thread::sleep(pause);
    let (received, end) = check(&mut stream);
    end?;
    Ok(format!("got {received}"))
}

/// Everything before the reset has to arrive too.
fn get_reset(address: &str, length: u64) -> io::Result<String> {
    let mut stream = request(address, b'r', length)?;
    let (received, end) = check(&mut stream);
    Ok(format!(
        "got {received}, then {:?}",
        end.unwrap_err().kind()
    ))
}

/// The answer comes after our half of the connection is closed.
fn put(address: &str, length: u64) -> io::Result<String> {
    let mut stream = request(address, b'p', length)?;
    let mut position = 0;
    while position < length {
        let end = length.min(position + 64 * 1024);
        let data: Vec<u8> = (position..end).map(pattern).collect();
        stream.write_all(&data)?;
        position = end;
    }
    stream.shutdown(Shutdown::Write)?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer)
}

fn reset(address: &str) -> io::Result<String> {
    let mut stream = request(address, b'w', 0)?;
    stream.read_exact(&mut [0])?;
    rustix::net::sockopt::set_socket_linger(&stream, Some(Duration::ZERO))?;
    Ok("reset".to_owned())
}

fn many(address: &str, count: u64, length: u64) -> io::Result<String> {
    let good = thread::scope(|scope| {
        let threads: Vec<_> = (0..count)
            .map(|index| {
                let work = move || match index % 2 {
                    0 => get(address, length, Duration::ZERO),
                    _ => put(address, length),
                };
                thread::Builder::new()
                    .stack_size(256 * 1024)
                    .spawn_scoped(scope, work)
                    .unwrap()
            })
            .collect();
        let expected = format!("got {length}");
        let results = threads.into_iter().map(|thread| thread.join().unwrap());
        results
            .filter(|result| result.as_ref().is_ok_and(|text| *text == expected))
            .count()
    });
    Ok(format!("{good} good"))
}

fn listen(port: &str) -> io::Result<String> {
    let listener = TcpListener::bind(format!("0.0.0.0:{port}"))?;
    let _client = TcpStream::connect(format!("127.0.0.1:{port}"))?;
    listener.accept()?;
    println!("listening");
    thread::sleep(Duration::from_secs(60));
    Ok(String::new())
}
