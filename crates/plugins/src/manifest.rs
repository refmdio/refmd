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
}

/// The contributions a plugin declares (docs/plugins.md, section 5).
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
