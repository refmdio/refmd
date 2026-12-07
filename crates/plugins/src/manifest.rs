//! The manifest in a plugin module's `refmd-plugin` custom section
//! (docs/plugins.md, sections 1 and 4).

use serde::Deserialize;

use crate::PluginError;
use crate::capability::Capability;

/// The largest module.
pub const MAX_MODULE_SIZE: usize = 32 * 1024 * 1024;

/// The name of the custom section that holds the manifest.
pub const SECTION: &str = "refmd-plugin";

/// A plugin's manifest.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub name: serde_json::Value,
    pub version: String,
    pub publisher: String,
    #[serde(default)]
    pub description: serde_json::Value,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub contributes: Contributions,
    /// A stylesheet for the plugin's own views (docs/themes.md, section 10),
    /// which themes override.
    #[serde(default)]
    pub style: Option<String>,
}

/// The contributions a plugin declares (docs/plugins.md, section 6).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Contributions {
    #[serde(default)]
    pub commands: Vec<serde_json::Value>,
    #[serde(default)]
    pub renderers: Vec<Renderer>,
    #[serde(default)]
    pub document_types: Vec<serde_json::Value>,
    #[serde(default)]
    pub editor: Option<serde_json::Value>,
    #[serde(default)]
    pub processing: Vec<serde_json::Value>,
    #[serde(default)]
    pub tasks: Vec<Task>,
    /// Views of the plugin's own, not of a document, shown in a tab or the
    /// right sidebar (section 6.10).
    #[serde(default)]
    pub views: Vec<serde_json::Value>,
    /// The events the client sends the plugin (section 6.17).
    #[serde(default)]
    pub events: Vec<String>,
}

/// A renderer of fenced code blocks.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Renderer {
    pub language: String,
}

/// A background task.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Task {
    pub id: String,
    pub interval_minutes: u32,
}

impl Manifest {
    /// Reads and checks the manifest of a module.
    pub fn from_module(module: &[u8]) -> Result<Self, PluginError> {
        if module.len() > MAX_MODULE_SIZE {
            return Err(PluginError::limit("module larger than 32 MiB"));
        }
        let mut manifest = None;
        for payload in wasmparser::Parser::new(0).parse_all(module) {
            let payload = payload.map_err(|error| PluginError::invalid(error.to_string()))?;
            if let wasmparser::Payload::CustomSection(section) = payload
                && section.name() == SECTION
            {
                if manifest.is_some() {
                    return Err(PluginError::invalid("more than one manifest"));
                }
                manifest = Some(
                    serde_json::from_slice::<Self>(section.data())
                        .map_err(|error| PluginError::invalid(error.to_string()))?,
                );
            }
        }
        let manifest = manifest.ok_or_else(|| PluginError::invalid("no manifest"))?;
        manifest.check()?;
        Ok(manifest)
    }

    /// Reads and checks a manifest given as JSON, such as one a client
    /// published beside its module.
    pub fn from_json(json: &[u8]) -> Result<Self, PluginError> {
        let manifest = serde_json::from_slice::<Self>(json)
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        manifest.check()?;
        Ok(manifest)
    }

    /// Whether a user may grant `capability` to the plugin: it is declared,
    /// or it is a network origin and the plugin declares `network:user`.
    pub fn permits(&self, capability: &Capability) -> bool {
        self.capabilities.contains(capability)
            || matches!(capability, Capability::Network(_))
                && self.capabilities.contains(&Capability::UserNetwork)
    }

    fn check(&self) -> Result<(), PluginError> {
        let reverse_domain = self.id.split('.').count() >= 2
            && self.id.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            });
        if !reverse_domain {
            return Err(PluginError::invalid(
                "the identifier is not a reverse domain name",
            ));
        }
        let semver = self.version.split('.').count() == 3
            && self
                .version
                .split(['.', '-', '+'])
                .take(3)
                .all(|part| part.parse::<u64>().is_ok());
        if !semver {
            return Err(PluginError::invalid(
                "the version is not a semantic version",
            ));
        }
        if self
            .contributes
            .tasks
            .iter()
            .any(|task| task.interval_minutes == 0)
        {
            return Err(PluginError::invalid(
                "a task interval is shorter than a minute",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(capabilities: &str) -> Manifest {
        serde_json::from_str(&format!(
            r#"{{"id":"org.example.x","name":"X","version":"1.0.0","publisher":"Example","capabilities":{capabilities}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn user_chosen_origins_are_permitted_only_when_declared() {
        let fixed = manifest(r#"["network:https://api.example.com","credentials"]"#);
        assert!(fixed.permits(&Capability::Network("https://api.example.com".into())));
        assert!(!fixed.permits(&Capability::Network("https://git.example.com".into())));
        assert!(fixed.permits(&Capability::Credentials));
        assert!(!fixed.permits(&Capability::Notifications));

        let chosen = manifest(r#"["network:user"]"#);
        assert!(chosen.permits(&Capability::Network("https://git.example.com".into())));
        assert!(!chosen.permits(&Capability::Credentials));
        assert!(chosen.check().is_ok());
    }
}
