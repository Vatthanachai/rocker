//! Reads Dockerfiles. Every mistake is found before anything is done.

mod lines;
mod words;

use std::fmt;
use std::time::Duration;

pub use words::Word;

/// Something about one line of a Dockerfile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// Counted from 1.
    pub line: usize,
    pub message: String,
}

impl Problem {
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    /// For what Docker knows and rocker does not.
    pub fn unsupported(line: usize, what: impl fmt::Display) -> Self {
        Self::new(line, format!("{what} is not supported by rocker yet"))
    }
}

/// A Dockerfile with one stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dockerfile {
    /// `ARG` before `FROM`.
    pub global_args: Vec<Arg>,
    pub from_line: usize,
    pub from: Word,
    /// `FROM` as written.
    pub from_text: String,
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub line: usize,
    /// As written, on one line.
    pub text: String,
    pub instruction: Instruction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Instruction {
    Run(Command),
    Copy(CopyFiles),
    Workdir(Word),
    Env(Vec<(Word, Word)>),
    Arg(Vec<Arg>),
    User(Word),
    Cmd(Command),
    Entrypoint(Command),
    Shell(Vec<String>),
    Expose(Vec<Word>),
    Label(Vec<(Word, Word)>),
    Maintainer(String),
    StopSignal(Word),
    /// `None` turns off the check of the base image.
    HealthCheck(Option<HealthCheck>),
    Volume(Volumes),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// A line for the shell of the image.
    Shell(String),
    /// Program and arguments, written as a JSON array.
    Exec(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arg {
    pub name: String,
    pub default: Option<Word>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyFiles {
    pub sources: Vec<Word>,
    pub destination: Word,
    pub chown: Option<Word>,
    pub chmod: Option<Word>,
}

/// Paths from a JSON array may contain spaces, others are split at them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Volumes {
    Exact(Vec<Word>),
    Split(Vec<Word>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HealthCheck {
    pub command: Command,
    pub interval: Option<Duration>,
    pub timeout: Option<Duration>,
    pub start_period: Option<Duration>,
    pub start_interval: Option<Duration>,
    pub retries: Option<u32>,
}

/// Result of [`parse`].
#[derive(Debug)]
pub struct Parsed {
    pub dockerfile: Dockerfile,
    pub warnings: Vec<Problem>,
}

/// Reads a Dockerfile.
///
/// # Errors
///
/// Returns everything that is wrong or not supported, in the order of the file.
/// Problems of the whole file have line 1.
pub fn parse(content: &str) -> Result<Parsed, Vec<Problem>> {
    let lines::Lines {
        instructions,
        mut problems,
        mut warnings,
    } = lines::split(content);

    let mut global_args = Vec::new();
    let mut from: Option<(usize, Word, String)> = None;
    let mut steps = Vec::new();
    if instructions.is_empty() && problems.is_empty() {
        problems.push(Problem::new(1, "the file has no instructions"));
    }
    let mut from_seen = instructions.is_empty();
    for line in instructions {
        let number = line.number;
        let (name, rest) = line
            .text
            .split_once(char::is_whitespace)
            .unwrap_or((&line.text, ""));
        let name = name.to_ascii_uppercase();
        if name == "FROM" {
            let first = !std::mem::replace(&mut from_seen, true);
            match parse_from(rest) {
                Ok(image) if first => from = Some((number, image, line.text.clone())),
                Ok(_) => {}
                Err(failure) => problems.push(failure.at(number)),
            }
            if !first {
                problems.push(Problem::unsupported(
                    number,
                    "a second FROM (multi-stage build)",
                ));
            }
            continue;
        }
        match parse_instruction(&name, rest) {
            Ok(Instruction::Arg(args)) if !from_seen => global_args.extend(args),
            Ok(_) if !from_seen => {
                let message = format!("{name} is not allowed before the first FROM");
                problems.push(Problem::new(number, message));
            }
            Ok(instruction) => {
                if name == "MAINTAINER" {
                    let message = "MAINTAINER is deprecated, use LABEL instead";
                    warnings.push(Problem::new(number, message));
                }
                steps.push(Step {
                    line: number,
                    text: line.text.clone(),
                    instruction,
                });
            }
            Err(failure) => problems.push(failure.at(number)),
        }
    }
    if !from_seen {
        problems.push(Problem::new(1, "the file has no FROM"));
    }
    problems.sort_by_key(|problem| problem.line);
    match from {
        Some((from_line, from, from_text)) if problems.is_empty() => Ok(Parsed {
            dockerfile: Dockerfile {
                global_args,
                from_line,
                from,
                from_text,
                steps,
            },
            warnings,
        }),
        _ => Err(problems),
    }
}

/// A problem whose line is not known yet.
#[derive(Debug)]
enum Failure {
    Wrong(String),
    Unsupported(String),
}

impl Failure {
    fn at(self, line: usize) -> Problem {
        match self {
            Self::Wrong(message) => Problem::new(line, message),
            Self::Unsupported(what) => Problem::unsupported(line, what),
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Wrong(message)
    }
}

type Result1<T> = Result<T, Failure>;

fn wrong<T>(message: impl Into<String>) -> Result1<T> {
    Err(Failure::Wrong(message.into()))
}

fn unsupported<T>(what: impl Into<String>) -> Result1<T> {
    Err(Failure::Unsupported(what.into()))
}

/// `--name=value` or `--name` in front of the arguments.
struct Flag<'a> {
    name: &'a str,
    value: Option<&'a str>,
}

/// Splits flags from the arguments that follow.
fn take_flags(mut text: &str) -> (Vec<Flag<'_>>, &str) {
    let mut flags = Vec::new();
    loop {
        text = text.trim_start();
        if !text.starts_with("--") {
            return (flags, text);
        }
        // Values may contain quoted spaces.
        let mut quote = None;
        let end = text
            .char_indices()
            .find(|(_, character)| {
                match (quote, *character) {
                    (None, '\'' | '"') => quote = Some(*character),
                    (Some(open), character) if open == character => quote = None,
                    (None, character) => return character.is_whitespace(),
                    _ => {}
                }
                false
            })
            .map_or(text.len(), |(index, _)| index);
        let flag = &text[2..end];
        text = &text[end..];
        if flag.is_empty() {
            return (flags, text.trim_start());
        }
        flags.push(match flag.split_once('=') {
            Some((name, value)) => Flag {
                name,
                value: Some(value),
            },
            None => Flag {
                name: flag,
                value: None,
            },
        });
    }
}

fn no_flags(instruction: &str, flags: &[Flag<'_>]) -> Result1<()> {
    match flags.first() {
        Some(flag) => unsupported(format!("{instruction} --{}", flag.name)),
        None => Ok(()),
    }
}

fn parse_from(text: &str) -> Result1<Word> {
    let (flags, text) = take_flags(text);
    no_flags("FROM", &flags)?;
    let words: Vec<&str> = text.split_whitespace().collect();
    let image = match words[..] {
        [image] => image,
        // With a single stage nobody can refer to the name.
        [image, separator, name] if separator.eq_ignore_ascii_case("as") => {
            let mut letters = name.bytes();
            let valid = letters.next().is_some_and(|b| b.is_ascii_alphabetic())
                && letters.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
            if !valid {
                return wrong(format!("invalid stage name {name:?}"));
            }
            image
        }
        _ => return wrong("FROM needs one image, optionally followed by AS and a name"),
    };
    if image == "scratch" {
        return unsupported("FROM scratch");
    }
    Ok(Word::parse(image)?)
}

fn parse_instruction(name: &str, text: &str) -> Result1<Instruction> {
    let (flags, text) = take_flags(text);
    let text = text.trim();
    match name {
        "ADD" | "ONBUILD" => return unsupported(name),
        "RUN" | "COPY" | "WORKDIR" | "ENV" | "ARG" | "USER" | "CMD" | "ENTRYPOINT" | "SHELL"
        | "EXPOSE" | "LABEL" | "MAINTAINER" | "STOPSIGNAL" | "HEALTHCHECK" | "VOLUME" => {}
        _ => return wrong(format!("unknown instruction {name}")),
    }
    if !matches!(name, "COPY" | "HEALTHCHECK") {
        no_flags(name, &flags)?;
    }
    if text.is_empty() {
        return wrong(format!("{name} needs at least one argument"));
    }
    Ok(match name {
        "RUN" => match parse_command(text) {
            Command::Exec(argv) if argv.is_empty() => return wrong("RUN needs a command"),
            command => Instruction::Run(command),
        },
        "CMD" => Instruction::Cmd(parse_command(text)),
        "ENTRYPOINT" => Instruction::Entrypoint(parse_command(text)),
        "SHELL" => match parse_json(text) {
            Some(argv) if !argv.is_empty() => Instruction::Shell(argv),
            _ => return wrong("SHELL needs a JSON array such as [\"/bin/sh\", \"-c\"]"),
        },
        "COPY" => Instruction::Copy(parse_copy(&flags, text)?),
        "WORKDIR" => Instruction::Workdir(Word::parse(text)?),
        "USER" => match text.split_whitespace().count() {
            1 => Instruction::User(Word::parse(text)?),
            _ => return wrong("USER needs exactly one argument"),
        },
        "STOPSIGNAL" => match text.split_whitespace().count() {
            1 => Instruction::StopSignal(Word::parse(text)?),
            _ => return wrong("STOPSIGNAL needs exactly one argument"),
        },
        "ENV" => Instruction::Env(parse_pairs(name, text)?),
        "LABEL" => Instruction::Label(parse_pairs(name, text)?),
        "ARG" => Instruction::Arg(parse_args(text)?),
        "EXPOSE" => Instruction::Expose(parse_all(text.split_whitespace())?),
        "MAINTAINER" => Instruction::Maintainer(text.to_owned()),
        "HEALTHCHECK" => Instruction::HealthCheck(parse_health_check(&flags, text)?),
        // Checked above.
        _ => Instruction::Volume(match parse_json(text) {
            Some(paths) if paths.is_empty() => return wrong("VOLUME needs at least one path"),
            Some(paths) => Volumes::Exact(parse_all(paths.iter().map(String::as_str))?),
            None => Volumes::Split(parse_all(text.split_whitespace())?),
        }),
    })
}

fn parse_all<'a>(texts: impl Iterator<Item = &'a str>) -> Result1<Vec<Word>> {
    Ok(texts.map(Word::parse).collect::<Result<_, _>>()?)
}

fn parse_json(text: &str) -> Option<Vec<String>> {
    text.starts_with('[')
        .then(|| serde_json::from_str(text).ok())
        .flatten()
}

/// Like Docker, text that only looks like a JSON array is a line for the shell.
fn parse_command(text: &str) -> Command {
    parse_json(text).map_or_else(|| Command::Shell(text.to_owned()), Command::Exec)
}

fn parse_copy(flags: &[Flag<'_>], text: &str) -> Result1<CopyFiles> {
    let (mut chown, mut chmod) = (None, None);
    for flag in flags {
        let target = match flag.name {
            "chown" => &mut chown,
            "chmod" => &mut chmod,
            name => return unsupported(format!("COPY --{name}")),
        };
        let Some(value) = flag.value.filter(|value| !value.is_empty()) else {
            return wrong(format!("COPY --{} needs a value", flag.name));
        };
        if target.replace(Word::parse(value)?).is_some() {
            return wrong(format!("COPY --{} is given twice", flag.name));
        }
    }
    let mut paths = match parse_json(text) {
        Some(paths) => parse_all(paths.iter().map(String::as_str))?,
        None => parse_all(text.split_whitespace())?,
    };
    match paths.pop() {
        Some(destination) if !paths.is_empty() => Ok(CopyFiles {
            sources: paths,
            destination,
            chown,
            chmod,
        }),
        _ => wrong("COPY needs at least one source and a destination"),
    }
}

/// `NAME=value ...`, or the older `NAME value with spaces`.
fn parse_pairs(instruction: &str, text: &str) -> Result1<Vec<(Word, Word)>> {
    let words = words::split(text);
    if !words[0].contains('=') {
        let Some((name, value)) = text.split_once(char::is_whitespace) else {
            return wrong(format!(
                "{instruction} {text} has no value, use {text}=value"
            ));
        };
        return Ok(vec![(Word::parse(name)?, Word::parse(value.trim_start())?)]);
    }
    words
        .iter()
        .map(|word| match word.split_once('=') {
            Some(("", _)) => wrong(format!("{instruction} {word:?} has no name")),
            Some((name, value)) => Ok((Word::parse(name)?, Word::parse(value)?)),
            None => wrong(format!(
                "{instruction} {word:?} has no '='; quote values that contain spaces"
            )),
        })
        .collect()
}

fn parse_args(text: &str) -> Result1<Vec<Arg>> {
    words::split(text)
        .iter()
        .map(|word| {
            let (name, default) = match word.split_once('=') {
                Some((name, value)) => (name, Some(Word::parse(value)?)),
                None => (word.as_str(), None),
            };
            let valid = !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name
                    .chars()
                    .all(|c| c == '_' || c == '-' || c == '.' || c.is_alphanumeric());
            if !valid {
                return wrong(format!("invalid ARG name {name:?}"));
            }
            Ok(Arg {
                name: name.to_owned(),
                default,
            })
        })
        .collect()
}

fn parse_health_check(flags: &[Flag<'_>], text: &str) -> Result1<Option<HealthCheck>> {
    let (kind, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let rest = rest.trim();
    if kind.eq_ignore_ascii_case("none") {
        return if flags.is_empty() && rest.is_empty() {
            Ok(None)
        } else {
            wrong("HEALTHCHECK NONE takes no options or arguments")
        };
    }
    if !kind.eq_ignore_ascii_case("cmd") {
        return wrong(format!("HEALTHCHECK needs CMD or NONE, not {kind:?}"));
    }
    let command = match parse_command(rest) {
        Command::Shell(line) if line.is_empty() => return wrong("HEALTHCHECK CMD needs a command"),
        Command::Exec(argv) if argv.is_empty() => {
            return wrong("HEALTHCHECK CMD needs a command");
        }
        command => command,
    };
    let mut check = HealthCheck {
        command,
        interval: None,
        timeout: None,
        start_period: None,
        start_interval: None,
        retries: None,
    };
    for flag in flags {
        let value = flag.value.unwrap_or_default();
        let bad = || Failure::Wrong(format!("HEALTHCHECK --{}={value} is not valid", flag.name));
        let duration = || {
            parse_duration(value)
                // Zero stands for the default.
                .filter(|time| time.is_zero() || *time >= Duration::from_millis(1))
                .ok_or_else(bad)
        };
        match flag.name {
            "interval" => check.interval = Some(duration()?),
            "timeout" => check.timeout = Some(duration()?),
            "start-period" => check.start_period = Some(duration()?),
            "start-interval" => check.start_interval = Some(duration()?),
            "retries" => check.retries = Some(value.parse().map_err(|_| bad())?),
            name => return unsupported(format!("HEALTHCHECK --{name}")),
        }
    }
    Ok(Some(check))
}

/// Durations of Go, such as `1m30s` or `1.5h`.
fn parse_duration(text: &str) -> Option<Duration> {
    if text == "0" {
        return Some(Duration::ZERO);
    }
    let mut rest = text;
    let mut nanoseconds = 0.0_f64;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| c != '.' && !c.is_ascii_digit())?;
        let number: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        // Longer units first, because "m" is the start of "ms".
        let (unit, factor) = [
            ("ns", 1.0),
            ("us", 1e3),
            ("µs", 1e3),
            ("ms", 1e6),
            ("s", 1e9),
            ("m", 60e9),
            ("h", 3600e9),
        ]
        .into_iter()
        .find(|(unit, _)| rest.starts_with(unit))?;
        rest = &rest[unit.len()..];
        nanoseconds += number * factor;
    }
    // About 292 years, the limit of Docker.
    (!text.is_empty() && nanoseconds < i64::MAX as f64)
        .then(|| Duration::from_nanos(nanoseconds as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Instruction {
        let parsed = parse(&format!("FROM a\n{text}")).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        parsed.dockerfile.steps[0].instruction.clone()
    }

    fn problems(content: &str) -> Vec<Problem> {
        parse(content).err().unwrap_or_default()
    }

    fn strings(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    fn plain(word: &Word) -> String {
        word.expand(&|_| None)
    }

    #[test]
    fn commands_have_two_forms() {
        assert_eq!(
            one(r#"run ["a", "b c"]"#),
            Instruction::Run(Command::Exec(strings(&["a", "b c"])))
        );
        for text in ["echo $x 'y'", "[ -f x ] && y", "['a']"] {
            assert_eq!(
                one(&format!("CMD {text}")),
                Instruction::Cmd(Command::Shell(text.to_owned()))
            );
        }
        assert_eq!(
            one("ENTRYPOINT []"),
            Instruction::Entrypoint(Command::Exec(vec![]))
        );
        assert_eq!(
            one(r#"SHELL ["/bin/sh", "-ec"]"#),
            Instruction::Shell(strings(&["/bin/sh", "-ec"]))
        );
    }

    #[test]
    fn copy_reads_flags_and_paths() {
        let Instruction::Copy(copy) = one("COPY --chown=a:b --chmod=u=rwX,go=rX x y /z/") else {
            panic!();
        };
        assert_eq!(copy.sources.len(), 2);
        assert_eq!(plain(&copy.destination), "/z/");
        assert_eq!(plain(&copy.chown.unwrap()), "a:b");
        assert_eq!(plain(&copy.chmod.unwrap()), "u=rwX,go=rX");
        let Instruction::Copy(copy) = one(r#"COPY ["a b", "/c d"]"#) else {
            panic!();
        };
        assert_eq!(plain(&copy.sources[0]), "a b");
    }

    #[test]
    fn pairs_have_two_forms() {
        let pairs = |text: &str| match one(text) {
            Instruction::Env(pairs) | Instruction::Label(pairs) => pairs
                .iter()
                .map(|(name, value)| (plain(name), plain(value)))
                .collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            pairs(r#"ENV A=1 B="x y" C='$z' D=a\ b E="#),
            [
                pair("A", "1"),
                pair("B", "x y"),
                pair("C", "$z"),
                pair("D", "a b"),
                pair("E", "")
            ]
        );
        assert_eq!(pairs("ENV A some  text"), [pair("A", "some  text")]);
        assert_eq!(pairs(r#"LABEL "a.b"="c=d""#), [pair("a.b", "c=d")]);
    }

    #[test]
    fn args_may_have_defaults() {
        let parsed = parse("ARG V=1\nFROM a:$V AS main\nARG A B=2")
            .unwrap()
            .dockerfile;
        assert_eq!(parsed.global_args[0].name, "V");
        assert_eq!(parsed.from_line, 2);
        let Instruction::Arg(args) = &parsed.steps[0].instruction else {
            panic!();
        };
        assert_eq!((args[0].name.as_str(), &args[0].default), ("A", &None));
        assert_eq!(plain(args[1].default.as_ref().unwrap()), "2");
    }

    #[test]
    fn health_checks_have_options() {
        let Instruction::HealthCheck(Some(check)) =
            one("HEALTHCHECK --interval=1m30s --timeout=1.5s --retries=3 CMD curl x || exit 1")
        else {
            panic!();
        };
        assert_eq!(check.interval, Some(Duration::from_secs(90)));
        assert_eq!(check.timeout, Some(Duration::from_millis(1500)));
        assert_eq!(check.retries, Some(3));
        assert_eq!(check.command, Command::Shell("curl x || exit 1".to_owned()));
        assert_eq!(one("HEALTHCHECK none"), Instruction::HealthCheck(None));
        // AC-007-21
        for text in [
            "--interval=abc CMD x",
            "--interval=1 CMD x",
            "--retries=-1 CMD x",
            "CMD",
            "x",
        ] {
            let found = problems(&format!("FROM a\nHEALTHCHECK {text}"));
            assert_eq!(found.len(), 1, "{text}");
            assert_eq!(found[0].line, 2);
        }
    }

    /// AC-010-1, AC-010-2 and AC-010-3
    #[test]
    fn everything_unsupported_is_reported_at_once() {
        let content = "FROM --platform=linux/amd64 a\n\
                       ADD x /x\n\
                       RUN --mount=type=cache,target=/c x\n\
                       RUNN x\n\
                       COPY --from=b x /x\n\
                       COPY --link x /x\n\
                       ONBUILD RUN x\n\
                       RUN <<EOF\n\
                       BLA\n\
                       EOF\n\
                       RUN --network=none x\n\
                       ENV A=${B:?no}\n\
                       FROM scratch\n\
                       CMD --nope x\n";
        let found = problems(content);
        for (line, part) in [
            (1, "--platform"),
            (2, "ADD is not supported"),
            (3, "RUN --mount is not supported"),
            (4, "unknown instruction RUNN"),
            (5, "COPY --from"),
            (6, "COPY --link"),
            (7, "ONBUILD"),
            (8, "<<EOF"),
            (11, "RUN --network"),
            (12, "${B:?...}"),
            (13, "scratch"),
            (13, "multi-stage"),
            (14, "CMD --nope"),
        ] {
            assert!(
                found
                    .iter()
                    .any(|p| p.line == line && p.message.contains(part)),
                "{line} {part}: {found:#?}"
            );
        }
        assert_eq!(found.len(), 13, "{found:#?}");
        assert!(!found[3].message.contains("not supported"));
    }

    #[test]
    fn mistakes_are_reported_with_their_line() {
        for (text, part) in [
            ("SHELL /bin/sh -c", "JSON"),
            ("SHELL []", "JSON"),
            ("COPY a", "destination"),
            ("ENV A", "no value"),
            ("ENV A=1 B", "'='"),
            ("LABEL", "at least one"),
            ("USER a b", "exactly one"),
            ("ARG 1a", "ARG name"),
            ("RUN []", "command"),
            ("COPY --chown= a b", "--chown"),
            ("WORKDIR \"a", "quote"),
            ("VOLUME []", "path"),
        ] {
            let found = problems(&format!("FROM a\n\n{text}"));
            assert_eq!(found.len(), 1, "{text}: {found:?}");
            assert_eq!(found[0].line, 3);
            assert!(found[0].message.contains(part), "{found:?}");
        }
    }

    /// AC-006-5
    #[test]
    fn a_file_without_from_is_refused() {
        for (content, part) in [
            ("", "no instructions"),
            ("# only a comment\n\n", "no instructions"),
            ("ARG A=1", "no FROM"),
            ("RUN x", "before the first FROM"),
            ("FROM", "needs one image"),
            ("FROM a b", "needs one image"),
        ] {
            let found = problems(content);
            assert!(
                found.iter().any(|p| p.message.contains(part)),
                "{content:?}: {found:?}"
            );
        }
    }
}
