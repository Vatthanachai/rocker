//! A registry on localhost that can be told to misbehave.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use rocker::digest::Digest;
use rocker::reference::Reference;
use serde_json::{Value, json};

pub const INDEX: &str = "application/vnd.oci.image.index.v1+json";
pub const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const LAYER: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const TOKEN: &str = "let-me-in";

#[derive(Clone, Default)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Send only this much of the body, although the length says otherwise.
    pub cut: Option<usize>,
    /// Keep the connection open after the last byte instead of closing it.
    pub hang: bool,
}

impl Reply {
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            body: body.into(),
            ..Self::default()
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            ..Self::default()
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

#[derive(Default)]
struct State {
    /// Replies per path. The last one is repeated forever.
    routes: HashMap<String, VecDeque<Reply>>,
    requests: Vec<String>,
    needs_token: bool,
}

pub struct Registry {
    address: String,
    state: Arc<Mutex<State>>,
}

/// Digests of a published image.
pub struct Published {
    pub id: Digest,
    pub top: Digest,
    pub manifest: Digest,
    pub blobs: Vec<Digest>,
    pub diff_ids: Vec<Digest>,
}

pub struct ImageOptions {
    pub architecture: &'static str,
    /// The `config` object: what containers of this image run.
    pub config: Value,
    /// Publish the manifest directly, without an index.
    pub single: bool,
}

impl Default for ImageOptions {
    fn default() -> Self {
        Self {
            architecture: "amd64",
            config: json!({"Cmd": ["/bin/sh"], "Healthcheck": {"Test": ["NONE"]}}),
            single: false,
        }
    }
}

impl Registry {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let state = Arc::new(Mutex::new(State::default()));
        let registry = Self {
            address: address.clone(),
            state: Arc::clone(&state),
        };
        // The thread ends together with the test process.
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (state, address) = (Arc::clone(&state), address.clone());
                thread::spawn(move || {
                    let _ = serve(stream.unwrap(), &state, &address);
                });
            }
        });
        registry
    }

    /// Requires the anonymous token dance from now on.
    pub fn require_token(&self) {
        self.state.lock().unwrap().needs_token = true;
    }

    pub fn reference(&self, name: &str) -> Reference {
        format!("{}/{name}", self.address).parse().unwrap()
    }

    /// Sets the replies for a path, replacing earlier ones.
    pub fn route(&self, path: &str, replies: impl IntoIterator<Item = Reply>) {
        let replies: VecDeque<_> = replies.into_iter().collect();
        self.state
            .lock()
            .unwrap()
            .routes
            .insert(path.to_owned(), replies);
    }

    /// Like [`Self::route`], and returns the replies that were set before.
    pub fn replace_route(
        &self,
        path: &str,
        replies: impl IntoIterator<Item = Reply>,
    ) -> Vec<Reply> {
        let replies: VecDeque<_> = replies.into_iter().collect();
        let mut state = self.state.lock().unwrap();
        let previous = state.routes.insert(path.to_owned(), replies);
        previous.unwrap_or_default().into()
    }

    /// Body of the first reply set for a path.
    pub fn body(&self, path: &str) -> Vec<u8> {
        self.state.lock().unwrap().routes[path][0].body.clone()
    }

    /// Paths requested so far.
    pub fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn clear_requests(&self) {
        self.state.lock().unwrap().requests.clear();
    }

    pub fn publish(&self, repository: &str, tag: &str, layers: &[Vec<u8>]) -> Published {
        self.publish_with(repository, tag, layers, &ImageOptions::default())
    }

    pub fn publish_config(
        &self,
        repository: &str,
        tag: &str,
        layers: &[Vec<u8>],
        config: Value,
    ) -> Published {
        let options = ImageOptions {
            config,
            ..ImageOptions::default()
        };
        self.publish_with(repository, tag, layers, &options)
    }

    pub fn publish_with(
        &self,
        repository: &str,
        tag: &str,
        layers: &[Vec<u8>],
        options: &ImageOptions,
    ) -> Published {
        let diff_ids: Vec<Digest> = layers.iter().map(|tar| Digest::of(tar)).collect();
        let blobs: Vec<Vec<u8>> = layers.iter().map(|tar| gzip(tar)).collect();
        for blob in &blobs {
            self.blob(repository, blob);
        }
        let config = json!({
            "architecture": options.architecture,
            "os": "linux",
            "config": options.config,
            "rootfs": {"type": "layers", "diff_ids": diff_ids},
        })
        .to_string();
        let id = self.blob(repository, config.as_bytes());
        let descriptors: Vec<_> = blobs
            .iter()
            .map(|blob| json!({"mediaType": LAYER, "digest": Digest::of(blob), "size": blob.len()}))
            .collect();
        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST,
            "config": {"mediaType": CONFIG, "digest": id, "size": config.len()},
            "layers": descriptors,
        })
        .to_string();
        let manifest_digest = self.manifest(repository, None, MANIFEST, &manifest);
        let top = if options.single {
            self.manifest(repository, Some(tag), MANIFEST, &manifest)
        } else {
            let index = json!({
                "schemaVersion": 2,
                "mediaType": INDEX,
                "manifests": [{
                    "mediaType": MANIFEST,
                    "digest": manifest_digest,
                    "size": manifest.len(),
                    "platform": {"os": "linux", "architecture": options.architecture},
                }],
            })
            .to_string();
            self.manifest(repository, Some(tag), INDEX, &index)
        };
        Published {
            id,
            top,
            manifest: manifest_digest,
            blobs: blobs.iter().map(|blob| Digest::of(blob)).collect(),
            diff_ids,
        }
    }

    fn blob(&self, repository: &str, content: &[u8]) -> Digest {
        let digest = Digest::of(content);
        self.route(&blob_path(repository, &digest), [Reply::ok(content)]);
        digest
    }

    fn manifest(&self, repository: &str, tag: Option<&str>, kind: &str, json: &str) -> Digest {
        let digest = Digest::of(json.as_bytes());
        let reply = Reply::ok(json)
            .header("Content-Type", kind)
            .header("Docker-Content-Digest", &digest.to_string());
        self.route(
            &manifest_path(repository, &digest.to_string()),
            [reply.clone()],
        );
        if let Some(tag) = tag {
            self.route(&manifest_path(repository, tag), [reply]);
        }
        digest
    }
}

