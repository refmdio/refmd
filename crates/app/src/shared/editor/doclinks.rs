//! Linking to another document while writing (requirement F-ORG-3): typing
//! `[[` in plain Markdown suggests the workspace's documents at the caret,
//! narrowed by what follows, and the Link to Document command, and `[[` in
//! rendered editing, open a picker of them; a Markdown link to the chosen
//! one, `[Title](refmd://items/{workspace}/{item})`, goes in place.

use std::rc::Rc;

use gpui_kit::component::input::InputEvent;
use gpui_kit::*;

use crate::i18n::tr;
use crate::shared::layout::Mode;
use crate::shared::model::ItemId;
use crate::shared::tags::markdown_link;
use crate::shared::text::display_title;
use crate::shared::workbench::{Hooks, Workbench};

/// What typing opens the picker with.
const WIKI_OPEN: &str = "[[";

/// Whether `[[` was just typed at the caret: it ends the text before the
/// caret, not as part of a longer run of brackets, with nothing selected.
pub fn typed_wiki_open(text: &str, selection: std::ops::Range<usize>) -> bool {
    if !selection.is_empty() || selection.end > text.len() {
        return false;
    }
    let before = &text[..selection.end];
    before.ends_with(WIKI_OPEN) && !before.ends_with("[[[")
}

/// Whether `/` was just typed at the start of a line or after whitespace,
/// with nothing selected, so the slash-command picker should open.
pub fn typed_slash_open(text: &str, selection: std::ops::Range<usize>) -> bool {
    if !selection.is_empty() || selection.end > text.len() || selection.end == 0 {
        return false;
    }
    let before = &text[..selection.end];
    if !before.ends_with('/') {
        return false;
    }
    let prev = before[..before.len() - 1].chars().next_back();
    prev.is_none_or(char::is_whitespace)
}

/// Whether `#` was just typed at an inline tag boundary (not at line start
/// where `#` starts a Markdown heading, and not after another `#`).
pub fn typed_tag_open(text: &str, selection: std::ops::Range<usize>) -> bool {
    if !selection.is_empty() || selection.end > text.len() || selection.end == 0 {
        return false;
    }
    let before = &text[..selection.end];
    if !before.ends_with('#') {
        return false;
    }
    let Some(prev) = before[..before.len() - 1].chars().next_back() else {
        return false;
    };
    prev != '\n'
        && prev != '\r'
        && prev != '#'
        && refmd_markdown::references::is_inline_tag_boundary(Some(prev))
}

/// Whether a plugin completion provider's custom trigger prefix was just typed
/// at the caret (excluding repeated prefix characters).
pub fn typed_plugin_trigger(text: &str, selection: std::ops::Range<usize>, prefix: &str) -> bool {
    if prefix.is_empty()
        || prefix == "word"
        || !selection.is_empty()
        || selection.end > text.len()
        || selection.end < prefix.len()
    {
        return false;
    }
    let before = &text[..selection.end];
    if !before.ends_with(prefix) {
        return false;
    }
    let prev = before[..before.len() - prefix.len()].chars().next_back();
    !prev.is_some_and(|c| prefix.starts_with(c))
}

/// Watches an input of a document's text and offers a document to link to
/// when `[[` is typed, slash snippets on `/`, workspace tags on inline `#`,
/// and enabled plugin completion providers on their declared triggers.
pub fn watch<B: Hooks, T: crate::shared::text_input::TextInput>(
    input: &Entity<T>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) -> Subscription {
    cx.subscribe_in(input, window, |this, input, event, window, cx| {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        let (typed_wiki, typed_slash, typed_tag, plugin_spec) = {
            let state = input.read(cx);
            // Changes from others also arrive as changes; only typing in
            // the focused input counts.
            if state.focus_handle_of(cx).is_focused(window) && !state.is_composing() {
                let value = state.value();
                let range = state.selected_range();
                let wiki = typed_wiki_open(&value, range.clone());
                let slash = this.features.slash_commands && typed_slash_open(&value, range.clone());
                let tag = !wiki && !slash && typed_tag_open(&value, range.clone());
                let spec = if !wiki && !slash && !tag {
                    this.plugin_host().and_then(|host| {
                        crate::shared::plugins::completions(&crate::shared::plugins::enabled(
                            host.as_ref(),
                        ))
                        .into_iter()
                        .find(|spec| typed_plugin_trigger(&value, range.clone(), &spec.trigger))
                    })
                } else {
                    None
                };
                (wiki, slash, tag, spec)
            } else {
                (false, false, false, None)
            }
        };
        if typed_wiki {
            this.link_to_document(WIKI_OPEN.len(), window, cx);
        } else if typed_slash {
            this.open_slash_palette(1, window, cx);
        } else if typed_tag {
            this.open_tag_picker(1, window, cx);
        } else if let Some(spec) = plugin_spec {
            this.open_plugin_completion_picker(spec, window, cx);
        }
    })
}

