//! The manifest in a plugin module's `refmd-plugin` custom section, with
//! the templates and stylesheet of its views in `refmd-templates` and
//! `refmd-style` (docs/plugins.md, sections 1 and 4).

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::PluginError;
use crate::capability::Capability;

/// The largest module.
pub const MAX_MODULE_SIZE: usize = 32 * 1024 * 1024;

/// The name of the custom section that holds the manifest.
pub const SECTION: &str = "refmd-plugin";
/// The custom section of the views' templates, a JSON object of names and
/// sources.
pub const TEMPLATES_SECTION: &str = "refmd-templates";
/// The custom section of the views' stylesheet.
pub const STYLE_SECTION: &str = "refmd-style";
/// The most bytes of templates and stylesheet together.
pub const MAX_VIEW_SOURCES: usize = 4 * 1024 * 1024;
/// The version of views and contributions this client knows (section 4).
pub const FORMAT: u32 = 1;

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
    /// The version of this specification's views and contributions the
    /// plugin is written for.
    pub format: u32,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    /// The plugin's texts by language tag, which its templates show.
    #[serde(default)]
    pub messages: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub contributes: Contributions,
    /// The templates of the plugin's views, from `refmd-templates`.
    #[serde(skip)]
    pub templates: BTreeMap<String, String>,
    /// The stylesheet of the plugin's views (docs/themes.md, section 10),
    /// from `refmd-style`, which themes override.
    #[serde(skip)]
    pub style: Option<String>,
}

