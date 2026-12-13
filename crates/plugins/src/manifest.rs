//! The manifest in a plugin module's `refmd-plugin` custom section, with
//! the templates, stylesheet, and message catalogs of its views in
//! `refmd-templates`, `refmd-style`, and `refmd-locales` (docs/plugins.md,
//! sections 1 and 4).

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
/// The custom section of the plugin's message catalogs, a JSON object keyed by
/// language tag (`{ "en": { ... }, "ja": { ... } }`).
pub const LOCALES_SECTION: &str = "refmd-locales";
/// Optional UTF-8 script source embedded for script-runtime plugins (e.g.,
/// JavaScript / TypeScript running inside `refmd-js-runtime`).
pub const SCRIPT_SECTION: &str = "refmd-script";
/// The most bytes of templates and stylesheet together.
pub const MAX_VIEW_SOURCES: usize = 4 * 1024 * 1024;
/// The most bytes of an embedded `refmd-script` source.
pub const MAX_SCRIPT_SIZE: usize = 4 * 1024 * 1024;
/// The version of views and contributions this client knows (section 4).
pub const FORMAT: u32 = 1;

/// Where a plugin may be installed and managed (docs/plugins.md, section 4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Personal settings only (applies across the user's workspaces; not shared
    /// with workspace members).
    Personal,
    /// Workspace settings only (configured per workspace for its members;
    /// never listed in personal plugins).
    Workspace,
    /// May be installed and managed independently in personal settings and/or
    /// in any workspace's settings.
    #[default]
    Both,
}

impl Scope {
    pub const fn allows_personal(self) -> bool {
        matches!(self, Self::Personal | Self::Both)
    }

    pub const fn allows_workspace(self) -> bool {
        matches!(self, Self::Workspace | Self::Both)
    }
}

