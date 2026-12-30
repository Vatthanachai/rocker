//! Manifests, indexes and image configs, in both OCI and Docker schema 2 form.

use std::fmt;

use serde::{Deserialize, Deserializer};

use super::RegistryError;
use crate::digest::Digest;

/// Media types rocker understands, for the `Accept` header.
pub(super) const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.oci.image.manifest.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json";

const CONFIG_TYPES: [&str; 2] = [
    "application/vnd.oci.image.config.v1+json",
    "application/vnd.docker.container.image.v1+json",
];
const LAYER_TYPES: [&str; 5] = [
    "application/vnd.oci.image.layer.v1.tar",
    "application/vnd.oci.image.layer.v1.tar+gzip",
    "application/vnd.oci.image.layer.v1.tar+zstd",
    "application/vnd.docker.image.rootfs.diff.tar",
    "application/vnd.docker.image.rootfs.diff.tar.gzip",
];

/// The only platform rocker supports (A7).
const WANTED: &str = "linux/amd64";

/// Pointer to content by digest.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Descriptor {
    #[serde(default)]
    pub media_type: String,
    pub digest: Digest,
    pub size: u64,
    #[serde(default)]
    pub platform: Option<Platform>,
}

/// Operating system and CPU an image is built for.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct Platform {
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub architecture: String,
    #[serde(default)]
    pub variant: Option<String>,
}

impl Platform {
    /// Variants above `v1` need CPU features the host may lack.
    fn is_wanted(&self) -> bool {
        self.os == "linux"
            && self.architecture == "amd64"
            && matches!(self.variant.as_deref(), None | Some("" | "v1"))
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.os, self.architecture)?;
        match self.variant.as_deref() {
            None | Some("") => Ok(()),
            Some(variant) => write!(f, "/{variant}"),
        }
    }
}

/// Platforms an image is available for, shown when none fits.
#[derive(Debug, PartialEq, Eq)]
pub struct PlatformList(pub Vec<Platform>);

impl fmt::Display for PlatformList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("none");
        }
        for (index, platform) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{platform}")?;
        }
        Ok(())
    }
}

/// What a manifest URL returned.
#[derive(Debug)]
pub(super) enum Document {
    Index(Index),
    Manifest(Manifest),
}

/// Images of one tag for several platforms.
#[derive(Debug)]
pub(super) struct Index(Vec<Descriptor>);

/// One image.
#[derive(Debug)]
pub(super) struct Manifest {
    pub config: Descriptor,
    pub layers: Vec<Descriptor>,
}

/// Parses a manifest or index and rejects content that is not a container image.
pub(super) fn parse(bytes: &[u8]) -> Result<Document, RegistryError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Raw {
        schema_version: u32,
        manifests: Option<Vec<Descriptor>>,
        config: Option<Descriptor>,
        layers: Option<Vec<Descriptor>>,
    }

    let raw: Raw = serde_json::from_slice(bytes)
        .map_err(|error| RegistryError::Invalid(format!("manifest: {error}")))?;
    if raw.schema_version != 2 {
        return Err(RegistryError::Invalid(format!(
            "manifest schema version {} is not supported",
            raw.schema_version
        )));
    }
    match (raw.manifests, raw.config, raw.layers) {
        (Some(manifests), None, None) => Ok(Document::Index(Index(manifests))),
        (None, Some(config), Some(layers)) => {
            if !CONFIG_TYPES.contains(&config.media_type.as_str()) {
                return Err(RegistryError::Invalid(format!(
                    "not a container image (config type {:?})",
                    config.media_type
                )));
            }
            if let Some(layer) = layers
                .iter()
                .find(|layer| !LAYER_TYPES.contains(&layer.media_type.as_str()))
            {
                return Err(RegistryError::Invalid(format!(
                    "unsupported layer type {:?}",
                    layer.media_type
                )));
            }
            if layers.is_empty() {
                return Err(RegistryError::Invalid("the image has no layers".to_owned()));
            }
            Ok(Document::Manifest(Manifest { config, layers }))
        }
        // Content that is both could mean different things to different tools.
        _ => Err(RegistryError::Invalid(
            "the manifest is neither an image nor an index".to_owned(),
        )),
    }
}

impl Index {
    /// Digest of the manifest for the supported platform.
    pub(super) fn select(self) -> Result<Digest, RegistryError> {
        let mut available = Vec::new();
        for descriptor in self.0 {
            let platform = descriptor.platform.unwrap_or_default();
            if platform.is_wanted() {
                return Ok(descriptor.digest);
            }
            // Build attestations are listed as unknown/unknown.
            if !platform.os.is_empty() && platform.os != "unknown" {
                available.push(platform);
            }
        }
        Err(RegistryError::NoPlatform {
            wanted: WANTED,
            available: PlatformList(available),
        })
    }
}

/// The parts of an image config needed to store the image. The rest is kept as
/// raw bytes.
#[derive(Debug, Deserialize)]
pub struct ImageConfig {
    #[serde(flatten)]
    pub platform: Platform,
    pub rootfs: RootFs,
}

