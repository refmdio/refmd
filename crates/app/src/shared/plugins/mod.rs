//! What both clients do with plugins (docs/plugins.md), apart from running
//! them: the contributions plugins declare, their views, documents of their
//! types, panes and decorations beside and over the editor, and the
//! processing of documents. Each client runs plugins its own way, the desktop
//! in Wasmtime and the web client in the browser, behind [`PluginHost`].

pub mod choice;
pub mod chrome;
pub mod client;
pub mod decorations;
pub mod editor_ext;
pub mod icon;
pub mod manager;
pub mod markup;
pub mod panel;
pub mod processing;
pub mod template;
pub mod ui;
pub mod view;
pub mod views;

use std::rc::Rc;

use futures::future::LocalBoxFuture;
use gpui_kit::App;
use refmd_plugins::PluginError;
use refmd_plugins::manifest::Manifest;
use serde_json::Value;

use super::model::ItemId;

/// The reply to a request to a plugin.
pub type PluginReply = LocalBoxFuture<'static, Result<Value, PluginError>>;

/// Context-token prefix marking a passive lifecycle event document
/// (`document.opened`, `document.saved`, `document.created`) as eligible for
/// `data.get` / `data.set` without granting implicit plaintext `document.get`
/// reads when `documents:read` is absent. Must match
/// `refmd_engine::plugin_host::DATA_ONLY`.
pub(crate) const DATA_ONLY: &str = "data:";

/// An installed plugin.
#[derive(Clone, Debug)]
pub struct PluginInfo {
    pub id: String,
    pub manifest: Manifest,
    pub enabled: bool,
    /// Whether this plugin is enabled in the user's personal scope.
    pub personal_enabled: bool,
    /// Whether this plugin is enabled via the active workspace's shared scope.
    pub workspace_scoped: bool,
    /// The capabilities effectively granted to this plugin in the active context.
    pub grants: refmd_plugins::capability::Grants,
}

impl PluginInfo {
    pub fn name(&self) -> String {
        localized(&self.manifest.name)
    }

    /// Capabilities declared by the manifest (excluding `network:user`, which
    /// requires a user-supplied server origin) that are not yet granted in the
    /// active context.
    pub fn missing_capabilities(&self) -> Vec<refmd_plugins::capability::Capability> {
        self.manifest
            .capabilities
            .iter()
            .filter(|cap| {
                !matches!(cap, refmd_plugins::capability::Capability::UserNetwork)
                    && !self.grants.allows(cap)
            })
            .cloned()
            .collect()
    }

    /// Whether the manifest declares `network:user` and no server origin has
    /// been allowed yet in the active context.
    pub fn needs_user_network(&self) -> bool {
        self.manifest
            .capabilities
            .iter()
            .any(|cap| matches!(cap, refmd_plugins::capability::Capability::UserNetwork))
            && !self
                .grants
                .0
                .iter()
                .any(|cap| matches!(cap, refmd_plugins::capability::Capability::Network(_)))
    }

    /// Network origins that could receive document plaintext (N13) if `added`
    /// capabilities are granted on top of current grants.
    pub fn exposed_origins_after(
        &self,
        added: &[refmd_plugins::capability::Capability],
    ) -> Vec<String> {
        let mut combined = self.grants.clone();
        for cap in added {
            combined.0.insert(cap.clone());
        }
        if !combined.allows(&refmd_plugins::capability::Capability::ReadDocuments) {
            return Vec::new();
        }
        combined
            .0
            .iter()
            .filter_map(|cap| match cap {
                refmd_plugins::capability::Capability::Network(origin) => Some(origin.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Text a plugin inserted in a document given to it: the plugin, the
/// document as plugins name it, and where the inserted text ends, in UTF-8
/// bytes of the new text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Insertion {
    pub plugin: String,
    pub document: String,
    pub end: usize,
}

/// Where a plugin opens something (section 2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The focused tab.
    Tab,
    NewTab,
    /// A pane to the right of the focused one.
    Right,
    /// The right sidebar, for a view.
    Sidebar,
    /// The left sidebar, for a view.
    Left,
    /// Over the whole window, dismissed with Escape (section 6.18).
    Fullscreen,
}

/// What a plugin opened in answer to the user (`workspace.open`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opening {
    Document {
        document: String,
        place: Place,
        position: Option<Position>,
    },
    View {
        view: String,
        place: Place,
    },
}

/// Where in a document a plugin opens it, and what it selects there, as
/// UTF-8 byte offsets (section 2.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub at: At,
    pub select: Option<(usize, usize)>,
}

/// A place in a document's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum At {
    Heading(String),
    /// A line, from 0.
    Line(usize),
    Offset(usize),
}

