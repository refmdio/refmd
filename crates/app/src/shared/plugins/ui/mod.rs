//! What plugins add to the workbench (docs/plugins.md, section 6): their
//! commands and processors in the command palette and the document menu,
//! documents of their types in tabs, panes beside the editor, decorations
//! over its text, and the caret after text they insert.

mod commands;
mod grants;
mod transfer;
mod views;
mod workspace;

use futures::future::LocalBoxFuture;
use gpui_kit::*;

use super::decorations::Decoration;
use super::view::PluginView;
use super::{
    DocumentType, EditorPane, Host, PluginCommand, Processor, document_id, document_types, enabled,
};
use crate::i18n::tr_with;
use crate::shared::model::ItemId;
use crate::shared::workbench::{Hooks, Workbench};

/// What a plugin's command is run on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandTarget {
    /// The open document and its selection, from the palette, the ribbon,
    /// the document menu, the editor's menu, selection bar, toolbar, or pane.
    Active,
    /// A document of the file tree, from its menu.
    Document(ItemId),
    /// A folder of the file tree, from its menu.
    Folder(ItemId),
    /// A tab's document, from the tab's menu.
    Tab(ItemId, ItemId),
    /// A tag, from its menu.
    Tag(String),
    /// A link in an editor, with its address and the document it is in.
    Link {
        document: Option<(ItemId, ItemId)>,
        link: String,
    },
    /// An attachment invoked from its menu (`commands[].menus: ["attachment"]`).
    Attachment {
        workspace: ItemId,
        attachment: ItemId,
        name: String,
    },
}

/// Something a plugin contributes that the user can do.
#[derive(Clone, Debug)]
pub enum PluginAction {
    Command(PluginCommand),
    NewDocument(DocumentType),
    /// Opens a view of the plugin's own.
    OpenView(super::OwnView),
    /// Shows or, when shown, hides a pane beside the editor.
    TogglePane(EditorPane, bool),
    Convert(Processor),
    Export(Processor),
    Import(Processor),
}

impl PluginAction {
    pub fn title(&self) -> String {
        match self {
            Self::Command(command) if command.title.is_empty() => command.id.clone(),
            Self::Command(command) => command.title.clone(),
            Self::NewDocument(kind) => {
                tr_with("plugins.new_typed", &[("type", &kind.name)]).to_string()
            }
            Self::OpenView(view) => {
                tr_with("plugins.open_view", &[("view", &view.title)]).to_string()
            }
            Self::TogglePane(pane, shown) => tr_with(
                if *shown {
                    "plugins.hide_pane"
                } else {
                    "plugins.show_pane"
                },
                &[("pane", &pane.title)],
            )
            .to_string(),
            Self::Convert(processor) | Self::Export(processor) | Self::Import(processor) => {
                processor.title.clone()
            }
        }
    }
}

