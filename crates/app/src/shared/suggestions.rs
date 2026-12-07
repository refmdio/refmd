//! Suggestions while typing: after a trigger, such as `@` for a person or
//! `[[` for a document, a list of what may follow shows at the caret, narrowed
//! by what is typed after the trigger; Up and Down move through it, Enter or
//! Tab puts the chosen one in place of the trigger and what was typed, and
//! Escape closes it. A host gives an editor the triggers it wants, each with
//! where its suggestions come from: the people of a comment, the documents of
//! a workspace, and so on. The list is GPUI Kit's completion menu.

use std::rc::Rc;

use gpui_kit::component::input::{
    CompletionProvider, EditorState, Rope, RopeExt as _, highlight_contains,
};
use gpui_kit::{App, Entity, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, TextEdit,
};

/// Something a trigger may be followed by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// What the list shows, and what typing narrows it by.
    pub label: String,
    /// Shown beside the label, such as a person's address.
    pub detail: Option<String>,
    /// What replaces the trigger and what was typed after it.
    pub insert: String,
}

/// Where a trigger's suggestions come from: those for what was typed after
/// the trigger, best first.
pub type Source = Rc<dyn Fn(&str, &App) -> Vec<Suggestion>>;

/// What opens suggestions, and where they come from.
pub struct Trigger {
    pub prefix: &'static str,
    /// Whether the trigger must start a word, as `@` does, so that an
    /// address does not open the list.
    pub word_start: bool,
    /// Whether what follows the trigger may have spaces, as a document's
    /// title does.
    pub spaces: bool,
    pub source: Source,
}

/// The suggestions of an editor.
pub struct Suggestions {
    triggers: Vec<Trigger>,
    plugins: Option<(super::plugins::Host, Option<String>)>,
}

/// How far back from the caret a trigger is looked for, in bytes.
const REACH: usize = 120;

/// The most suggestions the list shows.
pub const MOST: usize = 30;

impl Suggestions {
    /// Gives `editor` suggestions after each of `triggers`.
    pub fn install(triggers: Vec<Trigger>, editor: &Entity<EditorState>, cx: &mut App) {
        Self::install_with_plugins(triggers, None, None, editor, cx);
    }

    /// Gives `editor` suggestions from `triggers` and enabled plugins'
    /// completion providers (docs/plugins.md, section 6.6).
    pub fn install_with_plugins(
        triggers: Vec<Trigger>,
        host: Option<super::plugins::Host>,
        document: Option<String>,
        editor: &Entity<EditorState>,
        cx: &mut App,
    ) {
        let provider = Rc::new(Self {
            triggers,
            plugins: host.map(|host| (host, document)),
        });
        editor.update(cx, |editor, _| {
            let lsp = editor.lsp_mut();
            lsp.completion_provider = Some(provider);
            // What was typed shows where it is in each label.
            lsp.set_completion_highlighter(Rc::new(|query: &str, item: &CompletionItem| {
                highlight_contains(query.trim_start_matches(['@', '[', '#']), item)
            }));
        });
    }

    /// The trigger whose suggestions the text before `caret` asks for:
    /// where the trigger starts, the trigger, and what follows it.
    pub fn find<'a, 'b>(&'a self, before: &'b str) -> Option<(usize, &'a Trigger, &'b str)> {
        self.triggers
            .iter()
            .filter_map(|trigger| {
                let start = before.rfind(trigger.prefix)?;
                let query = &before[start + trigger.prefix.len()..];
                let broken = query.contains(['\n', '\r'])
                    || (!trigger.spaces && query.contains(char::is_whitespace))
                    || query.starts_with(char::is_whitespace)
                    || query.contains(trigger.prefix);
                if broken {
                    return None;
                }
                // `[[[` is not a link, and an address is not a mention.
                let previous = before[..start].chars().next_back();
                if previous.is_some_and(|c| trigger.prefix.starts_with(c)) {
                    return None;
                }
                if trigger.word_start
                    && previous.is_some_and(|c| !c.is_whitespace() && !"([{\"'".contains(c))
                {
                    return None;
                }
                Some((start, trigger, query))
            })
            .max_by_key(|(start, _, _)| *start)
    }
}

/// The byte at or before `offset` that starts a character.
fn char_start(text: &Rope, mut offset: usize) -> usize {
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

impl CompletionProvider for Suggestions {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let offset = char_start(text, offset.min(text.len()));
        let begin = char_start(text, offset.saturating_sub(REACH));
        let before = text.slice(begin..offset).to_string();
        let mut items = match self.find(&before) {
            Some((start, trigger, query)) => {
                let start = begin + start;
                let range = lsp_types::Range {
                    start: text.offset_to_position(start),
                    end: text.offset_to_position(offset),
                };
                (trigger.source)(query, cx)
                    .into_iter()
                    .take(MOST)
                    .map(|suggestion| CompletionItem {
                        label: suggestion.label,
                        detail: suggestion.detail,
                        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                            range,
                            new_text: suggestion.insert,
                        })),
                        ..Default::default()
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        let Some((host, document)) = self.plugins.clone() else {
            return Task::ready(Ok(CompletionResponse::Array(items)));
        };
        let specs = super::plugins::completions(&super::plugins::enabled(host.as_ref()));
        let mut queries = Vec::new();
        for spec in specs {
            let matched = if spec.trigger == "word" {
                find_word_trigger(&before)
            } else {
                find_prefix_trigger(&before, &spec.trigger)
            };
            if let Some((rel_start, query)) = matched {
                let start = begin + rel_start;
                let range = lsp_types::Range {
                    start: text.offset_to_position(start),
                    end: text.offset_to_position(offset),
                };
                let mut params = serde_json::json!({
                    "provider": spec.id,
                    "trigger": spec.trigger,
                    "query": query,
                });
                let mut context = Vec::new();
                if let Some(doc) = &document {
                    params["document"] = doc.clone().into();
                    context.push(doc.clone());
                }
                let reply = host.request(&spec.plugin, "completion.query", params, context, cx);
                queries.push((range, reply));
            }
        }
        if queries.is_empty() {
            return Task::ready(Ok(CompletionResponse::Array(items)));
        }
        cx.spawn(async move |_| {
            for (range, reply) in queries {
                let Ok(answer) = reply.await else {
                    continue;
                };
                for item in answer["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(MOST)
                {
                    let Some(label) = item["label"].as_str() else {
                        continue;
                    };
                    let insert = item["insert"].as_str().unwrap_or(label);
                    let detail = item["detail"].as_str().map(str::to_owned);
                    items.push(CompletionItem {
                        label: label.to_owned(),
                        detail,
                        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                            range,
                            new_text: insert.to_owned(),
                        })),
                        ..Default::default()
                    });
                }
            }
            Ok(CompletionResponse::Array(items))
        })
    }

    /// Asked as text is typed; the text before the caret decides whether
    /// suggestions show.
    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        !new_text.is_empty() && !new_text.contains(['\n', '\r'])
    }
}

