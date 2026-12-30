//! Client for the OCI distribution API, limited to anonymous pulls.
//!
//! Everything a registry returns is checked against the digest that names it
//! before it is handed to the caller.

mod auth;
mod manifest;

use std::io::{self, Read, Write};
use std::thread;
use std::time::Duration;

use thiserror::Error;
use ureq::http::{Response, StatusCode, header};
use ureq::{Agent, Body};

use crate::digest::{Digest, Hasher};
use crate::reference::{Reference, Version};

pub use manifest::{Descriptor, ImageConfig, Platform, PlatformList, RootFs};
use manifest::{Document, Manifest};

/// Manifests and configs are JSON held in memory, so their size is limited.
const MAX_JSON_SIZE: u64 = 8 * 1024 * 1024;
/// How often a request that failed for a temporary reason is tried in total.
const ATTEMPTS: u32 = 3;

/// Why talking to a registry failed.
#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("not found in the registry")]
    NotFound,
    #[error("the repository does not exist or requires a login, which rocker does not support")]
    Denied,
    #[error("rate limit exceeded at {host} (HTTP 429){}", retry_hint(.retry_after))]
    RateLimited {
        host: String,
        retry_after: Option<String>,
    },
    #[error("no image for {wanted}; available: {available}")]
    NoPlatform {
        wanted: &'static str,
        available: PlatformList,
    },
    #[error("content does not match its digest: expected {expected}, got {actual}")]
    DigestMismatch { expected: Digest, actual: Digest },
    #[error("download of {digest} is incomplete: got {got} of {expected} bytes")]
    Truncated {
        digest: Digest,
        expected: u64,
        got: u64,
    },
    #[error("{what} is larger than the allowed {limit} bytes")]
    TooLarge { what: String, limit: u64 },
    #[error("unexpected response from {host}: HTTP {status}")]
    Status { host: String, status: u16 },
    #[error("invalid data from the registry: {0}")]
    Invalid(String),
    #[error("cannot reach {host}: {source}")]
    Transport {
        host: String,
        source: Box<ureq::Error>,
    },
    #[error("connection to the registry failed while downloading: {0}")]
    Read(io::Error),
    #[error("cannot save the download: {0}")]
    Write(io::Error),
}

fn retry_hint(retry_after: &Option<String>) -> String {
    match retry_after {
        // The header holds either a number of seconds or a date.
        Some(value) if value.bytes().all(|b| b.is_ascii_digit()) => {
            format!(", retry after {value} seconds")
        }
        Some(value) => format!(", retry after {value}"),
        None => ", try again later".to_owned(),
    }
}

impl RegistryError {
    /// Whether the same request may succeed when repeated right away.
    fn is_temporary(&self) -> bool {
        match self {
            Self::Status { status, .. } => *status >= 500,
            Self::Transport { source, .. } => matches!(
                **source,
                ureq::Error::Io(_)
                    | ureq::Error::Timeout(_)
                    | ureq::Error::ConnectionFailed
                    | ureq::Error::Protocol(_)
            ),
            Self::Truncated { .. } | Self::Read(_) => true,
            _ => false,
        }
    }
}

/// An image for `linux/amd64`, resolved and verified but without its layers.
#[derive(Debug)]
pub struct RemoteImage {
    /// Digest of the manifest or index the reference pointed at.
    pub digest: Digest,
    /// Manifest exactly as received.
    pub manifest: Vec<u8>,
    /// Config exactly as received. Its digest is the image ID.
    pub config: Vec<u8>,
    /// Image ID.
    pub id: Digest,
    /// Layers from bottom to top.
    pub layers: Vec<RemoteLayer>,
}

/// A layer that can be downloaded with [`Session::download`].
#[derive(Clone, Debug)]
pub struct RemoteLayer {
    /// The compressed blob.
    pub blob: Descriptor,
    /// Digest of the uncompressed tar.
    pub diff_id: Digest,
}

