//! `extension.toml` manifest parsing (`Extensions-Design.md` §4.3).

use mv_ext_proto::v2;
use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationMode {
    #[default]
    OnDemand,
    AlwaysOn,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExtensionSection {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub min_backend_version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeSection {
    #[serde(default)]
    pub activation: ActivationMode,
    #[serde(default = "default_idle_ttl")]
    pub idle_ttl_seconds: u64,
    #[serde(default)]
    pub requires_antibot: bool,
    #[serde(default)]
    pub requires_browser: bool,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
}

impl Default for RuntimeSection {
    fn default() -> Self {
        Self {
            activation: ActivationMode::default(),
            idle_ttl_seconds: default_idle_ttl(),
            requires_antibot: false,
            requires_browser: false,
            allowed_hosts: Vec::new(),
        }
    }
}

fn default_idle_ttl() -> u64 {
    900
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpstreamRefSection {
    pub repository: String,
    pub package: String,
    #[serde(default)]
    pub source_paths: Vec<String>,
    #[serde(default)]
    pub last_synced_version: String,
    #[serde(default)]
    pub last_synced_commit: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExtensionConfig {
    pub extension: ExtensionSection,
    #[serde(default)]
    pub runtime: RuntimeSection,
    #[serde(default)]
    pub upstream_ref: Option<UpstreamRefSection>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid extension.toml: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid extension.toml: {0}")]
    Invalid(String),
    #[error("cannot read extension.toml: {0}")]
    Io(#[from] std::io::Error),
}

impl ExtensionConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let cfg: Self = toml::from_str(raw)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        Self::from_toml_str(&std::fs::read_to_string(path)?)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let e = &self.extension;
        if e.name.trim().is_empty() {
            return Err(ConfigError::Invalid("extension.name is empty".into()));
        }
        if e.version.trim().is_empty() {
            return Err(ConfigError::Invalid("extension.version is empty".into()));
        }
        let id = e.id.as_str();
        let safe = !id.is_empty()
            && id.len() <= 96
            && id.starts_with(|c: char| c.is_ascii_alphanumeric())
            && !id.contains("..")
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !safe {
            return Err(ConfigError::Invalid(format!(
                "extension.id '{id}' is empty or contains unsafe characters"
            )));
        }
        Ok(())
    }

    #[must_use]
    pub fn to_extension_info(&self, commit: &str, built_at: &str) -> v2::ExtensionInfo {
        let (upstream_name, upstream_version) = self
            .upstream_ref
            .as_ref()
            .map(|u| (u.package.clone(), u.last_synced_version.clone()))
            .unwrap_or_default();
        v2::ExtensionInfo {
            id: self.extension.id.clone(),
            name: self.extension.name.clone(),
            version: self.extension.version.clone(),
            upstream_name,
            upstream_version,
            commit: commit.to_owned(),
            built_at: built_at.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
[extension]
id = "mangafire"
name = "MangaFire"
version = "2.0.0"
min_backend_version = "0.1.0"

[runtime]
activation = "always_on"
idle_ttl_seconds = 60
requires_antibot = true
requires_browser = true
allowed_hosts = ["mangafire.to"]

[upstream_ref]
repository = "keiyoushi"
package = "eu.kanade.tachiyomi.extension.all.mangafire"
source_paths = ["src/all/mangafire"]
last_synced_version = "1.6.40"
last_synced_commit = "a1b2c3"
"#;

    #[test]
    fn parses_valid_manifest() {
        let cfg = ExtensionConfig::from_toml_str(VALID).unwrap();
        assert_eq!(cfg.runtime.activation, ActivationMode::AlwaysOn);
        assert!(cfg.runtime.requires_browser);
        let info = cfg.to_extension_info("abc", "now");
        assert_eq!(info.id, "mangafire");
        assert_eq!(info.upstream_version, "1.6.40");
        assert_eq!(info.commit, "abc");
    }

    #[test]
    fn defaults_to_on_demand() {
        let cfg =
            ExtensionConfig::from_toml_str("[extension]\nid=\"a\"\nname=\"A\"\nversion=\"1\"\n")
                .unwrap();
        assert_eq!(cfg.runtime.activation, ActivationMode::OnDemand);
        assert_eq!(cfg.runtime.idle_ttl_seconds, 900);
    }

    #[test]
    fn rejects_unsafe_or_empty_fields() {
        for id in ["", "../x", "a/b", "-a"] {
            let raw = format!("[extension]\nid=\"{id}\"\nname=\"A\"\nversion=\"1\"\n");
            assert!(ExtensionConfig::from_toml_str(&raw).is_err(), "{id}");
        }
        assert!(
            ExtensionConfig::from_toml_str("[extension]\nid=\"a\"\nname=\"\"\nversion=\"1\"\n")
                .is_err()
        );
        assert!(ExtensionConfig::from_toml_str("not toml [").is_err());
    }
}
