//! Where the traffic of a container may go.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};

use super::{ADDRESS, NAME_SERVERS, PREFIX_LENGTH};
use crate::sys;

const DNS_PORT: u16 = 53;

/// How long to believe that the host has not changed. Asking takes milliseconds
/// in WSL2, during which nothing else happens.
const REFRESH: Duration = Duration::from_secs(1);

/// Decides about destinations.
#[derive(Debug, Default)]
pub(super) struct Targets {
    /// Networks that only the host itself can reach.
    loopback: Option<(Instant, Vec<Network>)>,
}

type Network = (Ipv4Addr, Ipv4Addr);

impl Targets {
    /// The address to use on the host for something the container wants to
    /// reach. `None` for everything that only the host itself may use.
    ///
    /// Other addresses of the host stay reachable, as with Docker.
    pub(super) fn find(&mut self, wanted: SocketAddrV4) -> Option<SocketAddr> {
        let address = *wanted.ip();
        if let Some(index) = NAME_SERVERS.iter().position(|server| *server == address) {
            // Read every time, because it changes when the host changes networks.
            let settings = fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
            let server = name_servers(&settings).get(index).copied();
            return server
                .filter(|_| wanted.port() == DNS_PORT)
                .map(|server| SocketAddr::new(server, DNS_PORT));
        }
        let own = (ADDRESS, Ipv4Addr::from(u32::MAX << (32 - PREFIX_LENGTH)));
        if is_special(address) || contains(own, address) {
            return None;
        }
        // Without the list nothing is known to be safe.
        let mut loopback = self.loopback()?.iter();
        (!loopback.any(|network| contains(*network, address))).then_some(SocketAddr::V4(wanted))
    }

    fn loopback(&mut self) -> Option<&[Network]> {
        let fresh = |(read, _): &(Instant, _)| read.elapsed() < REFRESH;
        if !self.loopback.as_ref().is_some_and(fresh) {
            let networks = sys::loopback_networks().ok();
            self.loopback = networks.map(|networks| (Instant::now(), networks));
        }
        self.loopback.as_ref().map(|(_, networks)| &networks[..])
    }
}

fn contains((network, mask): Network, address: Ipv4Addr) -> bool {
    address & mask == network & mask
}

/// Addresses that never stand for another machine. For the kernel some of them
/// mean this one.
fn is_special(address: Ipv4Addr) -> bool {
    let first = address.octets()[0];
    first == 0 || address.is_loopback() || first >= 224
}

/// The name servers in a `resolv.conf`, as a resolver would use them.
pub(super) fn name_servers(settings: &str) -> Vec<IpAddr> {
    let mut servers: Vec<IpAddr> = settings
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("nameserver")).then(|| words.next())?
        })
        .filter_map(|address| address.parse().ok())
        .take(NAME_SERVERS.len())
        .collect();
    if servers.is_empty() {
        servers.push(Ipv4Addr::LOCALHOST.into());
    }
    servers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_of_the_host_itself_are_refused() {
        let mut targets = Targets::default();
        for address in [
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "127.0.0.53",
            "127.255.255.254",
            "10.0.2.2",
            "10.0.2.100",
            "10.0.2.255",
            "224.0.0.251",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            let wanted = SocketAddrV4::new(address.parse().unwrap(), 80);
            assert_eq!(targets.find(wanted), None, "{address}");
        }
        // In WSL2 this includes the name server of the host.
        for (address, _) in sys::loopback_networks().unwrap() {
            assert_eq!(
                targets.find(SocketAddrV4::new(address, 53)),
                None,
                "{address}"
            );
        }
        for address in ["192.0.2.1", "10.0.3.1", "169.254.169.254"] {
            let wanted = SocketAddrV4::new(address.parse().unwrap(), 80);
            assert_eq!(targets.find(wanted), Some(wanted.into()), "{address}");
        }
    }

    #[test]
    fn name_servers_are_only_that() {
        let settings = fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
        let servers = name_servers(&settings);
        let mut targets = Targets::default();
        for (index, address) in NAME_SERVERS.into_iter().enumerate() {
            let expected = servers.get(index).map(|ip| SocketAddr::new(*ip, 53));
            assert_eq!(targets.find(SocketAddrV4::new(address, 53)), expected);
            assert_eq!(targets.find(SocketAddrV4::new(address, 80)), None);
        }
        let settings = "nameserver\nnameserver x\n;nameserver 1.1.1.1\nnameserver ::1 # x\n";
        assert_eq!(name_servers(settings), ["::1".parse::<IpAddr>().unwrap()]);
        assert_eq!(name_servers(""), [Ipv4Addr::LOCALHOST]);
    }
}
