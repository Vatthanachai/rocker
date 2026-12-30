//! What the instructions of a Dockerfile mean, without doing any of it.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use super::settings::{DEFAULT_PATH, set};
use crate::digest::Digest;
use crate::dockerfile::{
    Arg, Command, CopyFiles, Dockerfile, HealthCheck, Instruction, Volumes, Word,
};
use crate::image::{ImageConfig, RootFs, RunDefaults};
use crate::runtime::ModeChange;

/// The only platform rocker supports.
const OS: &str = "linux";
const ARCHITECTURE: &str = "amd64";

/// Can be given for every build and only exist while a command runs.
const PROXY_ARGS: [&str; 10] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "FTP_PROXY",
    "ftp_proxy",
    "NO_PROXY",
    "no_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// Names that `kill -l` lists, except those with a number in them.
const SIGNALS: [&str; 34] = [
    "ABRT", "ALRM", "BUS", "CHLD", "CLD", "CONT", "FPE", "HUP", "ILL", "INT", "IO", "IOT", "KILL",
    "PIPE", "POLL", "PROF", "PWR", "QUIT", "RTMAX", "RTMIN", "SEGV", "STKFLT", "STOP", "SYS",
    "TERM", "TRAP", "TSTP", "TTIN", "TTOU", "URG", "VTALRM", "WINCH", "XCPU", "XFSZ",
];

/// Values from the command line and from before `FROM`.
#[derive(Debug)]
pub(super) struct Arguments {
    given: BTreeMap<String, String>,
    global: BTreeMap<String, String>,
}

impl Arguments {
    pub(super) fn new(given: BTreeMap<String, String>, dockerfile: &Dockerfile) -> Self {
        let mut global = BTreeMap::new();
        for prefix in ["BUILD", "TARGET"] {
            for (name, value) in [
                ("PLATFORM", format!("{OS}/{ARCHITECTURE}")),
                ("OS", OS.to_owned()),
                ("ARCH", ARCHITECTURE.to_owned()),
                ("VARIANT", String::new()),
            ] {
                global.insert(format!("{prefix}{name}"), value);
            }
        }
        let mut arguments = Self { given, global };
        for arg in &dockerfile.global_args {
            let lookup = |name: &str| arguments.global.get(name).cloned();
            if let Some(value) = arguments.value(arg, &lookup) {
                arguments.global.insert(arg.name.clone(), value);
            }
        }
        arguments
    }

    /// The base image.
    pub(super) fn base(&self, dockerfile: &Dockerfile) -> String {
        dockerfile
            .from
            .expand(&|name| self.global.get(name).cloned())
    }

    /// Given values that no `ARG` asks for.
    pub(super) fn unused(&self, dockerfile: &Dockerfile) -> Vec<String> {
        let declared: BTreeSet<&str> = dockerfile
            .steps
            .iter()
            .filter_map(|step| match &step.instruction {
                Instruction::Arg(args) => Some(args),
                _ => None,
            })
            .chain([&dockerfile.global_args])
            .flatten()
            .map(|arg| arg.name.as_str())
            .chain(PROXY_ARGS)
            .collect();
        self.given
            .keys()
            .filter(|name| !declared.contains(name.as_str()))
            .cloned()
            .collect()
    }

    fn value(&self, arg: &Arg, lookup: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        self.given
            .get(&arg.name)
            .cloned()
            .or_else(|| arg.default.as_ref().map(|word| word.expand(lookup)))
            .or_else(|| self.global.get(&arg.name).cloned())
    }
}

/// What has to be done for an instruction besides changing the config.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Nothing,
    Run {
        argv: Vec<String>,
        env: Vec<String>,
    },
    CreateDirectory {
        path: String,
        owner: String,
    },
    Copy {
        sources: Vec<String>,
        destination: String,
        into_directory: bool,
        owner: String,
        mode: Option<ModeChange>,
    },
}