impl Position {
    fn from_json(value: &Value) -> Option<Self> {
        let at = if let Some(heading) = value["heading"].as_str() {
            At::Heading(heading.to_owned())
        } else if let Some(line) = value["line"].as_u64() {
            At::Line(line as usize)
        } else {
            At::Offset(value["offset"].as_u64()? as usize)
        };
        let select = value.get("select").and_then(|select| {
            Some((
                select["start"].as_u64()? as usize,
                select["end"].as_u64()? as usize,
            ))
        });
        Some(Self { at, select })
    }

    /// The byte offset in `text` it names, at a character boundary.
    pub fn offset_in(&self, text: &str) -> usize {
        let offset = match &self.at {
            At::Offset(offset) => *offset,
            At::Line(line) => text.split_inclusive('\n').take(*line).map(str::len).sum(),
            At::Heading(heading) => refmd_markdown::outline::headings(text)
                .into_iter()
                .find(|found| found.text.eq_ignore_ascii_case(heading.trim()))
                .map_or(0, |found| found.offset),
        };
        let mut offset = offset.min(text.len());
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }
}

/// An opening, and the plugin that asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub plugin: String,
    pub opening: Opening,
}

impl Opening {
    /// As the engine gives it: `{"document" or "view", "place"}`.
    pub fn from_json(value: &Value) -> Option<Self> {
        let place = match value["place"].as_str()? {
            "tab" => Place::Tab,
            "new_tab" => Place::NewTab,
            "right" => Place::Right,
            "sidebar" => Place::Sidebar,
            "left" => Place::Left,
            "fullscreen" => Place::Fullscreen,
            _ => return None,
        };
        match (value["document"].as_str(), value["view"].as_str()) {
            (Some(document), None) => Some(Self::Document {
                document: document.to_owned(),
                place,
                position: Position::from_json(&value["position"]),
            }),
            (None, Some(view)) => Some(Self::View {
                view: view.to_owned(),
                place,
            }),
            _ => None,
        }
    }
}

/// What a client provides to run plugins.
pub trait PluginHost {
    /// The installed plugins, turned on or not.
    fn installed(&self) -> Vec<PluginInfo>;

    /// Whether persisted device plugin records and grants have finished
    /// loading. Asynchronous hosts (such as the web client) return `false`
    /// until restored so startup UI does not flash false permission prompts.
    fn is_loaded(&self) -> bool {
        true
    }

    /// Sends a request to a plugin that is turned on, giving it the
    /// documents it may use for this request.
    fn request(
        &self,
        plugin: &str,
        method: &str,
        params: Value,
        documents: Vec<String>,
        cx: &App,
    ) -> PluginReply;

    /// Whether plugins changed documents or data since the last call, which
    /// must be sent.
    fn take_wrote(&self) -> bool;

    /// The text plugins inserted in documents given to them since the last
    /// call (section 6.5).
    fn take_insertions(&self) -> Vec<Insertion> {
        Vec::new()
    }

    /// What plugins opened in answer to the user since the last call.
    fn take_openings(&self) -> Vec<Opened> {
        Vec::new()
    }

    /// What the interface shares with plugins' host functions, for a
    /// client that provides them (`client.rs`).
    fn client_calls(&self) -> Option<client::ClientCalls> {
        None
    }

    /// Keeps settings a running plugin set itself (`settings.set`),
    /// without restarting it.
    fn save_settings(&self, _plugin: &str, _value: Value) {}

    /// Updates the active workspace, its plugin enablement map
    /// (`plugin_id -> enabled`, taking precedence over personal settings for
    /// any listed plugin), and whether the current member holds
    /// `Permission::PersonalPlugins` in that workspace.
    fn set_active_workspace(
        &self,
        _workspace: Option<String>,
        _plugins: std::collections::BTreeMap<String, bool>,
        _allows_personal_plugins: bool,
    ) {
    }

