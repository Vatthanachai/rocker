//! The network of containers without root. `network_root.rs` repeats it with
//! real root.

mod common;

use rocker::Privilege;

// `cfg(all())` is always true.
common::network::test_networks!(Privilege::Unprivileged, [cfg(all())]);