/// The image so far.
#[derive(Debug)]
pub(super) struct Stage {
    arguments: Arguments,
    /// Without its `config` part, which is in `defaults`.
    config: ImageConfig,
    defaults: RunDefaults,
    /// Values of the `ARG` instructions that no later `ENV` has replaced.
    args: BTreeMap<String, String>,
    /// Whether this Dockerfile has a `CMD` so far.
    has_cmd: bool,
    /// Layers from bottom to top.
    pub(super) layers: Vec<Digest>,
    /// About the last instruction.
    pub(super) warnings: Vec<String>,
}

impl Stage {
    pub(super) fn new(arguments: Arguments, mut base: ImageConfig, layers: Vec<Digest>) -> Self {
        // About the container that made the base image.
        for outdated in ["container", "container_config", "docker_version"] {
            base.other.remove(outdated);
        }
        Self {
            arguments,
            defaults: base.config.take().unwrap_or_default(),
            config: base,
            args: BTreeMap::new(),
            has_cmd: false,
            layers,
            warnings: Vec::new(),
        }
    }

    pub(super) fn defaults(&self) -> &RunDefaults {
        &self.defaults
    }

    pub(super) fn working_dir(&self) -> &str {
        let path = self.defaults.working_dir.as_deref();
        path.filter(|path| !path.is_empty()).unwrap_or("/")
    }

    pub(super) fn user(&self) -> &str {
        self.defaults.user.as_deref().unwrap_or_default()
    }

    /// The later one of `ENV` and `ARG` wins.
    fn lookup(&self, name: &str) -> Option<String> {
        let env = self.defaults.env.iter().flatten();
        let mut env = env.filter_map(|entry| entry.split_once('='));
        self.args
            .get(name)
            .cloned()
            .or_else(|| {
                env.find(|(known, _)| *known == name)
                    .map(|(_, value)| value.to_owned())
            })
            .or_else(|| (name == "PATH").then(|| DEFAULT_PATH.to_owned()))
    }

    fn expand(&self, word: &Word) -> String {
        word.expand(&|name| self.lookup(name))
    }

    /// Expands words that can turn into several.
    fn expand_list(&self, words: &[Word]) -> Vec<String> {
        let texts: Vec<String> = words.iter().map(|word| self.expand(word)).collect();
        let words = texts.iter().flat_map(|text| text.split_whitespace());
        words.map(str::to_owned).collect()
    }

    fn argv(&self, command: &Command) -> Vec<String> {
        match command {
            Command::Exec(argv) => argv.clone(),
            Command::Shell(line) => {
                let shell = self.defaults.shell.clone();
                let mut argv = shell
                    .filter(|shell| !shell.is_empty())
                    .unwrap_or_else(|| vec!["/bin/sh".to_owned(), "-c".to_owned()]);
                argv.push(line.clone());
                argv
            }
        }
    }

    /// Environment of `RUN`.
    fn run_env(&self) -> Vec<String> {
        let mut env = vec![format!("PATH={DEFAULT_PATH}")];
        for name in PROXY_ARGS {
            if let Some(value) = self.arguments.given.get(name) {
                set(&mut env, format!("{name}={value}"));
            }
        }
        for entry in self.defaults.env.iter().flatten() {
            set(&mut env, entry.clone());
        }
        for (name, value) in &self.args {
            set(&mut env, format!("{name}={value}"));
        }
        env
    }