    /// Grants `capabilities` to `plugin` in `workspace` (or personal scope when
    /// `workspace` is `None`), restarting the plugin so the new grants apply.
    fn grant_capabilities(
        &self,
        _plugin: &str,
        _workspace: Option<&str>,
        _capabilities: &[refmd_plugins::capability::Capability],
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Reserved workspace plugin-data key storing [`WorkspacePlugins`] as JSON.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub const WORKSPACE_PLUGINS_KEY: &str = "org.refmd.workspace.plugins";

/// Synced account UI setting key storing [`PersonalPlugins`] as JSON.
pub const PERSONAL_PLUGINS_SETTING: &str = "personal_plugins";

/// Preinstalled plugins shipped with the client:
/// `(wasm_module_name, plugin_id, personal_default_enabled, workspace_default_enabled)`.
///
/// Preinstalled plugins have zero runtime, security, or UI privileges over
/// user-installed plugins — this table only controls what ships preinstalled
/// and its initial scope enablement.
pub const PREINSTALLED_PLUGINS: &[(&str, &str, bool, Option<bool>)] = &[
    ("refmd_plugin_mermaid", "org.refmd.mermaid", true, None),
    ("refmd_plugin_math", "org.refmd.math", true, None),
    ("refmd_plugin_pdf", "org.refmd.pdf", true, None),
    ("refmd_plugin_converter", "org.refmd.converter", true, None),
    (
        "refmd_plugin_journal",
        "org.refmd.journal",
        false,
        Some(true),
    ),
    ("refmd_plugin_slides", "org.refmd.slides", false, Some(true)),
    ("refmd_plugin_bases", "org.refmd.bases", false, Some(true)),
    ("refmd_plugin_canvas", "org.refmd.canvas", false, Some(true)),
];

/// Preinstalled plugins that belong to the personal (device) scope by default
/// because they provide pure rendering/viewing without workspace-specific UI.
pub fn is_personal_default_official(id: &str) -> bool {
    PREINSTALLED_PLUGINS
        .iter()
        .any(|(_, plugin_id, personal, _)| *plugin_id == id && *personal)
}

/// Preinstalled plugins that belong to the workspace scope by default because
/// they contribute shared workspace document types and views.
pub fn is_workspace_default_official(id: &str) -> bool {
    PREINSTALLED_PLUGINS
        .iter()
        .any(|(_, plugin_id, _, workspace)| *plugin_id == id && workspace.is_some())
}

/// Distribution metadata for a third-party plugin shared in a workspace so
/// members who do not have it installed can install and verify it by SHA-384
/// hash.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SharedPluginSource {
    /// Display name (fallback shown before the member installs the module).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// HTTPS URL where the `.wasm` module can be downloaded (empty if
    /// installed from a local file without an address).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// SHA-384 hash of the `.wasm` module in hexadecimal.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hash: String,
}

/// Workspace-scoped shared plugin configuration, synchronized end-to-end
/// encrypted across all workspace members.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspacePlugins {
    /// Plugins assigned to this workspace's shared scope (`plugin_id -> enabled`).
    #[serde(default)]
    pub plugins: std::collections::BTreeMap<String, bool>,
    /// Distribution metadata (`url` + SHA-384 `hash`) for third-party shared
    /// plugins so other workspace members can install them with verification.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub sources: std::collections::BTreeMap<String, SharedPluginSource>,
}

impl Default for WorkspacePlugins {
    fn default() -> Self {
        let mut plugins = std::collections::BTreeMap::new();
        for &(_, id, _, workspace_default) in PREINSTALLED_PLUGINS {
            if let Some(enabled) = workspace_default {
                plugins.insert(id.to_owned(), enabled);
            }
        }
        Self {
            plugins,
            sources: std::collections::BTreeMap::new(),
        }
    }
}

impl WorkspacePlugins {
    /// Parses stored JSON, falling back to [`WorkspacePlugins::default`] when
    /// absent or invalid.
    pub fn from_json(text: Option<&str>) -> Self {
        text.and_then(|raw| serde_json::from_str::<Self>(raw).ok())
            .unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        self.plugins.get(id).copied().unwrap_or(false)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.plugins.contains_key(id)
    }

    pub fn set_enabled(&mut self, id: impl Into<String>, enabled: bool) {
        self.plugins.insert(id.into(), enabled);
    }

    pub fn set_source(&mut self, id: impl Into<String>, source: SharedPluginSource) {
        self.sources.insert(id.into(), source);
    }

    pub fn source(&self, id: &str) -> Option<&SharedPluginSource> {
        self.sources.get(id)
    }

    pub fn remove(&mut self, id: &str) {
        self.plugins.remove(id);
        self.sources.remove(id);
    }
}

