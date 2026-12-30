//! Combines what the image says with what the user says.

use crate::error::Error;
use crate::image::RunDefaults;

pub(super) const DEFAULT_PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Values from the command line that replace those of the image.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    pub entrypoint: Option<String>,
    /// Arguments after the image name.
    pub args: Vec<String>,
    /// `NAME=VALUE`, or `NAME` to take the value from the host.
    pub env: Vec<String>,
    pub working_dir: Option<String>,
    pub user: Option<String>,
}

/// What a container finally runs.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Settings {
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub working_dir: String,
    pub user: String,
}

/// Combines everything. `HOME` is missing from the result if nobody has set it,
/// because only the container knows the home directory of the user.
pub(super) fn combine(
    image: RunDefaults,
    overrides: &Overrides,
    hostname: &str,
    tty: bool,
    host_env: impl Fn(&str) -> Option<String>,
) -> Result<Settings, Error> {
    let not_empty = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());

    let (mut argv, default_args) = match &overrides.entrypoint {
        // The arguments of the image belong to its own entrypoint.
        Some(entrypoint) => (
            Some(entrypoint.clone())
                .filter(|program| !program.is_empty())
                .into_iter()
                .collect(),
            None,
        ),
        None => (image.entrypoint.unwrap_or_default(), image.cmd),
    };
    if overrides.args.is_empty() {
        argv.extend(default_args.unwrap_or_default());
    } else {
        argv.extend(overrides.args.iter().cloned());
    }
    if argv.is_empty() {
        return Err(Error::NoCommand);
    }

    let mut env = vec![
        format!("PATH={DEFAULT_PATH}"),
        format!("HOSTNAME={hostname}"),
    ];
    if tty {
        env.push("TERM=xterm".to_owned());
    }
    for entry in image.env.into_iter().flatten() {
        set(&mut env, entry);
    }
    for entry in &overrides.env {
        let name = entry.split('=').next().unwrap_or_default();
        if name.is_empty() {
            return Err(Error::InvalidEnvironment(entry.clone()));
        }
        if entry.contains('=') {
            set(&mut env, entry.clone());
        } else if let Some(value) = host_env(name) {
            set(&mut env, format!("{name}={value}"));
        }
    }

    Ok(Settings {
        argv,
        env,
        working_dir: not_empty(&overrides.working_dir)
            .or_else(|| not_empty(&image.working_dir))
            .unwrap_or_else(|| "/".to_owned()),
        user: not_empty(&overrides.user)
            .or(image.user)
            .unwrap_or_default(),
    })
}

/// Adds a variable or replaces its value.
pub(super) fn set(env: &mut Vec<String>, entry: String) {
    let name = |entry: &str| entry.split('=').next().unwrap_or_default().to_owned();
    let new = name(&entry);
    match env.iter_mut().find(|existing| name(existing) == new) {
        Some(existing) => *existing = entry,
        None => env.push(entry),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    fn argv(
        entrypoint: Option<&[&str]>,
        cmd: Option<&[&str]>,
        new_entrypoint: Option<&str>,
        args: &[&str],
    ) -> Option<Vec<String>> {
        let image = RunDefaults {
            entrypoint: entrypoint.map(strings),
            cmd: cmd.map(strings),
            ..RunDefaults::default()
        };
        let overrides = Overrides {
            entrypoint: new_entrypoint.map(str::to_owned),
            args: strings(args),
            ..Overrides::default()
        };
        combine(image, &overrides, "h", false, |_| None)
            .ok()
            .map(|settings| settings.argv)
    }

    /// AC-002-8
    #[test]
    fn arguments_replace_cmd_and_follow_entrypoint() {
        let (entry, cmd) = (Some(&["e", "1"][..]), Some(&["c", "2"][..]));
        for (actual, expected) in [
            (argv(entry, cmd, None, &[]), &["e", "1", "c", "2"][..]),
            (argv(entry, cmd, None, &["x", "-y"]), &["e", "1", "x", "-y"]),
            (argv(None, cmd, None, &[]), &["c", "2"]),
            (argv(None, cmd, None, &["x"]), &["x"]),
            (argv(entry, None, None, &[]), &["e", "1"]),
            (argv(entry, cmd, Some("n"), &[]), &["n"]),
            (argv(entry, cmd, Some("n"), &["x"]), &["n", "x"]),
            (argv(entry, cmd, Some(""), &["x"]), &["x"]),
        ] {
            assert_eq!(actual.unwrap(), expected);
        }
    }

    #[test]
    fn something_must_be_run() {
        assert_eq!(argv(None, None, None, &[]), None);
        assert_eq!(argv(Some(&["e"]), Some(&["c"]), Some(""), &[]), None);
    }

    /// AC-002-9
    #[test]
    fn options_win_over_the_image() {
        let image = RunDefaults {
            env: Some(strings(&["PATH=/image", "A=image", "B=image=1"])),
            cmd: Some(strings(&["c"])),
            working_dir: Some("/image".to_owned()),
            user: Some("image".to_owned()),
            ..RunDefaults::default()
        };
        let settings = combine(image.clone(), &Overrides::default(), "h", true, |_| None).unwrap();
        assert_eq!(
            settings.env,
            [
                "PATH=/image",
                "HOSTNAME=h",
                "TERM=xterm",
                "A=image",
                "B=image=1"
            ]
        );
        assert_eq!(settings.working_dir, "/image");
        assert_eq!(settings.user, "image");

        let overrides = Overrides {
            env: strings(&["A=new", "C=", "FROM_HOST", "NOT_ON_HOST"]),
            working_dir: Some("/new".to_owned()),
            user: Some("new".to_owned()),
            ..Overrides::default()
        };
        let host = |name: &str| (name == "FROM_HOST").then(|| "host".to_owned());
        let settings = combine(image, &overrides, "h", false, host).unwrap();
        assert_eq!(
            settings.env,
            [
                "PATH=/image",
                "HOSTNAME=h",
                "A=new",
                "B=image=1",
                "C=",
                "FROM_HOST=host"
            ]
        );
        assert_eq!(settings.working_dir, "/new");
        assert_eq!(settings.user, "new");
    }

    #[test]
    fn variables_need_a_name() {
        let overrides = Overrides {
            args: strings(&["x"]),
            env: strings(&["=value"]),
            ..Overrides::default()
        };
        let error = combine(RunDefaults::default(), &overrides, "h", false, |_| None).unwrap_err();
        assert!(error.to_string().contains("=value"), "{error}");
    }
}
