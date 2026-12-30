//! Containers without root: everything that a user namespace with one user can
//! show. `m1_root.rs` repeats it with real root.

mod common;

use rocker::Privilege;

// `cfg(all())` is always true.
common::scenarios::test_scenarios!(Privilege::Unprivileged, [cfg(all())]);