/// Account-scoped personal plugin catalog, synchronized end-to-end encrypted
/// across the account's full devices via [`PERSONAL_PLUGINS_SETTING`].
///
/// This stores *which* plugins are registered in the user's personal scope and
/// where third-party modules can be downloaded with SHA-384 verification.
/// Per-device ON/OFF state, installed `.wasm` binaries, capability grants, and
/// plugin settings remain strictly device-local in [`manager::Record`].
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PersonalPlugins {
    /// Plugins registered in personal scope (`plugin_id -> true`).
    #[serde(default)]
    pub plugins: std::collections::BTreeMap<String, bool>,
    /// Distribution metadata (`url` + SHA-384 `hash`) for third-party personal
    /// plugins so other devices can install them with verification.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub sources: std::collections::BTreeMap<String, SharedPluginSource>,
}

impl Default for PersonalPlugins {
    fn default() -> Self {
        let mut plugins = std::collections::BTreeMap::new();
        for &(_, id, personal_default, _) in PREINSTALLED_PLUGINS {
            if personal_default {
                plugins.insert(id.to_owned(), true);
            }
        }
        Self {
            plugins,
            sources: std::collections::BTreeMap::new(),
        }
    }
}

impl PersonalPlugins {
    pub fn from_json(text: Option<&str>) -> Option<Self> {
        text.and_then(|raw| serde_json::from_str::<Self>(raw).ok())
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn contains(&self, id: &str) -> bool {
        self.plugins.get(id).copied().unwrap_or(false)
    }

    pub fn add(&mut self, id: impl Into<String>, source: Option<SharedPluginSource>) {
        let id = id.into();
        self.plugins.insert(id.clone(), true);
        if let Some(source) = source {
            self.sources.insert(id, source);
        }
    }

    pub fn source(&self, id: &str) -> Option<&SharedPluginSource> {
        self.sources.get(id)
    }

    pub fn remove(&mut self, id: &str) {
        self.plugins.remove(id);
        self.sources.remove(id);
    }
}

/// The plugins that are turned on.
pub fn enabled(host: &dyn PluginHost) -> Vec<PluginInfo> {
    host.installed()
        .into_iter()
        .filter(|plugin| plugin.enabled)
        .collect()
}

/// The identifier of a document or folder for plugins.
pub fn document_id(workspace: ItemId, resource: ItemId) -> String {
    format!("{}.{}", workspace.encode(), resource.encode())
}

/// The workspace and document a plugin's document identifier names.
pub fn parse_document_id(text: &str) -> Option<(ItemId, ItemId)> {
    let (workspace, resource) = text.split_once('.')?;
    Some((ItemId::decode(workspace)?, ItemId::decode(resource)?))
}

/// A color as `#rrggbb`.
fn hex(color: gpui_kit::Hsla) -> String {
    let rgb = color.to_rgb();
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        channel(rgb.r),
        channel(rgb.g),
        channel(rgb.b)
    )
}

/// The theme in use as plugins receive it in `view.open`, `view.event`,
/// `view.theme`, and `render` (docs/plugins.md, section 5.12): its mode, key
/// colors, and fonts, so that their drawings follow it.
pub fn view_theme(cx: &gpui_kit::App) -> Value {
    use gpui_kit::component::ActiveTheme as _;
    let theme = cx.theme();
    serde_json::json!({
        "mode": if theme.mode.is_dark() { "dark" } else { "light" },
        "colors": {
            "background": hex(theme.background),
            "foreground": hex(theme.foreground),
            "muted": hex(theme.muted_foreground),
            "accent": hex(theme.primary),
            "border": hex(theme.border),
            "success": hex(theme.success),
            "warning": hex(theme.warning),
            "danger": hex(theme.danger),
        },
        "fonts": {
            "text": theme.font_family.to_string(),
            "mono": theme.mono_font_family.to_string(),
        },
    })
}

/// Whether a theme description, as [`view_theme`] gives it, is dark.
#[cfg(test)]
pub fn theme_is_dark(theme: &Value) -> bool {
    theme["mode"] == "dark"
}

/// Text shown to users, given as a string or keyed by language tag.
pub fn localized(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(texts) => {
            let tag = crate::i18n::current().tag();
            let base = tag.split(['-', '_']).next().unwrap_or(tag);
            texts
                .get(tag)
                .or_else(|| texts.get(base))
                .or_else(|| texts.get("en"))
                .or_else(|| texts.values().next())
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        }
        _ => String::new(),
    }
}

