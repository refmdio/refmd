//! Choices a plugin shows in a dialog (docs/plugins.md, section 6.2): the
//! user types to narrow a list (or asks the plugin with `choice.query` when
//! `search` is `dynamic`) and chooses an item, which sends `choice.chosen`
//! and may open another choice or a view.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::command::{Command as Palette, CommandItem, CommandState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::icon::PluginIcon;
use super::{Host, localized};
use crate::shared::commands;
use crate::shared::theme_parts::{chain, dialog_part, Themed as _};
use crate::shared::workbench::{Hooks, Workbench};

/// How often `choice.query` is sent while the user types (section 6.2).
const QUERY_INTERVAL: Duration = Duration::from_millis(50);

/// One item in a choice dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceItem {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub icon: Option<PluginIcon>,
}

/// A choice dialog description parsed from a plugin's answer (`{"choice": ...}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub placeholder: String,
    pub items: Vec<ChoiceItem>,
    pub dynamic: bool,
    pub text: bool,
}

impl Choice {
    /// Parses `{"choice": ...}` if the answer is a choice.
    pub fn parse(answer: &Value) -> Option<Self> {
        let choice = answer.get("choice")?.as_object()?;
        let id = choice.get("id")?.as_str()?.to_owned();
        if id.is_empty() {
            return None;
        }
        let placeholder = choice
            .get("placeholder")
            .map(localized)
            .unwrap_or_default();
        let items = parse_items(choice.get("items"));
        let dynamic = choice.get("search").and_then(Value::as_str) == Some("dynamic");
        let text = choice.get("text").and_then(Value::as_bool).unwrap_or(false);
        Some(Self {
            id,
            placeholder,
            items,
            dynamic,
            text,
        })
    }
}

pub fn parse_items(value: Option<&Value>) -> Vec<ChoiceItem> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item["id"].as_str()?.to_owned();
            let label = localized(&item["label"]);
            let detail = item
                .get("detail")
                .map(localized)
                .filter(|detail| !detail.is_empty());
            let icon = item
                .get("icon")
                .filter(|icon| !icon.is_null())
                .map(PluginIcon::parse);
            Some(ChoiceItem {
                id,
                label,
                detail,
                icon,
            })
        })
        .collect()
}

/// What a choice row confirms: a listed item, or the text the user typed.
#[derive(Clone)]
enum Pick {
    Item(String),
    Text(String),
}

struct DynamicState {
    items: Vec<ChoiceItem>,
    in_flight: bool,
    pending_query: Option<String>,
    last_sent: Option<Instant>,
    closed: bool,
}