/// A plugin's manifest.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Optional JSON Schema URI for editor validation and autocompletion.
    #[serde(rename = "$schema", default)]
    pub schema: Option<String>,
    pub id: String,
    pub name: serde_json::Value,
    pub version: String,
    pub publisher: String,
    #[serde(default)]
    pub description: serde_json::Value,
    /// The version of this specification's views and contributions the
    /// plugin is written for.
    pub format: u32,
    /// Which scopes this plugin may be installed into (`personal`, `workspace`,
    /// or `both`; defaults to `both` for compatibility).
    #[serde(default)]
    pub scope: Scope,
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
    /// Optional script source from `refmd-script` (for embedded script-engine
    /// runtimes such as TypeScript / JavaScript).
    #[serde(skip)]
    pub script: Option<String>,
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
        let (mut manifest, mut templates, mut style, mut locales, mut script) =
            (None, None, None, None, None);
        for payload in wasmparser::Parser::new(0).parse_all(module) {
            let payload = payload.map_err(|error| PluginError::invalid(error.to_string()))?;
            let wasmparser::Payload::CustomSection(section) = payload else {
                continue;
            };
            let slot = match section.name() {
                SECTION => &mut manifest,
                TEMPLATES_SECTION => &mut templates,
                STYLE_SECTION => &mut style,
                LOCALES_SECTION => &mut locales,
                SCRIPT_SECTION => &mut script,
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
        manifest.set_locales(locales)?;
        manifest.set_script(script)?;
        manifest.expand_localized_keys();
        manifest.check()?;
        Ok(manifest)
    }

    /// Sets the optional script source from `refmd-script`.
    pub fn set_script(&mut self, script: Option<&[u8]>) -> Result<(), PluginError> {
        let Some(script) = script else {
            return Ok(());
        };
        if script.len() > MAX_SCRIPT_SIZE {
            return Err(PluginError::limit("embedded script larger than 4 MiB"));
        }
        let text = String::from_utf8(script.to_vec())
            .map_err(|_| PluginError::invalid("the embedded script is not UTF-8"))?;
        self.script = Some(text);
        Ok(())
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

    /// Merges message catalogs from a `refmd-locales` custom section into
    /// `self.messages`.
    pub fn set_locales(&mut self, locales: Option<&[u8]>) -> Result<(), PluginError> {
        let Some(locales) = locales else {
            return Ok(());
        };
        if locales.len() > MAX_VIEW_SOURCES {
            return Err(PluginError::limit("locale catalogs larger than 4 MiB"));
        }
        let parsed: BTreeMap<String, BTreeMap<String, String>> = serde_json::from_slice(locales)
            .map_err(|error| {
                PluginError::invalid(format!(
                    "the locales are not a JSON object of language catalogs: {error}"
                ))
            })?;
        for (lang, texts) in parsed {
            self.messages.entry(lang).or_default().extend(texts);
        }
        Ok(())
    }

    /// Expands `"$<key>"` string references in user-facing manifest fields
    /// (`name`, `description`, and contribution `title` / `name` entries) into
    /// language-keyed JSON objects populated from `self.messages`.
    ///
    /// A `"$<key>"` whose `key` is not present in any language catalog is left
    /// untouched, keeping plain text and inline `{"en": ..., "ja": ...}` maps
    /// fully backwards-compatible.
    pub fn expand_localized_keys(&mut self) {
        if self.messages.is_empty() {
            return;
        }
        expand_value(&mut self.name, &self.messages);
        expand_value(&mut self.description, &self.messages);
        for item in &mut self.contributes.commands {
            expand_field(item, "title", &self.messages);
        }
        for item in &mut self.contributes.inline {
            expand_field(item, "title", &self.messages);
        }
        for item in &mut self.contributes.document_types {
            expand_field(item, "name", &self.messages);
        }
        if let Some(editor) = &mut self.contributes.editor
            && let Some(panes) = editor
                .get_mut("panes")
                .and_then(serde_json::Value::as_array_mut)
        {
            for pane in panes {
                expand_field(pane, "title", &self.messages);
            }
        }
        for item in &mut self.contributes.processing {
            expand_field(item, "title", &self.messages);
        }
        for item in &mut self.contributes.views {
            expand_field(item, "title", &self.messages);
        }
        for item in &mut self.contributes.previews {
            expand_field(item, "title", &self.messages);
        }
        for item in &mut self.contributes.status_bar {
            expand_field(item, "title", &self.messages);
        }
        for item in &mut self.contributes.headers {
            expand_field(item, "title", &self.messages);
        }
        for item in &mut self.contributes.viewers {
            expand_field(item, "title", &self.messages);
        }
    }

    /// Reads and checks a manifest given as JSON, such as one a client
    /// published beside its module.
    pub fn from_json(json: &[u8]) -> Result<Self, PluginError> {
        let mut manifest = serde_json::from_slice::<Self>(json)
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        manifest.expand_localized_keys();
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

fn expand_field(
    object: &mut serde_json::Value,
    field: &str,
    messages: &BTreeMap<String, BTreeMap<String, String>>,
) {
    if let Some(value) = object.get_mut(field) {
        expand_value(value, messages);
    }
}

fn expand_value(
    value: &mut serde_json::Value,
    messages: &BTreeMap<String, BTreeMap<String, String>>,
) {
    let Some(key) = value.as_str().and_then(|s| s.strip_prefix('$')) else {
        return;
    };
    if key.is_empty() {
        return;
    }
    let mut map = serde_json::Map::new();
    for (lang, texts) in messages {
        if let Some(text) = texts.get(key) {
            map.insert(lang.clone(), serde_json::Value::String(text.clone()));
        }
    }
    if !map.is_empty() {
        *value = serde_json::Value::Object(map);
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

    #[test]
    fn locales_section_merges_into_messages() {
        let with_inline = br#"{"id":"org.example.x","name":"X","version":"1.0.0","publisher":"Example","format":1,"messages":{"en":{"inline":"Keep"}}}"#;
        let manifest = Manifest::from_module(&module(&[
            (SECTION, with_inline),
            (
                LOCALES_SECTION,
                r#"{"en":{"add":"Add"},"ja":{"add":"追加"}}"#.as_bytes(),
            ),
        ]))
        .unwrap();
        assert_eq!(manifest.messages["en"]["inline"], "Keep");
        assert_eq!(manifest.messages["en"]["add"], "Add");
        assert_eq!(manifest.messages["ja"]["add"], "追加");

        assert!(
            Manifest::from_module(&module(&[(SECTION, MANIFEST), (LOCALES_SECTION, b"[]")]))
                .is_err()
        );
        assert!(
            Manifest::from_module(&module(&[
                (SECTION, MANIFEST),
                (LOCALES_SECTION, b"{}"),
                (LOCALES_SECTION, b"{}")
            ]))
            .is_err()
        );
    }

    #[test]
    fn dollar_keys_in_manifest_expand_from_locales() {
        let raw = br#"{
            "id": "org.example.localized",
            "name": "$manifest.name",
            "description": "$manifest.description",
            "version": "1.0.0",
            "publisher": "Example",
            "format": 1,
            "contributes": {
                "commands": [{ "id": "run", "title": "$command.run" }],
                "document_types": [{ "id": "doc", "name": "$type.doc" }],
                "views": [{ "id": "panel", "title": "$view.panel" }]
            }
        }"#;
        let locales = r#"{
            "en": {
                "manifest.name": "Board",
                "manifest.description": "A board.",
                "command.run": "Open board",
                "type.doc": "Board doc",
                "view.panel": "Board panel"
            },
            "ja": {
                "manifest.name": "ボード",
                "manifest.description": "ボードです。",
                "command.run": "ボードを開く",
                "type.doc": "ボード文書",
                "view.panel": "ボードパネル"
            }
        }"#
        .as_bytes();
        let manifest =
            Manifest::from_module(&module(&[(SECTION, raw), (LOCALES_SECTION, locales)])).unwrap();
        assert_eq!(manifest.name["en"], "Board");
        assert_eq!(manifest.name["ja"], "ボード");
        assert_eq!(manifest.description["ja"], "ボードです。");
        assert_eq!(
            manifest.contributes.commands[0]["title"]["ja"],
            "ボードを開く"
        );
        assert_eq!(
            manifest.contributes.document_types[0]["name"]["en"],
            "Board doc"
        );
        assert_eq!(manifest.contributes.views[0]["title"]["ja"], "ボードパネル");
    }

    #[test]
    fn schema_field_is_accepted() {
        let raw = br#"{
            "$schema": "https://refmd.io/schemas/plugin-manifest.v1.json",
            "id": "example.schema-ok",
            "name": "Schema OK",
            "version": "1.0.0",
            "publisher": "Example",
            "format": 1
        }"#;
        let manifest = Manifest::from_module(&module(&[(SECTION, raw)])).unwrap();
        assert_eq!(
            manifest.schema.as_deref(),
            Some("https://refmd.io/schemas/plugin-manifest.v1.json")
        );
        assert_eq!(manifest.scope, Scope::Both);
    }

    #[test]
    fn scope_field_parses_and_rejects_unknown_values() {
        for (raw_scope, expected) in [
            ("personal", Scope::Personal),
            ("workspace", Scope::Workspace),
            ("both", Scope::Both),
        ] {
            let raw = format!(
                r#"{{"id":"example.scoped","name":"Scoped","version":"1.0.0","publisher":"Example","format":1,"scope":"{raw_scope}"}}"#
            );
            let manifest = Manifest::from_json(raw.as_bytes()).unwrap();
            assert_eq!(manifest.scope, expected);
        }
        let invalid = br#"{"id":"example.bad","name":"Bad","version":"1.0.0","publisher":"Example","format":1,"scope":"global"}"#;
        assert!(Manifest::from_json(invalid).is_err());
    }
}