/// Uncompressed layer digests from bottom to top.
#[derive(Debug, Deserialize)]
pub struct RootFs {
    #[serde(default, deserialize_with = "null_as_default")]
    pub diff_ids: Vec<Digest>,
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

impl ImageConfig {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, RegistryError> {
        serde_json::from_slice(bytes)
            .map_err(|error| RegistryError::Invalid(format!("image config: {error}")))
    }

    /// Checks the platform and that every layer has a digest.
    pub(super) fn checked_diff_ids(self, layers: usize) -> Result<Vec<Digest>, RegistryError> {
        if !self.platform.is_wanted() {
            return Err(RegistryError::NoPlatform {
                wanted: WANTED,
                available: PlatformList(vec![self.platform]),
            });
        }
        if self.rootfs.diff_ids.len() != layers {
            return Err(RegistryError::Invalid(format!(
                "the manifest has {layers} layers but the config has {}",
                self.rootfs.diff_ids.len()
            )));
        }
        Ok(self.rootfs.diff_ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(name: &str) -> Digest {
        Digest::of(name.as_bytes())
    }

    fn index(platforms: &[(&str, &str, Option<&str>)]) -> Result<Digest, RegistryError> {
        let manifests: Vec<_> = platforms
            .iter()
            .map(|(os, architecture, variant)| {
                serde_json::json!({
                    "mediaType": "application/vnd.oci.image.manifest.v1+json",
                    "digest": digest(&format!("{os}/{architecture}/{variant:?}")),
                    "size": 1,
                    "platform": {"os": os, "architecture": architecture, "variant": variant},
                })
            })
            .collect();
        let json = serde_json::json!({"schemaVersion": 2, "manifests": manifests});
        match parse(json.to_string().as_bytes()).unwrap() {
            Document::Index(index) => index.select(),
            Document::Manifest(_) => panic!("expected an index"),
        }
    }

    #[test]
    fn selects_linux_amd64() {
        let selected = index(&[
            ("linux", "arm64", Some("v8")),
            ("linux", "amd64", Some("v3")),
            ("linux", "amd64", None),
        ]);
        assert_eq!(selected.unwrap(), digest("linux/amd64/None"));
    }

    #[test]
    fn missing_platform_lists_the_available_ones() {
        let error = index(&[
            ("linux", "arm64", Some("v8")),
            ("unknown", "unknown", None),
            ("windows", "amd64", None),
        ])
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "no image for linux/amd64; available: linux/arm64/v8, windows/amd64"
        );
    }

    fn manifest_json(config_type: &str, layer_type: &str) -> serde_json::Value {
        serde_json::json!({
            "schemaVersion": 2,
            "config": {"mediaType": config_type, "digest": digest("c"), "size": 1},
            "layers": [{"mediaType": layer_type, "digest": digest("l"), "size": 1}],
        })
    }

    #[test]
    fn accepts_oci_and_docker_manifests() {
        for (config, layer) in [
            (CONFIG_TYPES[0], LAYER_TYPES[1]),
            (CONFIG_TYPES[1], LAYER_TYPES[4]),
        ] {
            let json = manifest_json(config, layer).to_string();
            assert!(matches!(parse(json.as_bytes()), Ok(Document::Manifest(_))));
        }
    }

    #[test]
    fn rejects_other_documents() {
        let valid = manifest_json(CONFIG_TYPES[0], LAYER_TYPES[0]);
        let mut both = valid.clone();
        both["manifests"] = serde_json::json!([]);
        let mut old = valid.clone();
        old["schemaVersion"] = 1.into();
        let mut no_layers = valid.clone();
        no_layers["layers"] = serde_json::json!([]);
        let mut traversal = valid;
        traversal["config"]["digest"] = "sha256:../../etc/passwd".into();
        for json in [
            both,
            old,
            no_layers,
            traversal,
            manifest_json("application/vnd.cncf.helm.config.v1+json", LAYER_TYPES[0]),
            manifest_json(CONFIG_TYPES[0], "text/plain"),
            serde_json::json!({"schemaVersion": 2}),
            serde_json::json!([]),
        ] {
            assert!(parse(json.to_string().as_bytes()).is_err(), "{json}");
        }
    }

    #[test]
    fn config_must_match_platform_and_layer_count() {
        let config = |architecture: &str| {
            let json = serde_json::json!({
                "os": "linux", "architecture": architecture,
                "rootfs": {"type": "layers", "diff_ids": [digest("a")]},
                "config": null,
            });
            ImageConfig::parse(json.to_string().as_bytes()).unwrap()
        };
        assert_eq!(config("amd64").checked_diff_ids(1).unwrap(), [digest("a")]);
        assert!(config("amd64").checked_diff_ids(2).is_err());
        assert!(matches!(
            config("arm64").checked_diff_ids(1),
            Err(RegistryError::NoPlatform { .. })
        ));
    }
}