/// The state of what plugins show in a workbench.
#[derive(Default)]
pub struct PluginUi {
    /// The panes shown beside the editor.
    pub panes: Vec<(EditorPane, Entity<PluginView>)>,
    /// The plugins' own views shown in tabs, by pane, plugin, and view, and
    /// the one the right sidebar shows.
    pub tab_views: std::collections::HashMap<
        (crate::shared::layout::PaneId, String, String),
        Entity<PluginView>,
    >,
    pub side_view: Option<((String, String), Entity<PluginView>)>,
    /// The plugin view shown in the left sidebar (section 6.10).
    pub left_view: Option<((String, String), Entity<PluginView>)>,
    /// A view shown full screen over the window, dismissed with Escape (6.18).
    pub fullscreen: Option<Entity<PluginView>>,
    /// Whether the plugin editor toolbar above the editor is shown (6.1).
    pub toolbar_open: bool,
    /// The document last said to be opened, the workspace last said to be
    /// opened, and the last document snapshot of the workspace shown (6.17).
    opened: Option<(ItemId, ItemId)>,
    opened_workspace: Option<ItemId>,
    listed: Option<(ItemId, u64)>,
    #[allow(clippy::type_complexity)]
    doc_snapshot: Option<(
        ItemId,
        std::collections::HashMap<ItemId, (String, Option<ItemId>, bool)>,
    )>,
    /// The view a plugin's command showed last, in a dialog.
    pub dialog: Option<Entity<PluginView>>,
    /// Plugin settings views mounted inside open settings dialogs, kept as
    /// weak handles so granting permissions reloads them in place.
    pub settings_views: Vec<WeakEntity<PluginView>>,
    /// The decorations of the active document, with the text they are for.
    pub decorations: Option<((ItemId, ItemId), String, Vec<Decoration>)>,
    decorating: Option<Task<()>>,
    /// The inline part renders of the active document, with the text they are for (section 6.4).
    #[allow(clippy::type_complexity)]
    pub inline_renders: Option<(
        (ItemId, ItemId),
        String,
        Vec<(std::ops::Range<usize>, super::editor_ext::InlineRender)>,
    )>,
    pub(super) inline_rendering: Option<Task<()>>,
    /// Guards against re-entering `editor.key` while replaying an unhandled keystroke.
    pub(super) replaying_plugin_key: bool,
    /// Where a plugin opened a document, once it shows.
    pub pending_position: Option<((ItemId, ItemId), super::Position)>,
    /// Applies what plugins ask of the interface as soon as they ask.
    pub client_calls: Option<Task<()>>,
    /// Status bar items contributed by enabled plugins (section 6.13).
    pub status_items: Vec<(super::StatusBarItem, Entity<PluginView>)>,
    /// Document headers above open Markdown documents (section 6.14).
    #[allow(clippy::type_complexity)]
    pub doc_headers:
        std::collections::HashMap<(ItemId, ItemId), Vec<(String, String, Entity<PluginView>)>>,
    /// File tree and tab decorations by document or folder id (section 6.15).
    pub tree_decorations: std::collections::HashMap<String, super::chrome::TreeDecoration>,
    pub tree_decorations_key: u64,
    _subscriptions: Vec<Subscription>,
}

/// What a client does with files that plugins read and write.
pub type FileReply = LocalBoxFuture<'static, Option<(String, Vec<u8>)>>;

impl<B: Hooks> Workbench<B> {
    /// The plugins of this client, if it runs them.
    pub fn plugin_host(&self) -> Option<Host> {
        self.backend.plugin_host()
    }

    /// The open document, as plugins name it (excluding device-local temporary notes).
    fn active_document(&self, cx: &App) -> Option<((ItemId, ItemId), String)> {
        let editor = self.editor.as_ref()?.read(cx);
        if editor.is_scratch() {
            return None;
        }
        let document = (editor.workspace(), editor.resource());
        Some((document, document_id(document.0, document.1)))
    }

    /// The type of a document of the selected workspace.
    fn kind_of(&self, document: (ItemId, ItemId)) -> Option<&str> {
        (Some(document.0) == self.workspace)
            .then(|| {
                self.documents
                    .iter()
                    .find(|item| item.resource == document.1)
                    .map(|item| item.kind.as_str())
            })
            .flatten()
    }

    /// The document types of the plugins turned on, which New followed by
    /// a type's name creates, in the file tree's and the empty tab's offers.
    pub fn document_types(&self) -> Vec<DocumentType> {
        self.plugin_host()
            .map(|host| document_types(&enabled(host.as_ref())))
            .unwrap_or_default()
    }

    /// The documents open in tabs.
    pub(crate) fn open_documents(&self) -> Vec<(ItemId, ItemId)> {
        let mut documents: Vec<(ItemId, ItemId)> = self
            .editing
            .layout
            .tabs()
            .into_iter()
            .filter_map(|(_, _, tab)| tab.document())
            .collect();
        documents.sort();
        documents.dedup();
        documents
    }
}