/// An identifier a plugin gives one of its contributions: not empty, and
/// without `/`, which separates the plugin's identifier from it in a
/// document's type.
fn contribution_id(value: &Value) -> Option<String> {
    let id = value.as_str()?;
    (!id.is_empty() && !id.contains('/') && id.len() <= 128).then(|| id.to_owned())
}

/// A command a plugin contributes (section 6.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCommand {
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub icon: icon::PluginIcon,
    /// Whether it has a button in the ribbon.
    pub ribbon: bool,
    /// The menus it is in: `file`, `folder`, `document`, and `editor`.
    pub menus: Vec<String>,
}

impl PluginCommand {
    pub fn in_menu(&self, menu: &str) -> bool {
        self.menus.iter().any(|own| own == menu)
    }
}

/// The commands of the plugins that are turned on.
pub fn commands(plugins: &[PluginInfo]) -> Vec<PluginCommand> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .commands
                .iter()
                .filter_map(|command| {
                    Some(PluginCommand {
                        plugin: plugin.id.clone(),
                        id: contribution_id(&command["id"])?,
                        title: localized(&command["title"]),
                        icon: icon::PluginIcon::parse(&command["icon"]),
                        ribbon: command["ribbon"].as_bool().unwrap_or(false),
                        menus: command["menus"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .filter(|menu| {
                                matches!(
                                    *menu,
                                    "file"
                                        | "folder"
                                        | "document"
                                        | "editor"
                                        | "selection"
                                        | "toolbar"
                                        | "pane"
                                        | "tab"
                                        | "tag"
                                        | "link"
                                        | "attachment"
                                )
                            })
                            .map(str::to_owned)
                            .collect(),
                    })
                })
        })
        .collect()
}

/// A type of document a plugin defines (section 6.11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentType {
    pub plugin: String,
    pub id: String,
    pub name: String,
    pub extension: Option<String>,
    /// The icon of New followed by the type's name in the file tree's and
    /// the empty tab's offers.
    pub icon: icon::PluginIcon,
}

impl DocumentType {
    /// The type recorded in the document's encrypted metadata.
    pub fn kind(&self) -> String {
        kind(&self.plugin, &self.id)
    }
}

/// The type of a document of a plugin-defined type: the plugin's identifier
/// and the type's, joined by `/`.
pub fn kind(plugin: &str, id: &str) -> String {
    format!("{plugin}/{id}")
}

/// The plugin and type a document's type names, if a plugin defines it.
pub fn parse_kind(kind: &str) -> Option<(&str, &str)> {
    let (plugin, id) = kind.split_once('/')?;
    (!plugin.is_empty() && !id.is_empty() && !id.contains('/')).then_some((plugin, id))
}

/// The document types of the plugins that are turned on.
pub fn document_types(plugins: &[PluginInfo]) -> Vec<DocumentType> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .document_types
                .iter()
                .filter_map(|kind| {
                    Some(DocumentType {
                        plugin: plugin.id.clone(),
                        id: contribution_id(&kind["id"])?,
                        name: localized(&kind["name"]),
                        extension: kind["extension"].as_str().map(str::to_owned),
                        icon: icon::PluginIcon::parse(&kind["icon"]),
                    })
                })
        })
        .collect()
}

/// A pane a plugin shows beside the editor (section 6.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorPane {
    pub plugin: String,
    pub id: String,
    pub title: String,
}

/// The editor panes of the plugins that are turned on.
pub fn panes(plugins: &[PluginInfo]) -> Vec<EditorPane> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .editor
                .as_ref()
                .and_then(|editor| editor["panes"].as_array().cloned())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|pane| {
                    Some(EditorPane {
                        plugin: plugin.id.clone(),
                        id: contribution_id(&pane["id"])?,
                        title: localized(&pane["title"]),
                    })
                })
        })
        .collect()
}

/// A view of a plugin's own, not of a document (section 6.10): shown in a
/// tab, or in the right or left sidebar with a button in its header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnView {
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub icon: icon::PluginIcon,
    pub sidebar: bool,
    pub left: bool,
}

/// The views of the plugins that are turned on.
pub fn own_views(plugins: &[PluginInfo]) -> Vec<OwnView> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin.manifest.contributes.views.iter().filter_map(|view| {
                Some(OwnView {
                    plugin: plugin.id.clone(),
                    id: contribution_id(&view["id"])?,
                    title: localized(&view["title"]),
                    icon: icon::PluginIcon::parse(&view["icon"]),
                    sidebar: view["place"] == "sidebar",
                    left: view["place"] == "left",
                })
            })
        })
        .collect()
}

