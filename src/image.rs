//! The parts of an image config that matter after the pull.

use serde::Deserialize;

/// Image config as written by the tool that built the image. Fields rocker
/// does not use yet stay in the stored file.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ImageConfig {
    /// RFC 3339 time. Some tools leave it out or write other text.
    #[serde(default)]
    created: Option<String>,
    #[serde(default)]
    config: Option<RunDefaults>,
}

/// What a container uses unless the command line says otherwise. Docker writes
/// `null` for unset lists.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase", default)]
pub struct RunDefaults {
    pub env: Option<Vec<String>>,
    pub entrypoint: Option<Vec<String>>,
    pub cmd: Option<Vec<String>>,
    pub working_dir: Option<String>,
    pub user: Option<String>,
}

impl ImageConfig {
    /// When the image was built, if known.
    pub fn created(&self) -> Option<jiff::Timestamp> {
        self.created.as_deref()?.parse().ok()
    }

    pub fn run_defaults(self) -> RunDefaults {
        self.config.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_missing_and_null_fields() {
        for json in [
            "{}",
            r#"{"config": null, "created": null}"#,
            r#"{"config": {"Env": null, "Cmd": null, "Volumes": null}}"#,
        ] {
            let config: ImageConfig = serde_json::from_str(json).unwrap();
            assert_eq!(config.created(), None);
            assert_eq!(config.run_defaults(), RunDefaults::default());
        }
    }

    #[test]
    fn reads_docker_field_names() {
        let config: ImageConfig = serde_json::from_str(
            r#"{"created": "2026-11-05T18:01:05.474909592Z",
                "config": {"Env": ["A=b"], "Entrypoint": ["e"], "Cmd": ["c"],
                           "WorkingDir": "/w", "User": "u"}}"#,
        )
        .unwrap();
        assert!(config.created().is_some());
        let defaults = config.run_defaults();
        assert_eq!(defaults.env.unwrap(), ["A=b"]);
        assert_eq!(defaults.entrypoint.unwrap(), ["e"]);
        assert_eq!(defaults.cmd.unwrap(), ["c"]);
        assert_eq!(defaults.working_dir.unwrap(), "/w");
        assert_eq!(defaults.user.unwrap(), "u");
    }
}