/// The trigger that suggests documents to link to after `[[`, from
/// `documents`.
pub fn link_trigger(
    documents: impl Fn(&str, &App) -> Vec<crate::shared::suggestions::Suggestion> + 'static,
) -> crate::shared::suggestions::Trigger {
    crate::shared::suggestions::Trigger {
        prefix: WIKI_OPEN,
        word_start: false,
        spaces: true,
        source: Rc::new(documents),
    }
}

/// The documents of `documents` to suggest for a link, narrowed by `query`:
/// every document but `except` and folders, as Markdown links.
pub fn link_suggestions<'a>(
    documents: impl IntoIterator<Item = (ItemId, &'a str, bool)>,
    workspace: ItemId,
    except: ItemId,
    query: &str,
) -> Vec<crate::shared::suggestions::Suggestion> {
    let items = documents
        .into_iter()
        .filter(|(resource, _, folder)| *resource != except && !folder)
        .map(
            |(resource, title, _)| crate::shared::suggestions::Suggestion {
                label: display_title(title),
                detail: None,
                insert: markdown_link(title, workspace, resource),
            },
        )
        .collect();
    crate::shared::suggestions::narrow(items, query)
}

impl<B: Hooks> Workbench<B> {
    /// The documents to suggest for a link typed in `resource` of
    /// `workspace`.
    pub fn link_suggestions(
        &self,
        workspace: ItemId,
        resource: ItemId,
        query: &str,
    ) -> Vec<crate::shared::suggestions::Suggestion> {
        if self.workspace != Some(workspace) {
            return Vec::new();
        }
        link_suggestions(
            self.documents
                .iter()
                .map(|item| (item.resource, item.title.as_str(), item.is_folder())),
            workspace,
            resource,
            query,
        )
    }

    /// Asks for a document of the workspace and puts a link to it at the
    /// caret of the open document, in place of the `replace_back` bytes
    /// before the caret, such as a typed `[[`.
    pub fn link_to_document(
        &mut self,
        replace_back: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = self.active_tab().map(|tab| tab.editor.read(cx).resource()) else {
            return;
        };
        let entries = self
            .documents
            .iter()
            .filter(|item| item.resource != current && !item.is_folder())
            .map(|item| {
                (
                    SharedString::from(display_title(&item.title)),
                    SharedString::default(),
                    item.resource,
                )
            })
            .collect();
        self.show_picker(
            tr("doclinks.title"),
            tr("doclinks.placeholder"),
            entries,
            Rc::new(move |this, resource, window, cx| {
                this.insert_document_link(resource, replace_back, window, cx)
            }),
            window,
            cx,
        );
    }

    /// Opens the slash-command picker when `FeatureId::SlashCommands` is
    /// enabled, replacing `replace_back` bytes before the caret with the
    /// selected snippet.
    pub fn open_slash_palette(
        &mut self,
        replace_back: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.features.slash_commands {
            return;
        }
        let entries = crate::shared::features::slash_suggestions("")
            .into_iter()
            .map(|s| {
                (
                    SharedString::from(s.label),
                    SharedString::from(s.detail.unwrap_or_default()),
                    s.insert,
                )
            })
            .collect();
        self.show_choice_picker(
            tr("features.slash_commands"),
            tr("features.slash_commands_hint"),
            entries,
            Rc::new(move |this, snippet, window, cx| {
                this.insert_text_at_caret(&snippet, replace_back, window, cx)
            }),
            window,
            cx,
        );
    }