    /// Records an instruction. The error says what is wrong with it.
    pub(super) fn apply(&mut self, instruction: &Instruction) -> Result<Action, String> {
        match instruction {
            Instruction::Run(command) => {
                return Ok(Action::Run {
                    argv: self.argv(command),
                    env: self.run_env(),
                });
            }
            Instruction::Copy(copy) => return self.copy(copy),
            Instruction::Workdir(path) => {
                let path = self.expand(path);
                if path.is_empty() {
                    let warning = format!("WORKDIR is empty and stays {}", self.working_dir());
                    self.warnings.push(warning);
                }
                let path = absolute(self.working_dir(), &path);
                self.defaults.working_dir = Some(path.clone());
                return Ok(Action::CreateDirectory {
                    path,
                    owner: self.user().to_owned(),
                });
            }
            Instruction::Env(pairs) => {
                // Every value sees the variables before this instruction.
                let pairs = self.expand_pairs(pairs)?;
                let env = self.defaults.env.get_or_insert_default();
                for (name, value) in pairs {
                    self.args.remove(&name);
                    set(env, format!("{name}={value}"));
                }
            }
            Instruction::Label(pairs) => {
                let pairs = self.expand_pairs(pairs)?;
                let labels = self.defaults.labels.get_or_insert_default();
                labels.extend(pairs.into_iter().map(|(name, value)| (name, value.into())));
            }
            Instruction::Arg(args) => {
                for arg in args {
                    let value = self.arguments.value(arg, &|name| self.lookup(name));
                    if let Some(value) = value {
                        self.args.insert(arg.name.clone(), value);
                    }
                }
            }
            Instruction::User(user) => {
                let user = self.expand(user);
                if user.is_empty() {
                    return Err("the user is empty".to_owned());
                }
                self.defaults.user = Some(user);
            }
            Instruction::Cmd(command) => {
                self.defaults.cmd = Some(self.argv(command));
                self.has_cmd = true;
            }
            Instruction::Entrypoint(command) => {
                self.defaults.entrypoint = Some(self.argv(command));
                if !self.has_cmd {
                    // Those were arguments for the entrypoint of the base image.
                    self.defaults.cmd = None;
                }
            }
            Instruction::Shell(argv) => self.defaults.shell = Some(argv.clone()),
            Instruction::Expose(ports) => {
                for port in self.expand_list(ports) {
                    let ports =
                        parse_ports(&port).ok_or_else(|| format!("invalid port {port:?}"))?;
                    add_keys(&mut self.defaults.exposed_ports, ports);
                }
            }
            Instruction::Volume(volumes) => {
                let paths = match volumes {
                    Volumes::Exact(paths) => paths.iter().map(|path| self.expand(path)).collect(),
                    Volumes::Split(paths) => self.expand_list(paths),
                };
                if paths.iter().any(|path| path.trim().is_empty()) {
                    return Err("a path is empty".to_owned());
                }
                add_keys(&mut self.defaults.volumes, paths);
            }
            Instruction::Maintainer(author) => self.config.author = Some(author.clone()),
            Instruction::StopSignal(signal) => {
                let signal = self.expand(signal);
                if !is_signal(&signal) {
                    return Err(format!("unknown signal {signal:?}"));
                }
                self.defaults.stop_signal = Some(signal);
            }
            Instruction::HealthCheck(check) => {
                self.defaults.healthcheck = Some(match check {
                    Some(check) => health_check(check),
                    None => json!({"Test": ["NONE"]}),
                });
            }
        }
        Ok(Action::Nothing)
    }

    fn expand_pairs(&self, pairs: &[(Word, Word)]) -> Result<Vec<(String, String)>, String> {
        pairs
            .iter()
            .map(|(name, value)| {
                let name = self.expand(name);
                if name.is_empty() || name.contains('=') {
                    return Err(format!("invalid name {name:?}"));
                }
                Ok((name, self.expand(value)))
            })
            .collect()
    }