/// Whether a plugin's manifest declares an editor extension, such as
/// `decorations` or `insertions`.
fn declares(plugin: &PluginInfo, extension: &str) -> bool {
    plugin
        .manifest
        .contributes
        .editor
        .as_ref()
        .is_some_and(|editor| editor[extension] == Value::Bool(true))
}

/// The plugins that are turned on and decorate the editor's text.
pub fn decorators(plugins: &[PluginInfo]) -> Vec<String> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled && declares(plugin, "decorations"))
        .map(|plugin| plugin.id.clone())
        .collect()
}

/// Whether a plugin that is turned on inserts text at the caret.
pub fn inserts(plugins: &[PluginInfo], plugin: &str) -> bool {
    plugins
        .iter()
        .any(|info| info.id == plugin && info.enabled && declares(info, "insertions"))
}

/// What a document processor does (section 6.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessorKind {
    /// Turns a document's text into a new text.
    Convert,
    /// Turns files with these extensions into Markdown documents.
    Import { extensions: Vec<String> },
    /// Turns a document into a file with this extension.
    Export { extension: String },
}

/// A conversion, import format, or export format a plugin contributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Processor {
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub kind: ProcessorKind,
}

/// A file extension as a processor gives it: letters and digits, without
/// the dot.
fn extension(value: &Value) -> Option<String> {
    let extension = value.as_str()?.trim_start_matches('.').to_ascii_lowercase();
    (!extension.is_empty()
        && extension.len() <= 16
        && extension.chars().all(|c| c.is_ascii_alphanumeric()))
    .then_some(extension)
}

/// The processors of the plugins that are turned on.
pub fn processors(plugins: &[PluginInfo]) -> Vec<Processor> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .processing
                .iter()
                .filter_map(|processor| {
                    let kind = match processor["kind"].as_str().unwrap_or("convert") {
                        "convert" => ProcessorKind::Convert,
                        "import" => ProcessorKind::Import {
                            extensions: processor["extensions"]
                                .as_array()?
                                .iter()
                                .filter_map(extension)
                                .collect(),
                        },
                        "export" => ProcessorKind::Export {
                            extension: extension(&processor["extension"])?,
                        },
                        _ => return None,
                    };
                    if matches!(&kind, ProcessorKind::Import { extensions } if extensions.is_empty())
                    {
                        return None;
                    }
                    let title = localized(&processor["title"]);
                    let title = match (&kind, title.is_empty()) {
                        (_, false) => title,
                        (ProcessorKind::Import { extensions }, true) => crate::i18n::tr_with(
                            "plugins.import_format",
                            &[("format", &extensions.join(", ").to_uppercase())],
                        )
                        .to_string(),
                        (ProcessorKind::Export { extension }, true) => crate::i18n::tr_with(
                            "plugins.export_format",
                            &[("format", &extension.to_uppercase())],
                        )
                        .to_string(),
                        (ProcessorKind::Convert, true) => processor["id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    };
                    Some(Processor {
                        plugin: plugin.id.clone(),
                        id: contribution_id(&processor["id"])?,
                        title,
                        kind,
                    })
                })
        })
        .collect()
}

/// Matches a Markdown document by its front matter or tags (sections 6.12
/// and 6.14).
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentMatch {
    /// Front-matter keys and expected values; `"*"` matches any value.
    pub front_matter: Vec<(String, Value)>,
    /// A tag the document must carry.
    pub tag: Option<String>,
}

