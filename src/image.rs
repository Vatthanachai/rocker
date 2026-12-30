//! Configs of images.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::digest::Digest;

/// Image config as written by the tool that built the image. What rocker does
/// not know is kept, so that it survives a build on top of the image.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageConfig {
    /// RFC 3339 time. Some tools leave it out or write other text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<RunDefaults>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rootfs: Option<RootFs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<Value>>,
    /// Architecture, operating system and others.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// What a container uses unless the command line says otherwise. Docker writes
/// `null` for unset lists.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RunDefaults {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cmd: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_build: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    /// Keys are ports such as `80/tcp`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposed_ports: Option<Map<String, Value>>,
    /// Keys are paths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volumes: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub healthcheck: Option<Value>,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// Uncompressed layer digests from bottom to top.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootFs {
    #[serde(rename = "type")]
    pub kind: String,
    pub diff_ids: Vec<Digest>,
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

impl RunDefaults {
    /// Instructions of the image that are recorded but do nothing yet.
    pub fn without_effect(&self) -> Vec<&'static str> {
        let mut instructions = Vec::new();
        let test = self
            .healthcheck
            .as_ref()
            .and_then(|check| check.get("Test"));
        let first = test.and_then(|test| test.get(0)).and_then(Value::as_str);
        // An empty test means that nothing is said about it.
        if first.is_some_and(|first| first != "NONE") {
            instructions.push("HEALTHCHECK");
        }
        if self.volumes.as_ref().is_some_and(|paths| !paths.is_empty()) {
            instructions.push("VOLUME");
        }
        instructions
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
            r#"{"config": {"Env": null, "Cmd": null, "Volumes": null, "Healthcheck": null}}"#,
        ] {
            let config: ImageConfig = serde_json::from_str(json).unwrap();
            assert_eq!(config.created(), None);
            assert_eq!(config.run_defaults(), RunDefaults::default());
        }
    }

    #[test]
    fn reads_docker_field_names_and_keeps_the_rest() {
        let json = serde_json::json!({
            "created": "2026-11-05T18:01:05.474909592Z", "architecture": "amd64",
            "config": {
                "Env": ["A=b"], "Entrypoint": ["e"], "Cmd": ["c"], "WorkingDir": "/w",
                "User": "u", "Shell": ["s"], "OnBuild": ["RUN x"], "StopSignal": "TERM",
                "ExposedPorts": {"80/tcp": {}}, "Volumes": {"/v": {}}, "Labels": {"a": "b"},
                "Healthcheck": {"Test": ["CMD", "x"]}, "ArgsEscaped": true,
            },
            "rootfs": {"type": "layers", "diff_ids": []},
        });
        let config: ImageConfig = serde_json::from_value(json.clone()).unwrap();
        assert!(config.created().is_some());
        assert_eq!(serde_json::to_value(&config).unwrap(), json);
        let defaults = config.run_defaults();
        assert_eq!(defaults.env.unwrap(), ["A=b"]);
        assert_eq!(defaults.entrypoint.unwrap(), ["e"]);
        assert_eq!(defaults.cmd.unwrap(), ["c"]);
        assert_eq!(defaults.working_dir.unwrap(), "/w");
        assert_eq!(defaults.user.unwrap(), "u");
        assert_eq!(defaults.stop_signal.unwrap(), "TERM");
        assert_eq!(defaults.on_build.unwrap(), ["RUN x"]);
        assert_eq!(defaults.other.len(), 1);
    }

    #[test]
    fn knows_what_has_no_effect() {
        for (json, expected) in [
            (r"{}", &[][..]),
            (r#"{"Healthcheck": {}, "Volumes": {}}"#, &[]),
            (r#"{"Healthcheck": {"Test": ["NONE"]}}"#, &[]),
            (
                r#"{"Healthcheck": {"Test": ["CMD", "x"]}, "Volumes": {"/v": {}}}"#,
                &["HEALTHCHECK", "VOLUME"],
            ),
        ] {
            let defaults: RunDefaults = serde_json::from_str(json).unwrap();
            assert_eq!(defaults.without_effect(), expected);
        }
    }
}