    fn copy(&self, copy: &CopyFiles) -> Result<Action, String> {
        let sources: Vec<String> = copy.sources.iter().map(|word| self.expand(word)).collect();
        if sources.iter().any(String::is_empty) {
            return Err("a source is empty".to_owned());
        }
        let destination = self.expand(&copy.destination);
        if destination.is_empty() {
            return Err("the destination is empty".to_owned());
        }
        let last = destination.rsplit('/').next().unwrap_or_default();
        let into_directory = matches!(last, "" | "." | "..");
        if sources.len() > 1 && !into_directory {
            return Err("the destination of several sources has to end with /".to_owned());
        }
        let mode = match &copy.chmod {
            Some(mode) => {
                let mode = self.expand(mode);
                let parsed = ModeChange::parse(&mode);
                Some(parsed.ok_or_else(|| format!("invalid mode {mode:?}"))?)
            }
            None => None,
        };
        let owner = copy.chown.as_ref().map(|owner| {
            let owner = self.expand(owner);
            // Docker takes a number without a group for both.
            if !owner.is_empty() && owner.bytes().all(|b| b.is_ascii_digit()) {
                format!("{owner}:{owner}")
            } else {
                owner
            }
        });
        Ok(Action::Copy {
            sources,
            destination: absolute(self.working_dir(), &destination),
            into_directory,
            owner: owner.unwrap_or_default(),
            mode,
        })
    }

    /// Adds what is known after a step.
    pub(super) fn record(&mut self, text: &str, layer: Option<Digest>, now: jiff::Timestamp) {
        let mut entry = json!({"created": now, "created_by": text});
        if layer.is_none() {
            entry["empty_layer"] = true.into();
        }
        self.config.history.get_or_insert_default().push(entry);
        self.layers.extend(layer);
    }

    /// The finished config.
    pub(super) fn finish(self, now: jiff::Timestamp) -> ImageConfig {
        let mut config = self.config;
        for (name, value) in [("architecture", ARCHITECTURE), ("os", OS)] {
            config.other.entry(name).or_insert_with(|| value.into());
        }
        ImageConfig {
            created: Some(now.to_string()),
            config: Some(self.defaults),
            rootfs: Some(RootFs {
                kind: "layers".to_owned(),
                diff_ids: self.layers,
            }),
            ..config
        }
    }
}

fn add_keys(target: &mut Option<Map<String, Value>>, keys: Vec<String>) {
    let target = target.get_or_insert_default();
    target.extend(keys.into_iter().map(|key| (key, json!({}))));
}