pub fn blob_path(repository: &str, digest: &Digest) -> String {
    format!("/v2/{repository}/blobs/{digest}")
}

pub fn manifest_path(repository: &str, version: &str) -> String {
    format!("/v2/{repository}/manifests/{version}")
}

pub fn gzip(content: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(content).unwrap();
    encoder.finish().unwrap()
}

fn serve(mut stream: TcpStream, state: &Mutex<State>, address: &str) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().unwrap_or_else(|| Ok(String::new()))?;
    let mut authorization = None;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("authorization")
        {
            authorization = Some(value.trim().to_owned());
        }
    }
    let path = request.split(' ').nth(1).unwrap_or_default().to_owned();

    let reply = {
        let mut state = state.lock().unwrap();
        state.requests.push(path.clone());
        if path.starts_with("/token?") {
            Reply::ok(json!({"token": TOKEN}).to_string())
        } else if state.needs_token && authorization != Some(format!("Bearer {TOKEN}")) {
            let challenge = format!(
                r#"Bearer realm="http://{address}/token",service="test",scope="repository:x:pull""#
            );
            Reply::status(401).header("WWW-Authenticate", &challenge)
        } else {
            match state.routes.get_mut(&path) {
                Some(replies) if replies.len() > 1 => replies.pop_front().unwrap(),
                Some(replies) => replies[0].clone(),
                None => Reply::status(404),
            }
        }
    };

    let mut head = format!(
        "HTTP/1.1 {} Test\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    for (name, value) in &reply.headers {
        head += &format!("{name}: {value}\r\n");
    }
    head += "\r\n";
    stream.write_all(head.as_bytes())?;
    let end = reply.cut.unwrap_or(reply.body.len());
    stream.write_all(&reply.body[..end])?;
    stream.flush()?;
    if reply.hang {
        thread::sleep(Duration::from_secs(60));
    }
    Ok(())
}
