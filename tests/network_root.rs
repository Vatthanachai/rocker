//! The network of containers with real root. How to run it is described in
//! `readme.md`.

mod common;

use std::process::Command;

use common::container::{Rocker, network_layer, tools_layer};
use common::network::Server;
use rocker::Privilege;
use serde_json::json;

// Everything that also works in a user namespace, again with real root.
common::network::test_networks!(Privilege::Root, [ignore = "requires root"]);

/// The settings of the host that other ways to a network would change.
fn host_network() -> String {
    let mut all = std::fs::read_to_string("/proc/sys/net/ipv4/ip_forward").unwrap();
    for what in ["link", "address", "rule"] {
        let output = Command::new("ip").args(["-br", what]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        all += &String::from_utf8(output.stdout).unwrap();
    }
    all
}

/// ADR-0004
#[test]
#[ignore = "requires root"]
fn nothing_on_the_host_changes() {
    let rocker = Rocker::new(Privilege::Root);
    let config = json!({"Env": ["PATH=/bin"]});
    let image = rocker.image("network", config, &[tools_layer(), network_layer()]);
    let server = Server::start(common::network::host_address());
    let address = server.address.to_string();
    let before = host_network();
    let script = format!("rocker-net get {address} 1000 && echo running && sleep 60");
    let args = ["run", "--name", "web", &image, "sh", "-c", &script];
    let mut container = rocker.start(&args);
    assert_eq!(container.line(), "got 1000");
    assert_eq!(container.line(), "running");
    assert_eq!(host_network(), before);
    rocker.rocker(&["rm", "-f", "web"]).ok();
    assert_eq!(host_network(), before);
}

#[test]
#[ignore = "requires root"]
fn commands_as_another_user_have_a_network() {
    let rocker = Rocker::new(Privilege::Root);
    let config = json!({"Env": ["PATH=/bin"]});
    let image = rocker.image("network", config, &[tools_layer(), network_layer()]);
    let server = Server::start(common::network::host_address());
    let address = server.address.to_string();
    let args = ["run", "--rm", "-u", "10001", &image, "rocker-net"];
    let get = [&args[..], &["get", &address, "1000"]].concat();
    assert_eq!(rocker.rocker(&get).ok(), "got 1000\n");
    // Has to be able to read the files, too.
    let lookup = [&args[..], &["lookup", "localhost"]].concat();
    assert!(rocker.rocker(&lookup).ok().contains("127.0.0.1"));
}
