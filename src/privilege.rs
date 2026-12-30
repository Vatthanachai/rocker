use serde::{Deserialize, Serialize};

/// How much rocker may do on this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Privilege {
    /// Real root. This is what the `rocker` command always uses.
    Root,
    /// Root inside a user namespace with a single mapped user. It exists so that
    /// tests can run most of rocker without root:
    ///
    /// - layers lose owners, device nodes and file capabilities, and use
    ///   `user.` instead of `trusted.` attributes for overlayfs;
    /// - containers get no cgroup, and `/dev` uses the device nodes of the host.
    Unprivileged,
}