/// HTTP client shared by all pulls of one command.
pub struct Client {
    agent: Agent,
    retry_delay: Duration,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Self {
        Self::with_retry_delay(Duration::from_millis(500))
    }

    /// Like [`Client::new`], but waits `delay` before the first retry and twice
    /// as long before each further one.
    pub fn with_retry_delay(delay: Duration) -> Self {
        let agent = Agent::config_builder()
            .user_agent(concat!("rocker/", env!("CARGO_PKG_VERSION")))
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_per_read(Some(Duration::from_secs(60)))
            .build()
            .into();
        Self {
            agent,
            retry_delay: delay,
        }
    }

    /// Starts working with the repository of `reference`. Makes no request.
    pub fn session<'a>(&'a self, reference: &'a Reference) -> Session<'a> {
        Session {
            client: self,
            reference,
            token: None,
        }
    }

    fn get(
        &self,
        url: &str,
        query: &[(&str, &str)],
        headers: &[(header::HeaderName, &str)],
        https_only: bool,
    ) -> Result<Response<Body>, RegistryError> {
        let mut request = self
            .agent
            .get(url)
            .config()
            .https_only(https_only)
            .build()
            .query_pairs(query.iter().copied());
        for (name, value) in headers {
            request = request.header(name, *value);
        }
        let response = request.call().map_err(|source| RegistryError::Transport {
            host: host_of(url),
            source: Box::new(source),
        })?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err(RegistryError::RateLimited {
                host: host_of(url),
                retry_after: header_text(&response, header::RETRY_AFTER),
            });
        }
        Ok(response)
    }

    /// Runs `operation` again after a temporary failure.
    fn with_retries<T>(
        &self,
        mut operation: impl FnMut() -> Result<T, RegistryError>,
    ) -> Result<T, RegistryError> {
        let mut delay = self.retry_delay;
        for _ in 1..ATTEMPTS {
            match operation() {
                Err(error) if error.is_temporary() => {
                    thread::sleep(delay);
                    delay *= 2;
                }
                result => return result,
            }
        }
        operation()
    }
}

/// Access to one repository, including its anonymous token.
pub struct Session<'a> {
    client: &'a Client,
    reference: &'a Reference,
    token: Option<String>,
}