/// The contributions a plugin declares (docs/plugins.md, section 6).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Contributions {
    #[serde(default)]
    pub commands: Vec<serde_json::Value>,
    #[serde(default)]
    pub renderers: Vec<Renderer>,
    /// Inline parts drawn inside Markdown text (section 6.4).
    #[serde(default)]
    pub inline: Vec<serde_json::Value>,
    #[serde(default)]
    pub document_types: Vec<serde_json::Value>,
    #[serde(default)]
    pub editor: Option<serde_json::Value>,
    /// Completion providers in the editors (section 6.6).
    #[serde(default)]
    pub completion: Vec<serde_json::Value>,
    #[serde(default)]
    pub processing: Vec<serde_json::Value>,
    #[serde(default)]
    pub tasks: Vec<Task>,
    /// Views of the plugin's own, not of a document, shown in a tab or a
    /// sidebar (section 6.10).
    #[serde(default)]
    pub views: Vec<serde_json::Value>,
    /// Previews that replace Markdown rendering for matching documents (6.12).
    #[serde(default)]
    pub previews: Vec<serde_json::Value>,
    /// Status bar items (section 6.13).
    #[serde(default)]
    pub status_bar: Vec<serde_json::Value>,
    /// Views above matching Markdown documents (section 6.14).
    #[serde(default)]
    pub headers: Vec<serde_json::Value>,
    /// File tree and tab decorations and folder clicks (section 6.15).
    #[serde(default)]
    pub file_tree: Option<serde_json::Value>,
    /// Whether the plugin has a settings view (section 6.16).
    #[serde(default)]
    pub settings: bool,
    /// The events the client sends the plugin (section 6.17).
    #[serde(default)]
    pub events: Vec<String>,
    /// Viewers of attached files by media type (section 6.19).
    #[serde(default)]
    pub viewers: Vec<serde_json::Value>,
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
        let (mut manifest, mut templates, mut style) = (None, None, None);
        for payload in wasmparser::Parser::new(0).parse_all(module) {
            let payload = payload.map_err(|error| PluginError::invalid(error.to_string()))?;
            let wasmparser::Payload::CustomSection(section) = payload else {
                continue;
            };
            let slot = match section.name() {
                SECTION => &mut manifest,
                TEMPLATES_SECTION => &mut templates,
                STYLE_SECTION => &mut style,
                _ => continue,
            };
            if slot.replace(section.data()).is_some() {
                return Err(PluginError::invalid(format!(
                    "more than one {} section",
                    section.name()
                )));
            }
        }
        let manifest = manifest.ok_or_else(|| PluginError::invalid("no manifest"))?;
        let mut manifest = serde_json::from_slice::<Self>(manifest)
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        manifest.set_views(templates, style)?;
        manifest.check()?;
        Ok(manifest)
    }

    /// Sets the templates and stylesheet of the plugin's views from the
    /// contents of their sections.
    pub fn set_views(
        &mut self,
        templates: Option<&[u8]>,
        style: Option<&[u8]>,
    ) -> Result<(), PluginError> {
        let size = templates.map_or(0, <[u8]>::len) + style.map_or(0, <[u8]>::len);
        if size > MAX_VIEW_SOURCES {
            return Err(PluginError::limit(
                "templates and stylesheet larger than 4 MiB",
            ));
        }
        if let Some(templates) = templates {
            self.templates = serde_json::from_slice(templates).map_err(|error| {
                PluginError::invalid(format!(
                    "the templates are not a JSON object of texts: {error}"
                ))
            })?;
        }
        if let Some(style) = style {
            self.style = Some(
                String::from_utf8(style.to_vec())
                    .map_err(|_| PluginError::invalid("the stylesheet is not UTF-8"))?,
            );
        }
        Ok(())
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
        if self.format != FORMAT {
            return Err(PluginError::invalid(format!(
                "the plugin is written for format {}, and this client knows format {FORMAT}",
                self.format
            )));
        }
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
            r#"{{"id":"org.example.x","name":"X","version":"1.0.0","publisher":"Example","format":1,"capabilities":{capabilities}}}"#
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

    /// A module with custom sections, as a plugin's build makes one.
    fn module(sections: &[(&str, &[u8])]) -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        for (name, data) in sections {
            let mut contents = vec![name.len() as u8];
            contents.extend_from_slice(name.as_bytes());
            contents.extend_from_slice(data);
            module.push(0);
            let mut size = contents.len();
            loop {
                let byte = (size & 0x7f) as u8;
                size >>= 7;
                module.push(if size == 0 { byte } else { byte | 0x80 });
                if size == 0 {
                    break;
                }
            }
            module.extend(contents);
        }
        module
    }

    const MANIFEST: &[u8] =
        br#"{"id":"org.example.x","name":"X","version":"1.0.0","publisher":"Example","format":1}"#;

    #[test]
    fn templates_and_stylesheet_come_from_their_sections() {
        let manifest = Manifest::from_module(&module(&[
            (SECTION, MANIFEST),
            (
                TEMPLATES_SECTION,
                br#"{"timeline":"<ul id=\"entries\"></ul>"}"#,
            ),
            (STYLE_SECTION, b".entry { padding: 12px }"),
        ]))
        .unwrap();
        assert_eq!(manifest.templates["timeline"], r#"<ul id="entries"></ul>"#);
        assert_eq!(manifest.style.as_deref(), Some(".entry { padding: 12px }"));

        // Each section once; templates are texts; the format is known.
        assert!(
            Manifest::from_module(&module(&[
                (SECTION, MANIFEST),
                (STYLE_SECTION, b"a"),
                (STYLE_SECTION, b"b")
            ]))
            .is_err()
        );
        assert!(
            Manifest::from_module(&module(&[(SECTION, MANIFEST), (TEMPLATES_SECTION, b"[]")]))
                .is_err()
        );
        let future = br#"{"id":"org.example.x","name":"X","version":"1.0.0","publisher":"Example","format":2}"#;
        assert!(Manifest::from_module(&module(&[(SECTION, future)])).is_err());
        let unformatted =
            br#"{"id":"org.example.x","name":"X","version":"1.0.0","publisher":"Example"}"#;
        assert!(Manifest::from_module(&module(&[(SECTION, unformatted)])).is_err());
    }
}