impl DocumentMatch {
    pub fn parse(value: &Value) -> Option<Self> {
        let map = value.as_object()?;
        let front_matter = map
            .get("front_matter")
            .and_then(Value::as_object)
            .map(|fields| {
                fields
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let tag = map
            .get("tag")
            .and_then(Value::as_str)
            .map(|tag| tag.trim_start_matches('#').to_ascii_lowercase())
            .filter(|tag| !tag.is_empty());
        Some(Self { front_matter, tag })
    }

    /// Whether a document with `text` and `tags` matches.
    pub fn matches(&self, text: &str, tags: &[String]) -> bool {
        let properties = refmd_markdown::front_matter::of(text);
        if let Some(wanted) = &self.tag {
            let in_tags = tags
                .iter()
                .any(|tag| tag.trim_start_matches('#').eq_ignore_ascii_case(wanted));
            let in_front_matter = properties.as_ref().is_some_and(|props| {
                props.iter().any(|prop| {
                    prop.key.eq_ignore_ascii_case("tags")
                        && match &prop.value {
                            refmd_markdown::front_matter::Value::List(list) => {
                                list.iter().any(|tag| {
                                    tag.trim_start_matches('#').eq_ignore_ascii_case(wanted)
                                })
                            }
                            refmd_markdown::front_matter::Value::Text(tag) => {
                                tag.trim_start_matches('#').eq_ignore_ascii_case(wanted)
                            }
                            _ => false,
                        }
                })
            });
            if !in_tags && !in_front_matter {
                return false;
            }
        }
        if self.front_matter.is_empty() {
            return true;
        }
        let Some(properties) = properties else {
            return false;
        };
        for (key, expected) in &self.front_matter {
            let Some(property) = properties.iter().find(|property| property.key == *key) else {
                return false;
            };
            if expected.as_str() == Some("*") {
                continue;
            }
            if !front_matter_equals(&property.value, expected) {
                return false;
            }
        }
        true
    }
}

fn front_matter_equals(actual: &refmd_markdown::front_matter::Value, expected: &Value) -> bool {
    use refmd_markdown::front_matter::Value as Fm;
    match (actual, expected) {
        (Fm::Flag(a), Value::Bool(b)) => a == b,
        (Fm::Text(a), Value::String(b)) => a == b,
        (Fm::Text(a), Value::Number(b)) => a == &b.to_string(),
        (Fm::List(items), Value::String(b)) => items.iter().any(|item| item == b),
        (Fm::List(items), Value::Array(expected)) => {
            items.len() == expected.len()
                && items
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| b.as_str() == Some(a.as_str()))
        }
        (Fm::Empty, Value::Null) => true,
        _ => false,
    }
}

/// A status bar item a plugin contributes (section 6.13).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusBarItem {
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub follows_selection: bool,
}

/// The status bar items of the plugins that are turned on.
pub fn status_bar_items(plugins: &[PluginInfo]) -> Vec<StatusBarItem> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .status_bar
                .iter()
                .filter_map(|item| {
                    Some(StatusBarItem {
                        plugin: plugin.id.clone(),
                        id: contribution_id(&item["id"])?,
                        title: localized(&item["title"]),
                        follows_selection: item["follows"].as_str() == Some("selection"),
                    })
                })
        })
        .collect()
}

/// A document header view a plugin contributes (section 6.14).
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentHeader {
    pub plugin: String,
    pub id: String,
    pub when: Option<DocumentMatch>,
}

/// The document headers of the plugins that are turned on.
pub fn document_headers(plugins: &[PluginInfo]) -> Vec<DocumentHeader> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .headers
                .iter()
                .filter_map(|header| {
                    Some(DocumentHeader {
                        plugin: plugin.id.clone(),
                        id: contribution_id(&header["id"])?,
                        when: DocumentMatch::parse(&header["when"]),
                    })
                })
        })
        .collect()
}

/// The plugins that are turned on and decorate the file tree and tabs
/// (section 6.15).
pub fn tree_decorators(plugins: &[PluginInfo]) -> Vec<String> {
    plugins
        .iter()
        .filter(|plugin| {
            plugin.enabled
                && plugin
                    .manifest
                    .contributes
                    .file_tree
                    .as_ref()
                    .is_some_and(|tree| tree["decorations"] == Value::Bool(true))
        })
        .map(|plugin| plugin.id.clone())
        .collect()
}

/// The plugins that are turned on and listen to folder clicks (section 6.15).
pub fn folder_listeners(plugins: &[PluginInfo]) -> Vec<String> {
    plugins
        .iter()
        .filter(|plugin| {
            plugin.enabled
                && plugin
                    .manifest
                    .contributes
                    .file_tree
                    .as_ref()
                    .is_some_and(|tree| tree["folders"] == Value::Bool(true))
        })
        .map(|plugin| plugin.id.clone())
        .collect()
}

/// Whether an installed plugin contributes a settings view (section 6.16).
pub fn has_settings(plugin: &PluginInfo) -> bool {
    plugin.enabled && plugin.manifest.contributes.settings
}

/// An inline part a plugin contributes (section 6.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlinePart {
    pub plugin: String,
    pub id: String,
    pub pattern: String,
}

/// The inline parts of the plugins that are turned on.
pub fn inline_parts(plugins: &[PluginInfo]) -> Vec<InlinePart> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .inline
                .iter()
                .filter_map(|part| {
                    let pattern = part["pattern"].as_str()?;
                    if pattern.is_empty() {
                        return None;
                    }
                    Some(InlinePart {
                        plugin: plugin.id.clone(),
                        id: contribution_id(&part["id"])?,
                        pattern: pattern.to_owned(),
                    })
                })
        })
        .collect()
}