impl Session<'_> {
    /// Finds the `linux/amd64` image behind the reference and downloads its
    /// manifest and config.
    ///
    /// # Errors
    ///
    /// Fails if the image is missing, is not available for `linux/amd64`, does
    /// not match its digest, or the registry cannot be used.
    pub fn resolve(&mut self) -> Result<RemoteImage, RegistryError> {
        let expected = match self.reference.version() {
            Version::Digest(digest) => Some(digest.clone()),
            Version::Tag(_) => None,
        };
        let (bytes, digest) = self.manifest(&self.reference.version_text(), expected)?;
        let (bytes, manifest) = match manifest::parse(&bytes)? {
            Document::Manifest(manifest) => (bytes, manifest),
            Document::Index(index) => {
                let selected = index.select()?;
                let (bytes, _) = self.manifest(&selected.to_string(), Some(selected))?;
                match manifest::parse(&bytes)? {
                    Document::Manifest(manifest) => (bytes, manifest),
                    Document::Index(_) => {
                        return Err(RegistryError::Invalid(
                            "an image index inside another index".to_owned(),
                        ));
                    }
                }
            }
        };
        self.with_config(digest, bytes, manifest)
    }

    fn with_config(
        &mut self,
        digest: Digest,
        bytes: Vec<u8>,
        manifest: Manifest,
    ) -> Result<RemoteImage, RegistryError> {
        let descriptor = manifest.config;
        if descriptor.size > MAX_JSON_SIZE {
            return Err(RegistryError::TooLarge {
                what: "image config".to_owned(),
                limit: MAX_JSON_SIZE,
            });
        }
        let mut config = Vec::new();
        self.download(&descriptor, &mut config, |config| {
            config.clear();
            Ok(())
        })?;
        let diff_ids = ImageConfig::parse(&config)?.checked_diff_ids(manifest.layers.len())?;
        Ok(RemoteImage {
            digest,
            manifest: bytes,
            config,
            id: descriptor.digest,
            layers: manifest
                .layers
                .into_iter()
                .zip(diff_ids)
                .map(|(blob, diff_id)| RemoteLayer { blob, diff_id })
                .collect(),
        })
    }

    /// Downloads a blob into `out` and checks its size and digest.
    ///
    /// The connection may break halfway. `reset` must then empty `out`, because
    /// the download starts over.
    ///
    /// # Errors
    ///
    /// On any error the content of `out` must not be used.
    pub fn download<W: Write>(
        &mut self,
        blob: &Descriptor,
        out: &mut W,
        mut reset: impl FnMut(&mut W) -> io::Result<()>,
    ) -> Result<(), RegistryError> {
        let path = format!("blobs/{}", blob.digest);
        let client = self.client;
        client.with_retries(|| {
            reset(out).map_err(RegistryError::Write)?;
            let response = self.get(&path, None)?;
            copy_verified(response.into_body().into_reader(), blob, out)
        })
    }

    fn manifest(
        &mut self,
        version: &str,
        expected: Option<Digest>,
    ) -> Result<(Vec<u8>, Digest), RegistryError> {
        let path = format!("manifests/{version}");
        let client = self.client;
        client.with_retries(|| {
            let response = self.get(&path, Some(manifest::ACCEPT))?;
            // For a tag this header is the only statement about the content.
            let expected = expected.clone().or_else(|| {
                header_text(
                    &response,
                    header::HeaderName::from_static("docker-content-digest"),
                )
                .and_then(|text| text.parse().ok())
            });
            let bytes = read_limited(response, "manifest")?;
            let actual = Digest::of(&bytes);
            match expected {
                Some(expected) if expected != actual => {
                    Err(RegistryError::DigestMismatch { expected, actual })
                }
                _ => Ok((bytes, actual)),
            }
        })
    }

    /// Requests a path below the repository, getting a token when asked to.
    fn get(&mut self, path: &str, accept: Option<&str>) -> Result<Response<Body>, RegistryError> {
        let url = format!(
            "{}/v2/{}/{path}",
            self.reference.api_base(),
            self.reference.repository()
        );
        let mut response = self.get_once(&url, accept)?;
        if response.status() == StatusCode::UNAUTHORIZED {
            // Either there is no token yet or it has expired.
            self.token = Some(self.fetch_token(&response)?);
            response = self.get_once(&url, accept)?;
        }
        match response.status() {
            StatusCode::OK => Ok(response),
            StatusCode::NOT_FOUND => Err(RegistryError::NotFound),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(RegistryError::Denied),
            status => Err(RegistryError::Status {
                host: host_of(&url),
                status: status.as_u16(),
            }),
        }
    }

    fn get_once(&self, url: &str, accept: Option<&str>) -> Result<Response<Body>, RegistryError> {
        let authorization = self.token.as_ref().map(|token| format!("Bearer {token}"));
        let mut headers = Vec::new();
        if let Some(accept) = accept {
            headers.push((header::ACCEPT, accept));
        }
        if let Some(authorization) = &authorization {
            headers.push((header::AUTHORIZATION, authorization.as_str()));
        }
        self.client
            .get(url, &[], &headers, !self.reference.is_loopback())
    }

    fn fetch_token(&self, response: &Response<Body>) -> Result<String, RegistryError> {
        let challenge = response
            .headers()
            .get_all(header::WWW_AUTHENTICATE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(auth::parse_bearer)
            .ok_or(RegistryError::Denied)?;
        let default_scope = format!("repository:{}:pull", self.reference.repository());
        let mut query = Vec::new();
        if let Some(service) = &challenge.service {
            query.push(("service", service.as_str()));
        }
        query.push((
            "scope",
            challenge.scope.as_deref().unwrap_or(&default_scope),
        ));

        let response =
            self.client
                .get(&challenge.realm, &query, &[], !self.reference.is_loopback())?;
        match response.status() {
            StatusCode::OK => auth::parse_token(&read_limited(response, "token")?),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(RegistryError::Denied),
            status => Err(RegistryError::Status {
                host: host_of(&challenge.realm),
                status: status.as_u16(),
            }),
        }
    }
}

