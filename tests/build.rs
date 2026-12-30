//! Builds without root. `m2a_root.rs` repeats them with real root.

mod common;

use rocker::Privilege;

// `cfg(all())` is always true.
common::builds::test_builds!(Privilege::Unprivileged, [cfg(all())]);
