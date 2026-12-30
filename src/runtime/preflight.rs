//! Checks that the host can run containers, before anything is created.

use std::path::Path;

use rustix::io::Errno;
use rustix::mount::FsOpenFlags;
use thiserror::Error;

/// First kernel in which overlayfs takes any number of layers with paths of any
/// length.
const MINIMUM_KERNEL: (u32, u32) = (6, 8);

const NAMESPACES: [&str; 6] = ["cgroup", "ipc", "mnt", "net", "pid", "uts"];

/// What the host lacks.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum HostError {
    #[error(
        "Linux {}.{} or newer is required, but this host runs {current}",
        MINIMUM_KERNEL.0,
        MINIMUM_KERNEL.1
    )]
    OldKernel { current: String },
    #[error("cgroup v2 is required, but it is not mounted at /sys/fs/cgroup")]
    NoCgroup2,
    #[error("the kernel does not support {0} namespaces")]
    NoNamespace(&'static str),
    #[error("the kernel does not support overlayfs")]
    NoOverlay,
}

/// The features of a host that matter.
#[derive(Clone, Debug)]
pub struct Host {
    /// As shown by `uname -r`.
    pub kernel: String,
    pub cgroup2: bool,
    /// First namespace type that is missing.
    pub missing_namespace: Option<&'static str>,
    pub overlay: bool,
}

impl Host {
    /// Looks at this host.
    pub fn detect() -> Self {
        Self {
            kernel: rustix::system::uname()
                .release()
                .to_string_lossy()
                .into_owned(),
            // Opening it loads the module if necessary. Without permission the
            // answer is unknown, and the mount will tell.
            overlay: rustix::mount::fsopen("overlay", FsOpenFlags::FSOPEN_CLOEXEC).err()
                != Some(Errno::NODEV),
            ..Self::inspect(Path::new("/"))
        }
    }

    /// Reads `/proc` and `/sys` below another root. The kernel version is not
    /// there, so it stays empty.
    fn inspect(root: &Path) -> Self {
        Self {
            kernel: String::new(),
            cgroup2: root.join("sys/fs/cgroup/cgroup.controllers").exists(),
            missing_namespace: NAMESPACES
                .into_iter()
                .find(|name| !root.join("proc/self/ns").join(name).exists()),
            overlay: true,
        }
    }

    /// Checks that containers can run.
    ///
    /// # Errors
    ///
    /// Returns the first thing that is missing.
    pub fn check(&self) -> Result<(), HostError> {
        // A version that cannot be read is not a reason to refuse.
        if parse_version(&self.kernel).is_some_and(|version| version < MINIMUM_KERNEL) {
            return Err(HostError::OldKernel {
                current: self.kernel.clone(),
            });
        }
        if !self.cgroup2 {
            return Err(HostError::NoCgroup2);
        }
        if let Some(name) = self.missing_namespace {
            return Err(HostError::NoNamespace(name));
        }
        if !self.overlay {
            return Err(HostError::NoOverlay);
        }
        Ok(())
    }
}

/// Major and minor number of, for example, `6.18.33.2-microsoft-standard-WSL2`.
fn parse_version(release: &str) -> Option<(u32, u32)> {
    let mut numbers = release.split(|c: char| !c.is_ascii_digit());
    Some((numbers.next()?.parse().ok()?, numbers.next()?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn good() -> Host {
        Host {
            kernel: "6.8.0".to_owned(),
            cgroup2: true,
            missing_namespace: None,
            overlay: true,
        }
    }

    /// AC-004-5
    #[test]
    fn old_kernels_are_refused_with_both_versions() {
        for kernel in [
            "6.7.12-generic",
            "5.15.167.4-microsoft-standard-WSL2",
            "4.19",
        ] {
            let host = Host {
                kernel: kernel.to_owned(),
                ..good()
            };
            let message = host.check().unwrap_err().to_string();
            assert!(message.contains(kernel), "{message}");
            assert!(message.contains("6.8"), "{message}");
        }
        for kernel in [
            "6.8",
            "6.8-rc1",
            "6.18.33.2-microsoft-standard-WSL2",
            "7.0.1",
            "?",
        ] {
            let host = Host {
                kernel: kernel.to_owned(),
                ..good()
            };
            assert_eq!(host.check(), Ok(()), "{kernel}");
        }
    }

    /// AC-004-3
    #[test]
    fn missing_features_are_named() {
        for (host, expected) in [
            (
                Host {
                    cgroup2: false,
                    ..good()
                },
                "cgroup v2",
            ),
            (
                Host {
                    missing_namespace: Some("pid"),
                    ..good()
                },
                "pid",
            ),
            (
                Host {
                    overlay: false,
                    ..good()
                },
                "overlayfs",
            ),
        ] {
            let message = host.check().unwrap_err().to_string();
            assert!(message.contains(expected), "{message}");
        }
    }

    #[test]
    fn features_are_found_in_the_file_system() {
        let root = tempfile::tempdir().unwrap();
        let host = Host::inspect(root.path());
        assert!(!host.cgroup2);
        assert_eq!(host.missing_namespace, Some("cgroup"));

        fs::create_dir_all(root.path().join("sys/fs/cgroup")).unwrap();
        fs::write(root.path().join("sys/fs/cgroup/cgroup.controllers"), "").unwrap();
        fs::create_dir_all(root.path().join("proc/self/ns")).unwrap();
        for name in NAMESPACES {
            fs::write(root.path().join("proc/self/ns").join(name), "").unwrap();
        }
        let host = Host::inspect(root.path());
        assert!(host.cgroup2);
        assert_eq!(host.missing_namespace, None);
    }
}
