//! Image names such as `alpine`, `ghcr.io/org/app:1.0` or `alpine@sha256:...`.

use std::fmt;
use std::str::FromStr;

use thiserror::Error;

use crate::digest::{Digest, DigestError};

const DOCKER_HUB: &str = "docker.io";
const DOCKER_HUB_API: &str = "registry-1.docker.io";

/// A fully resolved image name.
///
/// Short names are expanded the way Docker does it: `alpine` becomes
/// `docker.io/library/alpine:latest`. [`fmt::Display`] prints the full form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    registry: String,
    repository: String,
    version: Version,
}

/// What the reference selects inside its repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Version {
    Tag(String),
    Digest(Digest),
}

/// Why a name is not a valid image reference.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReferenceError {
    #[error("the name is empty")]
    Empty,
    #[error("invalid registry host {0:?}")]
    Registry(String),
    #[error("invalid repository {0:?}, use lowercase letters, digits and the separators . _ - /")]
    Repository(String),
    #[error("invalid tag {0:?}")]
    Tag(String),
    #[error(transparent)]
    Digest(#[from] DigestError),
}

impl Reference {
    /// Registry host as written in full image names, for example `docker.io`.
    pub fn registry(&self) -> &str {
        &self.registry
    }

    /// Repository path, for example `library/alpine`.
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// The tag or digest being requested.
    pub fn version(&self) -> &Version {
        &self.version
    }

    /// The value used in registry URLs for the tag or digest.
    pub fn version_text(&self) -> String {
        match &self.version {
            Version::Tag(tag) => tag.clone(),
            Version::Digest(digest) => digest.to_string(),
        }
    }

    /// Base URL of the registry API. Plain HTTP is used only for registries on
    /// this machine, as Docker does.
    pub fn api_base(&self) -> String {
        if self.registry == DOCKER_HUB {
            format!("https://{DOCKER_HUB_API}")
        } else if self.is_loopback() {
            format!("http://{}", self.registry)
        } else {
            format!("https://{}", self.registry)
        }
    }

    /// Whether the registry is on this machine.
    pub fn is_loopback(&self) -> bool {
        let host = self.registry.split(':').next().unwrap_or_default();
        host == "localhost"
            || host
                .parse::<std::net::Ipv4Addr>()
                .is_ok_and(|ip| ip.is_loopback())
    }

    /// The short form Docker shows, for example `alpine:latest`.
    pub fn familiar(&self) -> String {
        let separator = match self.version {
            Version::Tag(_) => ':',
            Version::Digest(_) => '@',
        };
        format!(
            "{}{separator}{}",
            self.familiar_repository(),
            self.version_text()
        )
    }

    /// Like [`Self::familiar`] without the tag or digest.
    pub fn familiar_repository(&self) -> String {
        if self.registry == DOCKER_HUB {
            let repository = &self.repository;
            repository
                .strip_prefix("library/")
                .unwrap_or(repository)
                .to_owned()
        } else {
            format!("{}/{}", self.registry, self.repository)
        }
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.registry, self.repository)?;
        match &self.version {
            Version::Tag(tag) => write!(f, ":{tag}"),
            Version::Digest(digest) => write!(f, "@{digest}"),
        }
    }
}

impl FromStr for Reference {
    type Err = ReferenceError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        if input.is_empty() {
            return Err(ReferenceError::Empty);
        }
        let (name, digest) = match input.split_once('@') {
            Some((name, digest)) => (name, Some(digest.parse::<Digest>()?)),
            None => (input, None),
        };
        // A colon after the last slash starts a tag; before it, a port.
        let (path, tag) = match name.rsplit_once(':') {
            Some((path, tag)) if !tag.contains('/') => (path, Some(tag)),
            _ => (name, None),
        };
        if let Some(tag) = tag
            && !is_tag(tag)
        {
            return Err(ReferenceError::Tag(tag.to_owned()));
        }

        let (registry, repository) = match path.split_once('/') {
            Some((host, rest)) if host.contains(['.', ':']) || host == "localhost" => (host, rest),
            _ => (DOCKER_HUB, path),
        };
        if !is_registry(registry) {
            return Err(ReferenceError::Registry(registry.to_owned()));
        }
        if !is_repository(repository) {
            return Err(ReferenceError::Repository(repository.to_owned()));
        }
        let registry = match registry {
            "index.docker.io" => DOCKER_HUB,
            other => other,
        };
        let repository = if registry == DOCKER_HUB && !repository.contains('/') {
            format!("library/{repository}")
        } else {
            repository.to_owned()
        };