    /// Opens a workspace tag picker after typing inline `#`, replacing
    /// `replace_back` bytes before the caret with `#tag`.
    pub fn open_tag_picker(
        &mut self,
        replace_back: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let reply = B::workspace_tags(self, workspace);
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| {
                let Ok(tags) = result else {
                    return;
                };
                if tags.is_empty() {
                    return;
                }
                let entries: Vec<(SharedString, SharedString, String)> = tags
                    .into_iter()
                    .map(|tag| {
                        let insert = format!("#{tag}");
                        (
                            SharedString::from(insert.clone()),
                            SharedString::default(),
                            insert,
                        )
                    })
                    .collect();
                this.show_choice_picker(
                    tr("tags.title"),
                    tr("tags.picker_placeholder"),
                    entries,
                    Rc::new(move |this, inserted: String, window, cx| {
                        this.insert_text_at_caret(&inserted, replace_back, window, cx)
                    }),
                    window,
                    cx,
                );
            },
        );
    }

    /// Queries an enabled plugin's `completion.query` provider and opens a
    /// picker for its returned items in `RenderedEditor`.
    pub fn open_plugin_completion_picker(
        &mut self,
        spec: crate::shared::plugins::CompletionSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let doc = self.active_tab().map(|tab| {
            let ed = tab.editor.read(cx);
            crate::shared::plugins::document_id(ed.workspace(), ed.resource())
        });
        let mut params = serde_json::json!({
            "provider": spec.id,
            "trigger": spec.trigger,
            "query": "",
        });
        let mut context = Vec::new();
        if let Some(doc_id) = doc {
            params["document"] = doc_id.clone().into();
            context.push(doc_id);
        }
        let replace_back = spec.trigger.len();
        let reply = host.request(&spec.plugin, "completion.query", params, context, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(answer) = reply.await else {
                return;
            };
            let entries: Vec<(SharedString, SharedString, String)> = answer["items"]
                .as_array()
                .into_iter()
                .flatten()
                .take(crate::shared::suggestions::MOST)
                .filter_map(|item| {
                    let label = item["label"].as_str()?;
                    let insert = item["insert"].as_str().unwrap_or(label).to_owned();
                    let detail = item["detail"].as_str().unwrap_or_default().to_owned();
                    Some((
                        SharedString::from(label.to_owned()),
                        SharedString::from(detail),
                        insert,
                    ))
                })
                .collect();
            if entries.is_empty() {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.show_choice_picker(
                    tr("plugins.completion_title"),
                    tr("plugins.completion_placeholder"),
                    entries,
                    Rc::new(move |this, inserted, window, cx| {
                        this.insert_text_at_caret(&inserted, replace_back, window, cx)
                    }),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    /// Inserts `snippet` at the caret of the open document, replacing
    /// `replace_back` bytes before the caret.
    pub fn insert_text_at_caret(
        &mut self,
        snippet: &str,
        replace_back: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rendering = matches!(self.mode(), Some(Mode::Rendered | Mode::Source));
        let Some(tab) = self.active_tab() else {
            return;
        };
        let (editor, rendered) = (
            tab.editor.clone(),
            tab.rendered
                .clone()
                .filter(|rendered| rendering && rendered.read(cx).active_range().is_some()),
        );
        match &rendered {
            Some(rendered) => {
                let input = rendered.read(cx).input().clone();
                put_link(&input, snippet, replace_back, window, cx);
            }
            None => {
                let input = editor.read(cx).body().clone();
                put_link(&input, snippet, replace_back, window, cx);
            }
        }
        match rendered {
            Some(rendered) => {
                rendered.update(cx, |rendered, cx| rendered.input_changed(window, cx));
                editor.update(cx, |editor, cx| editor.save_now(cx));
            }
            None => editor.update(cx, |editor, cx| editor.save_now(cx)),
        }
    }

    /// Puts the link to a document at the caret of the open document.
    pub fn insert_document_link(
        &mut self,
        resource: ItemId,
        replace_back: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let title = self
            .documents
            .iter()
            .find(|item| item.resource == resource)
            .map(|item| item.title.clone())
            .unwrap_or_default();
        let link = markdown_link(&title, workspace, resource);
        self.insert_text_at_caret(&link, replace_back, window, cx);
    }
}

/// Puts `link` at the caret of `input`, in place of the `replace_back` bytes
/// before it, and gives the input focus.
fn put_link<T: crate::shared::text_input::TextInput>(
    input: &Entity<T>,
    link: &str,
    replace_back: usize,
    window: &mut Window,
    cx: &mut App,
) {
    let link = SharedString::from(link.to_owned());
    input.update(cx, |input, cx| {
        let cursor = input.cursor();
        let value = input.value();
        let mut start = cursor.saturating_sub(replace_back);
        while !value.is_char_boundary(start) {
            start -= 1;
        }
        input.set_selected_range(start..cursor, cx);
        input.replace(link, window, cx);
        input.focus(window, cx);
    });
}
