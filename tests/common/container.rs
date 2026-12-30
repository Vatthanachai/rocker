//! Runs containers through the command line, either in a user namespace or as
//! real root.

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use rocker::Privilege;
use rocker::engine;
use rocker::store::Store;

use super::layer::{Layer, header};
use super::registry::Registry;
use super::{client, list};

/// Programs of the host that the test image contains.
const TOOLS: [&str; 18] = [
    "sh", "cat", "sleep", "id", "hostname", "ls", "mount", "mknod", "head", "env", "stty", "dd",
    "date", "rm", "mkdir", "chmod", "stat", "readlink",
];

pub struct Rocker {
    base: tempfile::TempDir,
    pub registry: Registry,
    pub mode: Privilege,
}

/// Result of a command that has ended.
#[derive(Debug)]
pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    fn new(output: Output) -> Self {
        Self {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Checks that it succeeded and returns what it wrote.
    #[track_caller]
    pub fn ok(self) -> String {
        assert_eq!(self.code, Some(0), "{self:?}");
        self.stdout
    }
}

impl Rocker {
    pub fn new(mode: Privilege) -> Self {
        if mode == Privilege::Root {
            super::require_root();
        }
        Self {
            base: tempfile::tempdir().unwrap(),
            registry: Registry::start(),
            mode,
        }
    }

    pub fn root(&self) -> PathBuf {
        self.base.path().join("data")
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = match self.mode {
            Privilege::Root => Command::new(env!("CARGO_BIN_EXE_rocker")),
            Privilege::Unprivileged => {
                let mut command = Command::new("unshare");
                command
                    .args(["--user", "--map-root-user", "--mount"])
                    .arg(env!("CARGO_BIN_EXE_rocker-userns"));
                command
            }
        };
        command
            .args(args)
            .env("ROCKER_ROOT", self.root())
            .stdin(Stdio::null());
        command
    }

    pub fn rocker(&self, args: &[&str]) -> Ran {
        Ran::new(self.command(args).output().unwrap())
    }

    pub fn with_input(&self, args: &[&str], input: &[u8]) -> Ran {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let output = child.wait_with_output().unwrap();
        writer.join().unwrap();
        Ran::new(output)
    }

    /// Starts a command without waiting for it.
    pub fn start(&self, args: &[&str]) -> Started {
        let mut child = self
            .command(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Started {
            child,
            output: Some(output),
        }
    }

    /// Publishes an image, stores it and returns its name.
    pub fn image(&self, name: &str, config: serde_json::Value, layers: &[Vec<u8>]) -> String {
        self.registry.publish_config(name, "1", layers, config);
        let reference = self.registry.reference(&format!("{name}:1"));
        let store = Store::open(self.root(), self.mode).unwrap();
        engine::pull(&store, &client(), &reference, &mut |_| ()).unwrap();
        reference.to_string()
    }

    /// An image with a shell and a few programs.
    pub fn tools(&self) -> String {
        let config = serde_json::json!({"Cmd": ["/bin/sh"], "Env": ["PATH=/bin"]});
        self.image("tools", config, &[tools_layer()])
    }

    /// Writes a build context and returns its path.
    pub fn context(&self, files: &[(&str, &str)]) -> PathBuf {
        let path = self.base.path().join("context");
        let _ = fs::remove_dir_all(&path);
        for (name, content) in files {
            let file = path.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        path
    }

    /// Builds `app:1` from a Dockerfile without other files.
    pub fn build(&self, dockerfile: &str) -> Ran {
        self.build_with(dockerfile, &[], &[])
    }

    /// Builds `app:1` with files in the context and more options.
    pub fn build_with(&self, dockerfile: &str, files: &[(&str, &str)], options: &[&str]) -> Ran {
        let mut all = vec![("Dockerfile", dockerfile)];
        all.extend(files);
        self.build_context(&self.context(&all), options)
    }

    /// Builds `app:1` from a directory.
    pub fn build_context(&self, context: &Path, options: &[&str]) -> Ran {
        let mut args = vec!["build", "-t", "app:1"];
        args.extend(options);
        args.push(context.to_str().unwrap());
        self.rocker(&args)
    }

    /// Runs a line in a new container of `app:1`.
    pub fn shell(&self, line: &str) -> Ran {
        self.rocker(&[
            "run",
            "--rm",
            "-u",
            "0",
            "--entrypoint",
            "/bin/sh",
            "app:1",
            "-c",
            line,
        ])
    }

    /// One entry of `rocker inspect`.
    pub fn inspect(&self, name: &str) -> serde_json::Value {
        let output = self.rocker(&["inspect", name]).ok();
        serde_json::from_str::<serde_json::Value>(&output).unwrap()[0].take()
    }

    /// IDs of all containers.
    pub fn containers(&self) -> Vec<String> {
        list(&self.root().join("containers"))
    }

    pub fn state(&self, id: &str) -> serde_json::Value {
        let path = self.root().join("containers").join(id).join("state.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }
}

impl Drop for Rocker {
    fn drop(&mut self) {
        if self.mode != Privilege::Root || !self.root().join("containers").exists() {
            // Without root, containers end together with their supervisors.
            return;
        }
        // Only what this test has made: the IDs come from its own directory.
        let builds = list(&self.root().join("tmp"));
        let builds = builds.iter().map(|name| format!("build-{name}"));
        for id in self.containers().into_iter().chain(builds) {
            let cgroup = Path::new("/sys/fs/cgroup/rocker").join(id);
            let _ = fs::write(cgroup.join("cgroup.kill"), "1");
            let deadline = Instant::now() + Duration::from_secs(5);
            while cgroup.exists() && fs::remove_dir(&cgroup).is_err() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// A command that runs in the background. It is killed when dropped.
pub struct Started {
    pub child: Child,
    output: Option<BufReader<ChildStdout>>,
}

impl Started {
    /// Reads one line of output, which is how containers say that they are ready.
    #[track_caller]
    pub fn line(&mut self) -> String {
        let mut line = String::new();
        let output = self.output.as_mut().unwrap();
        output.read_line(&mut line).unwrap();
        if line.is_empty() {
            let mut errors = String::new();
            let _ = self
                .child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut errors);
            panic!("no output: {errors}");
        }
        line.trim_end().to_owned()
    }

    /// Closes the reading end of the output.
    pub fn close_output(&mut self) {
        self.output = None;
    }

    pub fn signal(&self, signal: rustix::process::Signal) {
        let pid = rustix::process::Pid::from_child(&self.child);
        rustix::process::kill_process(pid, signal).unwrap();
    }

    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Waits for the end and returns the exit code.
    #[track_caller]
    pub fn wait(&mut self, limit: Duration) -> Option<i32> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(Instant::now() < deadline, "still running after {limit:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Waits until something is true.
#[track_caller]
pub fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "not in time: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Copies programs of the host and the libraries they need.
pub fn tools_layer() -> Vec<u8> {
    static LAYER: OnceLock<Vec<u8>> = OnceLock::new();
    LAYER.get_or_init(build_tools_layer).clone()
}

fn build_tools_layer() -> Vec<u8> {
    let mut layer = Layer::new()
        .raw(&header(tar::EntryType::Directory, "./", "", 0, 0o755), b"")
        .dir("etc")
        .file(
            "etc/passwd",
            "root:x:0:0::/root:/bin/sh\napp:x:1000:1001::/home/app:/bin/sh\n",
        )
        .file("etc/group", "root:x:0:\nextra:x:1500:app\n");
    let programs = TOOLS.map(|tool| {
        ["/usr/bin", "/bin", "/usr/sbin"]
            .map(|directory| Path::new(directory).join(tool))
            .into_iter()
            .find(|path| path.exists())
            .unwrap()
    });
    layer = add_programs(layer, &programs);
    layer.finish()
}

/// The program `rocker-net`.
pub fn network_layer() -> Vec<u8> {
    static LAYER: OnceLock<Vec<u8>> = OnceLock::new();
    let program = PathBuf::from(env!("CARGO_BIN_EXE_rocker-net"));
    LAYER
        .get_or_init(|| add_programs(Layer::new(), &[program]).finish())
        .clone()
}

fn add_programs(mut layer: Layer, programs: &[PathBuf]) -> Layer {
    let mut libraries = BTreeSet::new();
    for path in programs {
        let content = fs::read(path).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        layer = add_program(layer, &format!("bin/{name}"), &content);
        let output = Command::new("ldd").arg(path).output().unwrap();
        for word in String::from_utf8(output.stdout).unwrap().split_whitespace() {
            if word.starts_with('/') {
                libraries.insert(word.to_owned());
            }
        }
    }
    for library in libraries {
        let content = fs::read(&library).unwrap();
        layer = add_program(layer, library.trim_start_matches('/'), &content);
    }
    layer
}

fn add_program(layer: Layer, path: &str, content: &[u8]) -> Layer {
    let length = content.len() as u64;
    layer.raw(
        &header(tar::EntryType::Regular, path, "", length, 0o755),
        content,
    )
}