impl<B: Hooks> Workbench<B> {
    /// Opens a choice dialog for `plugin`, keeping `documents` as the
    /// request's document context for `choice.query` and `choice.chosen`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn show_choice(
        &mut self,
        host: Host,
        plugin: String,
        title: String,
        choice: Choice,
        documents: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = window.focused(cx);
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |state, cx| state.focus(window, cx));
        let this = cx.entity().downgrade();
        let dynamic = Rc::new(RefCell::new(DynamicState {
            items: choice.items.clone(),
            in_flight: false,
            pending_query: None,
            last_sent: None,
            closed: false,
        }));
        let choice_id = choice.id.clone();
        let placeholder = if choice.placeholder.is_empty() {
            title.clone()
        } else {
            choice.placeholder.clone()
        };
        let is_dynamic = choice.dynamic;
        let allow_text = choice.text;

        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, cx| {
                let query = state.read(cx).query(cx).to_string();
                let mut rows: Vec<(ChoiceItem, Pick)> = if is_dynamic {
                    dynamic
                        .borrow()
                        .items
                        .iter()
                        .cloned()
                        .map(|item| {
                            let id = item.id.clone();
                            (item, Pick::Item(id))
                        })
                        .collect()
                } else {
                    let items = dynamic.borrow().items.clone();
                    let mut scored: Vec<(i32, usize, ChoiceItem)> = items
                        .into_iter()
                        .enumerate()
                        .filter_map(|(order, item)| {
                            let hay = match &item.detail {
                                Some(detail) => format!("{} {detail}", item.label),
                                None => item.label.clone(),
                            };
                            commands::fuzzy_match(&query, &hay)
                                .map(|(score, _)| (score, order, item))
                        })
                        .collect();
                    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                    scored
                        .into_iter()
                        .map(|(_, _, item)| {
                            let id = item.id.clone();
                            (item, Pick::Item(id))
                        })
                        .collect()
                };
                if allow_text && !query.is_empty() {
                    rows.push((
                        ChoiceItem {
                            id: String::new(),
                            label: query.clone(),
                            detail: None,
                            icon: None,
                        },
                        Pick::Text(query.clone()),
                    ));
                }
                let items: Vec<CommandItem> = rows
                    .iter()
                    .map(|(item, _)| {
                        let label: SharedString = item.label.clone().into();
                        let detail = item.detail.clone();
                        let icon = item.icon.clone();
                        CommandItem::new().label(label.clone()).child(move |_, cx| {
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .gap_3()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .when_some(icon.clone(), |row, icon| {
                                            row.child(icon.icon().small())
                                        })
                                        .child(Label::new(label.clone())),
                                )
                                .when_some(detail.clone(), |row, detail| {
                                    row.child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(detail),
                                    )
                                })
                        })
                    })
                    .collect();

                let picks: Vec<Pick> = rows.into_iter().map(|(_, pick)| pick).collect();
                let confirm_this = this.clone();
                let cancel_this = this.clone();
                let query_dynamic = dynamic.clone();
                let close_dynamic = dynamic.clone();
                let cancel_dynamic = dynamic.clone();
                let query_host = host.clone();
                let confirm_host = host.clone();
                let query_plugin = plugin.clone();
                let confirm_plugin = plugin.clone();
                let query_choice = choice_id.clone();
                let confirm_choice = choice_id.clone();
                let query_docs = documents.clone();
                let confirm_docs = documents.clone();
                let confirm_title = title.clone();
                let (previous, cancel_previous) = (previous.clone(), previous.clone());

                dialog
                    .title(title.clone())
                    .w(cx.theme().font_size * super::super::panes::READABLE)
                    .margin_top(px(135.))
                    .close_button(false)
                    .themed(&chain(&["window", "dialog"]), cx)
                    .child(
                        Palette::new(&state)
                            .themed(&chain(&["window", "dialog", "command-palette"]), cx)
                            .placeholder(placeholder.clone())
                            .filterable(false)
                            .items(items)
                            .on_query(move |query, window, cx| {
                                window.refresh();
                                if is_dynamic {
                                    schedule_choice_query(
                                        query_host.clone(),
                                        query_plugin.clone(),
                                        query_choice.clone(),
                                        query_docs.clone(),
                                        query.to_string(),
                                        query_dynamic.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            })
                            .on_confirm(move |path, window, cx| {
                                let Some(pick) = picks.get(path.row).cloned() else {
                                    return;
                                };
                                close_dynamic.borrow_mut().closed = true;
                                window.close_dialog(cx);
                                let params = match pick {
                                    Pick::Item(id) => json!({ "choice": confirm_choice, "id": id }),
                                    Pick::Text(text) => {
                                        json!({ "choice": confirm_choice, "text": text })
                                    }
                                };
                                let reply = confirm_host.request(
                                    &confirm_plugin,
                                    "choice.chosen",
                                    params,
                                    confirm_docs.clone(),
                                    cx,
                                );
                                let host = confirm_host.clone();
                                let plugin = confirm_plugin.clone();
                                let view_id = confirm_choice.clone();
                                let title = confirm_title.clone();
                                let docs = confirm_docs.clone();
                                let previous = previous.clone();
                                confirm_this
                                    .update(cx, |this, cx| {
                                        this.return_focus(previous, window, cx);
                                        cx.spawn_in(window, async move |this, cx| {
                                            let answer = reply.await;
                                            let _ = this.update_in(cx, |this, window, cx| {
                                                this.after_plugin_request(window, cx);
                                                match answer {
                                                    Ok(value) => this.handle_command_answer(
                                                        host,
                                                        plugin,
                                                        view_id,
                                                        title,
                                                        value,
                                                        docs,
                                                        window,
                                                        cx,
                                                    ),
                                                    Err(error) => {
                                                        crate::shared::workbench::notify(
                                                            window,
                                                            crate::i18n::tr_with(
                                                                "plugins.request_failed",
                                                                &[
                                                                    ("title", &title),
                                                                    ("error", &error.message),
                                                                ],
                                                            ),
                                                            cx,
                                                        )
                                                    }
                                                }
                                            });
                                        })
                                        .detach();
                                    })
                                    .ok();
                            })
                            .on_cancel(move |window, cx| {
                                cancel_dynamic.borrow_mut().closed = true;
                                window.close_dialog(cx);
                                cancel_this
                                    .update(cx, |this, cx| {
                                        this.return_focus(cancel_previous.clone(), window, cx)
                                    })
                                    .ok();
                            }),
                    )
            }),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn schedule_choice_query(
    host: Host,
    plugin: String,
    choice: String,
    documents: Vec<String>,
    query: String,
    state: Rc<RefCell<DynamicState>>,
    window: &mut Window,
    cx: &mut App,
) {
    let delay = {
        let mut s = state.borrow_mut();
        if s.closed {
            return;
        }
        s.pending_query = Some(query);
        if s.in_flight {
            return;
        }
        s.in_flight = true;
        s.last_sent
            .and_then(|last| QUERY_INTERVAL.checked_sub(last.elapsed()))
    };
    window
        .spawn(cx, async move |cx| {
            if let Some(delay) = delay {
                cx.background_executor().timer(delay).await;
            }
            loop {
                let next = {
                    let mut s = state.borrow_mut();
                    if s.closed {
                        s.in_flight = false;
                        return;
                    }
                    let Some(query) = s.pending_query.take() else {
                        s.in_flight = false;
                        return;
                    };
                    s.last_sent = Some(Instant::now());
                    query
                };
                let reply = cx.update(|_, cx| {
                    host.request(
                        &plugin,
                        "choice.query",
                        json!({ "choice": choice, "query": next }),
                        documents.clone(),
                        cx,
                    )
                });
                let Ok(reply) = reply else {
                    state.borrow_mut().in_flight = false;
                    return;
                };
                if let Ok(answer) = reply.await {
                    let items = parse_items(answer.get("items"));
                    let mut s = state.borrow_mut();
                    if s.closed {
                        s.in_flight = false;
                        return;
                    }
                    s.items = items;
                    let _ = cx.update(|window, _| window.refresh());
                }
            }
        })
        .detach();
}