/// Joins paths and removes `.`, `..` and extra slashes.
fn absolute(directory: &str, path: &str) -> String {
    let start = if path.starts_with('/') { "" } else { directory };
    let mut parts = Vec::new();
    for part in start.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `80`, `80/udp` or `8000-8010/tcp`.
fn parse_ports(text: &str) -> Option<Vec<String>> {
    let (ports, protocol) = text.split_once('/').unwrap_or((text, "tcp"));
    let protocol = protocol.to_ascii_lowercase();
    if !["tcp", "udp", "sctp"].contains(&protocol.as_str()) {
        return None;
    }
    let (first, last) = ports.split_once('-').unwrap_or((ports, ports));
    let number = |text: &str| text.parse::<u16>().ok().filter(|port| *port > 0);
    let (first, last) = (number(first)?, number(last)?);
    (first <= last).then(|| {
        (first..=last)
            .map(|port| format!("{port}/{protocol}"))
            .collect()
    })
}

/// Accepts numbers, and names with or without `SIG`.
fn is_signal(text: &str) -> bool {
    if let Ok(number) = text.parse::<u8>() {
        return (1..=64).contains(&number);
    }
    let name = text.to_ascii_uppercase();
    let name = name.strip_prefix("SIG").unwrap_or(&name);
    let real_time = ["RTMIN+", "RTMAX-"].iter().any(|prefix| {
        let offset = name.strip_prefix(prefix);
        offset.is_some_and(|offset| offset.parse::<u8>().is_ok_and(|offset| offset <= 30))
    });
    SIGNALS.contains(&name) || matches!(name, "USR1" | "USR2") || real_time
}

fn health_check(check: &HealthCheck) -> Value {
    let test: Vec<&str> = match &check.command {
        Command::Exec(argv) => std::iter::once("CMD")
            .chain(argv.iter().map(String::as_str))
            .collect(),
        Command::Shell(line) => vec!["CMD-SHELL", line],
    };
    let mut value = json!({"Test": test});
    for (name, time) in [
        ("Interval", check.interval),
        ("Timeout", check.timeout),
        ("StartPeriod", check.start_period),
        ("StartInterval", check.start_interval),
    ] {
        // Zero stands for the default.
        if let Some(time) = time.filter(|time| !time.is_zero()) {
            value[name] = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX).into();
        }
    }
    if let Some(retries) = check.retries.filter(|retries| *retries > 0) {
        value["Retries"] = retries.into();
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dockerfile::parse;

    fn given(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        let owned = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
        pairs.iter().map(owned).collect()
    }

    /// Applies a Dockerfile to a base image and returns the actions too.
    fn build(
        base: Value,
        dockerfile: &str,
        args: &[(&str, &str)],
    ) -> Result<(Stage, Vec<Action>), (usize, String)> {
        let dockerfile = parse(dockerfile).unwrap().dockerfile;
        let base = serde_json::from_value(json!({"config": base})).unwrap();
        let arguments = Arguments::new(given(args), &dockerfile);
        let mut stage = Stage::new(arguments, base, Vec::new());
        let mut actions = Vec::new();
        for step in &dockerfile.steps {
            let action = stage.apply(&step.instruction);
            actions.push(action.map_err(|error| (step.line, error))?);
        }
        Ok((stage, actions))
    }

    fn config(base: Value, dockerfile: &str) -> Value {
        let (stage, _) = build(base, dockerfile, &[]).unwrap();
        serde_json::to_value(stage.defaults()).unwrap()
    }

    fn env_of_run(dockerfile: &str, args: &[(&str, &str)]) -> Vec<String> {
        let (_, actions) = build(json!({}), dockerfile, args).unwrap();
        match actions.into_iter().next_back() {
            Some(Action::Run { env, .. }) => env[1..].to_vec(),
            other => panic!("{other:?}"),
        }
    }

    /// AC-007-3, AC-007-4 and AC-007-22
    #[test]
    fn args_and_env_have_their_scopes() {
        for (dockerfile, args, expected) in [
            ("ARG A=1\nFROM x\nRUN x", &[][..], &[][..]),
            ("ARG A=1\nFROM x\nARG A\nRUN x", &[], &["A=1"]),
            ("ARG A=1\nFROM x\nARG A=2\nRUN x", &[], &["A=2"]),
            ("ARG A=1\nFROM x\nARG A\nRUN x", &[("A", "3")], &["A=3"]),
            ("FROM x\nARG A=1\nENV A=e\nRUN x", &[("A", "3")], &["A=e"]),
            ("FROM x\nENV A=e\nARG A=1\nRUN x", &[], &["A=1"]),
            ("FROM x\nENV A=e\nARG A=1\nRUN x", &[("A", "3")], &["A=3"]),
            ("FROM x\nENV A=e\nARG A\nRUN x", &[], &["A=e"]),
            ("FROM x\nENV A=e\nARG A=1\nENV A=2\nRUN x", &[], &["A=2"]),
            ("FROM x\nARG A\nRUN x", &[], &[]),
            ("FROM x\nARG A=1 B=$A\nRUN x", &[], &["A=1", "B=1"]),
            ("FROM x\nARG TARGETARCH\nRUN x", &[], &["TARGETARCH=amd64"]),
            ("FROM x\nRUN x", &[("HTTP_PROXY", "p")], &["HTTP_PROXY=p"]),
        ] {
            assert_eq!(env_of_run(dockerfile, args), expected, "{dockerfile}");
        }
        // AC-007-5
        let dockerfile = "FROM x\nARG A=1\nENV B=$A\n";
        assert_eq!(config(json!({}), dockerfile), json!({"Env": ["B=1"]}));
        // Only the value of ENV stays in the image.
        let dockerfile = "FROM x\nENV A=e\nARG A=1\nLABEL a=$A\n";
        let expected = json!({"Env": ["A=e"], "Labels": {"a": "1"}});
        assert_eq!(config(json!({}), dockerfile), expected);
    }

    #[test]
    fn from_sees_only_global_args() {
        for (dockerfile, args, expected) in [
            ("ARG V=1\nFROM a:$V", &[][..], "a:1"),
            ("ARG V=1\nARG W=b:$V\nFROM $W", &[("V", "2")], "b:2"),
            ("FROM a${TARGETARCH}", &[], "aamd64"),
            ("FROM a:${V:-3}", &[("V", "2")], "a:3"),
        ] {
            let dockerfile = parse(dockerfile).unwrap().dockerfile;
            let arguments = Arguments::new(given(args), &dockerfile);
            assert_eq!(arguments.base(&dockerfile), expected);
        }
    }

    #[test]
    fn unused_arguments_are_known() {
        let dockerfile = parse("ARG A\nFROM x\nARG B").unwrap().dockerfile;
        let args = given(&[("A", ""), ("B", ""), ("C", ""), ("no_proxy", "")]);
        assert_eq!(Arguments::new(args, &dockerfile).unused(&dockerfile), ["C"]);
    }

    /// AC-007-6
    #[test]
    fn working_directories_add_up() {
        let dockerfile = "FROM x\nWORKDIR /a\nWORKDIR b\nENV D=c\nWORKDIR ../$D/./";
        let (stage, actions) = build(json!({"WorkingDir": "/w"}), dockerfile, &[]).unwrap();
        assert_eq!(stage.working_dir(), "/a/c");
        assert!(matches!(&actions[1], Action::CreateDirectory { path, .. } if path == "/a/b"));
        let relative = config(json!({"WorkingDir": "/w"}), "FROM x\nWORKDIR x");
        assert_eq!(relative["WorkingDir"], "/w/x");
        assert_eq!(absolute("/", "../.."), "/");
        for (dockerfile, expected) in [
            ("FROM x\nWORKDIR /a\nWORKDIR $none", "/a"),
            ("FROM x\nWORKDIR $none", "/"),
        ] {
            let (stage, _) = build(json!({}), dockerfile, &[]).unwrap();
            assert_eq!(stage.working_dir(), expected);
            let warning = format!("WORKDIR is empty and stays {expected}");
            assert_eq!(stage.warnings, [warning]);
        }
    }

    /// AC-007-11, AC-007-12 and AC-007-14
    #[test]
    fn commands_replace_those_of_the_base_image() {
        let base = json!({"Entrypoint": ["e"], "Cmd": ["c"]});
        for (dockerfile, expected) in [
            (
                "CMD [\"1\"]\nCMD [\"2\"]",
                json!({"Entrypoint": ["e"], "Cmd": ["2"]}),
            ),
            ("ENTRYPOINT [\"n\"]", json!({"Entrypoint": ["n"]})),
            (
                "CMD [\"1\"]\nENTRYPOINT [\"n\"]",
                json!({"Entrypoint": ["n"], "Cmd": ["1"]}),
            ),
            (
                "ENTRYPOINT x $A",
                json!({"Entrypoint": ["/bin/sh", "-c", "x $A"]}),
            ),
            (
                "SHELL [\"s\", \"-ec\"]\nCMD x",
                json!({"Entrypoint": ["e"], "Cmd": ["s", "-ec", "x"], "Shell": ["s", "-ec"]}),
            ),
        ] {
            let dockerfile = format!("FROM x\n{dockerfile}");
            assert_eq!(config(base.clone(), &dockerfile), expected, "{dockerfile}");
        }
    }

    #[test]
    fn metadata_is_recorded() {
        let dockerfile = "FROM x\nENV P=8000-8001/UDP D=\"/a /b\"\nEXPOSE 80 $P\nVOLUME $D\n\
                          VOLUME [\"/c d\"]\nLABEL a=1 b=2\nLABEL a=3\nSTOPSIGNAL sigusr1\n\
                          USER app\nHEALTHCHECK CMD a\n\
                          HEALTHCHECK --interval=2s --retries=0 CMD [\"b\"]";
        assert_eq!(
            config(json!({"Labels": {"base": "x"}}), dockerfile),
            json!({
                "Env": ["P=8000-8001/UDP", "D=/a /b"],
                "ExposedPorts": {"80/tcp": {}, "8000/udp": {}, "8001/udp": {}},
                "Volumes": {"/a": {}, "/b": {}, "/c d": {}},
                "Labels": {"base": "x", "a": "3", "b": "2"},
                "StopSignal": "sigusr1",
                "User": "app",
                "Healthcheck": {"Test": ["CMD", "b"], "Interval": 2_000_000_000_u64},
            })
        );
        let (stage, _) = build(json!({}), "FROM x\nMAINTAINER me <a@b>", &[]).unwrap();
        let now = jiff::Timestamp::now();
        let finished = stage.finish(now);
        assert_eq!(finished.author.as_deref(), Some("me <a@b>"));
        assert_eq!(finished.created(), Some(now));
        assert_eq!(finished.other["architecture"], "amd64");
    }

    #[test]
    fn copies_are_resolved() {
        let copy = |line: &str| {
            let dockerfile = format!("FROM x\nWORKDIR /w\nARG M=750\n{line}");
            let (_, actions) = build(json!({}), &dockerfile, &[]).unwrap();
            actions.into_iter().next_back().unwrap()
        };
        for (line, expected, expected_into) in [
            ("COPY a b", "/w/b", false),
            ("COPY a .", "/w", true),
            ("COPY a b c/", "/w/c", true),
            ("COPY a /x/..", "/", true),
            ("COPY a /", "/", true),
        ] {
            let Action::Copy {
                destination,
                into_directory,
                ..
            } = copy(line)
            else {
                panic!();
            };
            assert_eq!(
                (destination.as_str(), into_directory),
                (expected, expected_into)
            );
        }
        let Action::Copy { owner, mode, .. } = copy("USER app\nCOPY --chmod=$M a b") else {
            panic!();
        };
        // AC-007-9: USER does not matter.
        assert_eq!((owner.as_str(), mode), ("", ModeChange::parse("750")));
        for (given, expected) in [("7", "7:7"), ("7:8", "7:8"), ("app", "app")] {
            let Action::Copy { owner, .. } = copy(&format!("COPY --chown={given} a b")) else {
                panic!();
            };
            assert_eq!(owner, expected);
        }
    }

    /// AC-007-10, AC-007-18
    #[test]
    fn mistakes_that_depend_on_values_name_the_line() {
        for (line, part) in [
            ("COPY a b c", "has to end with /"),
            ("COPY $none b", "source is empty"),
            ("COPY --chmod=9 a b", "invalid mode"),
            ("STOPSIGNAL NOPE", "unknown signal"),
            ("STOPSIGNAL 65", "unknown signal"),
            ("EXPOSE 0", "invalid port"),
            ("EXPOSE 80/x", "invalid port"),
            ("EXPOSE 9-8", "invalid port"),
            ("USER $none", "user is empty"),
            ("ENV $none=x", "invalid name"),
        ] {
            let result = build(json!({}), &format!("FROM x\n\n{line}"), &[]);
            let (number, error) = result.unwrap_err();
            assert_eq!(number, 3);
            assert!(error.contains(part), "{line}: {error}");
        }
        for signal in ["9", "SIGTERM", "term", "SIGUSR2", "SIGRTMIN+3", "SIGXFSZ"] {
            assert!(is_signal(signal), "{signal}");
        }
    }
}