fn copy_verified(
    mut body: impl Read,
    blob: &Descriptor,
    out: &mut impl Write,
) -> Result<(), RegistryError> {
    let mut hasher = Hasher::default();
    let mut got = 0;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let count = match body.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(RegistryError::Read(error)),
        };
        got += count as u64;
        if got > blob.size {
            return Err(RegistryError::TooLarge {
                what: format!("blob {}", blob.digest),
                limit: blob.size,
            });
        }
        hasher.update(&buffer[..count]);
        out.write_all(&buffer[..count])
            .map_err(RegistryError::Write)?;
    }
    out.flush().map_err(RegistryError::Write)?;
    if got < blob.size {
        return Err(RegistryError::Truncated {
            digest: blob.digest.clone(),
            expected: blob.size,
            got,
        });
    }
    let actual = hasher.finish();
    if actual != blob.digest {
        return Err(RegistryError::DigestMismatch {
            expected: blob.digest.clone(),
            actual,
        });
    }
    Ok(())
}

fn read_limited(response: Response<Body>, what: &str) -> Result<Vec<u8>, RegistryError> {
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_JSON_SIZE + 1)
        .read_to_end(&mut bytes)
        .map_err(RegistryError::Read)?;
    if bytes.len() as u64 > MAX_JSON_SIZE {
        return Err(RegistryError::TooLarge {
            what: what.to_owned(),
            limit: MAX_JSON_SIZE,
        });
    }
    Ok(bytes)
}

fn header_text(response: &Response<Body>, name: header::HeaderName) -> Option<String> {
    let value = response.headers().get(name)?.to_str().ok()?;
    Some(value.to_owned())
}

/// Host part of a URL for messages. Query strings may hold signatures, so the
/// full URL is never shown.
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?']).next().unwrap_or(rest).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(content: &[u8]) -> Descriptor {
        Descriptor {
            media_type: String::new(),
            digest: Digest::of(content),
            size: content.len() as u64,
            platform: None,
        }
    }

    #[test]
    fn copy_accepts_only_the_exact_content() {
        let blob = descriptor(b"content");
        let mut out = Vec::new();
        copy_verified(&b"content"[..], &blob, &mut out).unwrap();
        assert_eq!(out, b"content");

        let copy = |body: &'static [u8]| copy_verified(body, &blob, &mut Vec::new()).unwrap_err();
        assert!(matches!(
            copy(b"CONTENT"),
            RegistryError::DigestMismatch { .. }
        ));
        assert!(matches!(
            copy(b"cont"),
            RegistryError::Truncated { got: 4, .. }
        ));
        assert!(matches!(
            copy(b"content and more"),
            RegistryError::TooLarge { .. }
        ));
    }

    #[test]
    fn messages_never_show_url_paths_or_queries() {
        assert_eq!(host_of("https://cdn.example/a/b?sig=secret"), "cdn.example");
        assert_eq!(host_of("https://cdn.example?sig=secret"), "cdn.example");
    }

    #[test]
    fn rate_limit_message_shows_when_to_retry() {
        let message = |retry_after: Option<&str>| {
            RegistryError::RateLimited {
                host: "h".to_owned(),
                retry_after: retry_after.map(str::to_owned),
            }
            .to_string()
        };
        assert!(message(Some("60")).contains("rate limit"));
        assert!(message(Some("60")).ends_with("retry after 60 seconds"));
        assert!(message(None).ends_with("try again later"));
    }
}