        // As in Docker, a digest wins over a tag given together with it.
        let version = match digest {
            Some(digest) => Version::Digest(digest),
            None => Version::Tag(tag.unwrap_or("latest").to_owned()),
        };
        Ok(Self {
            registry: registry.to_owned(),
            repository,
            version,
        })
    }
}

fn is_tag(tag: &str) -> bool {
    tag.len() <= 128
        && !tag.is_empty()
        && !tag.starts_with(['.', '-'])
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn is_registry(registry: &str) -> bool {
    let (host, port) = match registry.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (registry, None),
    };
    let host_ok = host.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    let port_ok = port
        .is_none_or(|port| port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok());
    host_ok && port_ok
}

fn is_repository(repository: &str) -> bool {
    repository.len() <= 255 && repository.split('/').all(is_repository_component)
}

/// `[a-z0-9]+` runs joined by one `.`, one or two `_`, or any number of `-`.
fn is_repository_component(component: &str) -> bool {
    let is_word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let bytes = component.as_bytes();
    let (Some(&first), Some(&last)) = (bytes.first(), bytes.last()) else {
        return false;
    };
    is_word(first)
        && is_word(last)
        && bytes.split(|&b| is_word(b)).all(|separator| {
            matches!(separator, b"" | b"." | b"_" | b"__") || separator.iter().all(|&b| b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn parse(input: &str) -> Reference {
        input.parse().unwrap()
    }

    #[test]
    fn expands_short_names_like_docker() {
        for (input, full) in [
            ("alpine", "docker.io/library/alpine:latest"),
            ("alpine:3.22", "docker.io/library/alpine:3.22"),
            ("grafana/loki", "docker.io/grafana/loki:latest"),
            ("docker.io/alpine", "docker.io/library/alpine:latest"),
            ("index.docker.io/alpine", "docker.io/library/alpine:latest"),
            ("quay.io/a/b/c:v1", "quay.io/a/b/c:v1"),
            ("localhost/app", "localhost/app:latest"),
            ("localhost:5000/app", "localhost:5000/app:latest"),
            ("127.0.0.1:5000/app:x", "127.0.0.1:5000/app:x"),
            ("a__b--c/d.e", "docker.io/a__b--c/d.e:latest"),
        ] {
            assert_eq!(parse(input).to_string(), full, "{input}");
        }
    }

    #[test]
    fn digest_wins_over_tag() {
        let reference = parse(&format!("alpine:3.22@{DIGEST}"));
        assert_eq!(
            reference.to_string(),
            format!("docker.io/library/alpine@{DIGEST}")
        );
    }

    #[test]
    fn familiar_drops_docker_hub_defaults() {
        assert_eq!(parse("alpine").familiar(), "alpine:latest");
        assert_eq!(parse("grafana/loki:3").familiar(), "grafana/loki:3");
        assert_eq!(parse("quay.io/a/b").familiar(), "quay.io/a/b:latest");
    }

    #[test]
    fn plain_http_only_for_this_machine() {
        assert_eq!(parse("alpine").api_base(), "https://registry-1.docker.io");
        assert_eq!(parse("quay.io/a/b").api_base(), "https://quay.io");
        assert_eq!(parse("localhost:1/a").api_base(), "http://localhost:1");
        assert_eq!(parse("127.0.0.1:1/a").api_base(), "http://127.0.0.1:1");
        assert_eq!(
            parse("127.0.0.1.evil.com/a").api_base(),
            "https://127.0.0.1.evil.com"
        );
    }

    #[test]
    fn rejects_invalid_names() {
        for bad in [
            "",
            ":tag",
            "Alpine",
            "alpine:",
            "alpine:-x",
            "alpine:a b",
            "a//b",
            "a/../b",
            "/alpine",
            "alpine/",
            "a..b/c",
            "a___b",
            "-a",
            "quay.io/",
            "host:port/a",
            "host:99999/a",
            "user@host.io/a",
            "alpine@sha256:abc",
            "ex ample.com/a",
        ] {
            assert!(bad.parse::<Reference>().is_err(), "{bad:?}");
        }
    }
}