/// A completion provider a plugin contributes (section 6.6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionSpec {
    pub plugin: String,
    pub id: String,
    /// A trigger string such as `@` or `[[`, or `"word"` for any word.
    pub trigger: String,
}

/// The completion providers of the plugins that are turned on.
pub fn completions(plugins: &[PluginInfo]) -> Vec<CompletionSpec> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .completion
                .iter()
                .filter_map(|item| {
                    let trigger = item["trigger"].as_str()?;
                    if trigger.is_empty() {
                        return None;
                    }
                    Some(CompletionSpec {
                        plugin: plugin.id.clone(),
                        id: contribution_id(&item["id"])?,
                        trigger: trigger.to_owned(),
                    })
                })
        })
        .collect()
}

/// A key interception a plugin declares for the plain Markdown editor (6.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorKey {
    pub plugin: String,
    pub key: String,
    pub contexts: Vec<String>,
}

/// The editor key interceptors of the plugins that are turned on.
pub fn editor_keys(plugins: &[PluginInfo]) -> Vec<EditorKey> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .editor
                .as_ref()
                .and_then(|editor| editor["keys"].as_array().cloned())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|entry| {
                    let key = entry["key"].as_str()?.to_ascii_lowercase();
                    if key.is_empty() {
                        return None;
                    }
                    let contexts: Vec<String> = entry["context"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    Some(EditorKey {
                        plugin: plugin.id.clone(),
                        key,
                        contexts: if contexts.is_empty() {
                            vec!["any".to_owned()]
                        } else {
                            contexts
                        },
                    })
                })
        })
        .collect()
}

/// Plugins that intercept paste/drop, with the MIME patterns they declare (6.5).
pub fn editor_paste_handlers(plugins: &[PluginInfo]) -> Vec<(String, Vec<String>)> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .filter_map(|plugin| {
            let types: Vec<String> = plugin
                .manifest
                .contributes
                .editor
                .as_ref()?
                .get("paste")?
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            (!types.is_empty()).then(|| (plugin.id.clone(), types))
        })
        .collect()
}

/// A preview a plugin contributes for matching Markdown documents (6.12).
#[derive(Clone, Debug, PartialEq)]
pub struct PluginPreview {
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub when: DocumentMatch,
    pub opens: bool,
}

/// The previews of the plugins that are turned on.
pub fn previews(plugins: &[PluginInfo]) -> Vec<PluginPreview> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .previews
                .iter()
                .filter_map(|preview| {
                    let id = contribution_id(&preview["id"])?;
                    let title = localized(&preview["title"]);
                    let when = DocumentMatch::parse(&preview["when"])?;
                    Some(PluginPreview {
                        plugin: plugin.id.clone(),
                        id: id.clone(),
                        title: if title.is_empty() { id } else { title },
                        when,
                        opens: preview["opens"] == Value::Bool(true),
                    })
                })
        })
        .collect()
}

/// An attachment viewer a plugin contributes (section 6.19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentViewer {
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub types: Vec<String>,
}

/// The attachment viewers of the plugins that are turned on.
pub fn attachment_viewers(plugins: &[PluginInfo]) -> Vec<AttachmentViewer> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .manifest
                .contributes
                .viewers
                .iter()
                .filter_map(|viewer| {
                    let id = contribution_id(&viewer["id"])?;
                    let title = localized(&viewer["title"]);
                    let types: Vec<String> = viewer["types"]
                        .as_array()?
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|t| t.to_ascii_lowercase())
                        .collect();
                    if types.is_empty() {
                        return None;
                    }
                    Some(AttachmentViewer {
                        plugin: plugin.id.clone(),
                        id: id.clone(),
                        title: if title.is_empty() { id } else { title },
                        types,
                    })
                })
        })
        .collect()
}

/// The first enabled attachment viewer matching `media_type`, if any.
pub fn viewer_for(plugins: &[PluginInfo], media_type: &str) -> Option<AttachmentViewer> {
    attachment_viewers(plugins).into_iter().find(|viewer| {
        viewer
            .types
            .iter()
            .any(|pattern| editor_ext::mime_matches(pattern, media_type))
    })
}

/// The host of a client, if it runs plugins.
pub type Host = Rc<dyn PluginHost>;

#[cfg(test)]
mod tests;