/// The suggestions among `items` for what was typed, `query`: those whose
/// label or detail has it, those that start with it first.
pub fn narrow(items: Vec<Suggestion>, query: &str) -> Vec<Suggestion> {
    let query = query.to_lowercase();
    let mut matched: Vec<(bool, Suggestion)> = items
        .into_iter()
        .filter_map(|item| {
            let label = item.label.to_lowercase();
            let detail = item.detail.clone().unwrap_or_default().to_lowercase();
            let starts = label.starts_with(&query) || detail.starts_with(&query);
            (starts || label.contains(&query) || detail.contains(&query)).then_some((starts, item))
        })
        .collect();
    matched.sort_by_key(|(starts, _)| !starts);
    matched.into_iter().map(|(_, item)| item).collect()
}

/// Finds a plugin's custom trigger string before the caret (section 6.6).
fn find_prefix_trigger<'a>(before: &'a str, prefix: &str) -> Option<(usize, &'a str)> {
    let start = before.rfind(prefix)?;
    let query = &before[start + prefix.len()..];
    if query.contains(['\n', '\r']) || query.contains(prefix) {
        return None;
    }
    let previous = before[..start].chars().next_back();
    if previous.is_some_and(|c| prefix.starts_with(c)) {
        return None;
    }
    Some((start, query))
}

/// Finds the current word before the caret, for `trigger: "word"` (6.6).
fn find_word_trigger(before: &str) -> Option<(usize, &str)> {
    let mut start = before.len();
    for (idx, c) in before.char_indices().rev() {
        if c.is_alphanumeric() || matches!(c, '_' | '-') {
            start = idx;
        } else {
            break;
        }
    }
    let word = &before[start..];
    (!word.is_empty()).then_some((start, word))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggestions() -> Suggestions {
        let none: Source = Rc::new(|_, _| Vec::new());
        Suggestions {
            triggers: vec![
                Trigger {
                    prefix: "@",
                    word_start: true,
                    spaces: false,
                    source: none.clone(),
                },
                Trigger {
                    prefix: "[[",
                    word_start: false,
                    spaces: true,
                    source: none,
                },
            ],
            plugins: None,
        }
    }

    /// A trigger opens suggestions for what follows it, until a space ends
    /// a mention or a line ends either; an address is not a mention, and
    /// `[[[` is not a link.
    #[test]
    fn triggers_are_found_before_the_caret() {
        let s = suggestions();
        let found = |before: &str| {
            s.find(before)
                .map(|(start, t, q)| (start, t.prefix, q.to_owned()))
        };
        assert_eq!(found("Ask @bo"), Some((4, "@", "bo".into())));
        assert_eq!(found("@"), Some((0, "@", String::new())));
        assert_eq!(found("(@ana"), Some((1, "@", "ana".into())));
        assert_eq!(found("Ask @bob please"), None);
        assert_eq!(found("mail bob@exa"), None);
        assert_eq!(
            found("See [[Release pl"),
            Some((4, "[[", "Release pl".into()))
        );
        assert_eq!(found("See [[[x"), None);
        assert_eq!(found("See [[Plan\nnext"), None);
        // The nearer trigger wins.
        assert_eq!(found("[[Plan by @an"), Some((10, "@", "an".into())));
    }

    #[test]
    fn suggestions_are_narrowed_by_what_is_typed() {
        let item = |label: &str, detail: &str| Suggestion {
            label: label.into(),
            detail: Some(detail.into()),
            insert: label.into(),
        };
        let items = vec![
            item("Robert", "bob@example.com"),
            item("Ana", "ana@example.com"),
            item("Bob", "b@example.com"),
        ];
        let labels = |items: Vec<Suggestion>| -> Vec<String> {
            items.into_iter().map(|item| item.label).collect()
        };
        // By label or address, those starting with it first.
        assert_eq!(labels(narrow(items.clone(), "bo")), ["Robert", "Bob"]);
        assert_eq!(labels(narrow(items.clone(), "ob")), ["Robert", "Bob"]);
        assert_eq!(labels(narrow(items.clone(), "")), ["Robert", "Ana", "Bob"]);
        assert_eq!(labels(narrow(items, "zz")), Vec::<String>::new());
    }
}
