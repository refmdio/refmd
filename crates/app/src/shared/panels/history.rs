//! The history of the open document: its versions, the diff or full text of a
//! chosen version, and restoring it. Each client answers [`History`]: the
//! desktop from its engine, the web client from its engine worker.

use crate::shared::history_diff::{DiffKind, DiffLine, DiffRow, TextDiff, diff_texts};
use crate::shared::theme_parts::{Themed as _, panel_chain};
use std::rc::Rc;

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Backend, Reply, settle};
use crate::shared::model::ItemId;

/// A version of a document: a change, named by its CRDT peer and last
/// operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentVersion {
    pub peer: u64,
    pub counter: i32,
    /// When the change was made, in milliseconds, if its author recorded it.
    pub at: Option<u64>,
    /// The account that made it, when its device is known.
    pub author: Option<ItemId>,
    /// Whether this device made it.
    pub mine: bool,
    /// Whether this account made it, on this device or another of its own.
    pub own_account: bool,
}

/// The versions of a document and whether this account may restore one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Versions {
    /// Newest first, each with its author's address if this device knows it.
    pub versions: Vec<(DocumentVersion, Option<String>)>,
    pub can_edit: bool,
}

use crate::shared::backend::unsupported;

/// The history of documents, which every method answers as unavailable until
/// a client implements it.
pub trait History: Backend {
    fn versions(&self, _workspace: ItemId, _resource: ItemId) -> Reply<Versions> {
        unsupported()
    }
    /// The text of a document at a version, if it can be rebuilt.
    fn version_text(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _version: DocumentVersion,
    ) -> Reply<Option<String>> {
        unsupported()
    }
    /// Restores a version as a new change.
    fn restore_version(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _version: DocumentVersion,
    ) -> Reply<()> {
        unsupported()
    }
}

pub enum HistoryEvent {
    /// A past version was restored as a new change.
    Restored,
}

/// How the selected version is displayed in [`HistoryPanel`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryViewMode {
    /// Unified diff showing what this version changed from its predecessor.
    #[default]
    Changes,
    /// Unified diff from the latest version to the selected version (what
    /// restoring this version would change).
    VsCurrent,
    /// Full document snapshot at the selected version.
    Full,
}

pub struct HistoryPanel<B: History> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    versions: Vec<(DocumentVersion, Option<String>)>,
    selected: Option<usize>,
    view_mode: HistoryViewMode,
    text: Option<String>,
    previous_text: Option<String>,
    current_text: Option<String>,
    diff: Option<Rc<TextDiff>>,
    versions_scroll: UniformListScrollHandle,
    diff_scroll: UniformListScrollHandle,
    loading_selected: bool,
    loading_previous: bool,
    loading_current: bool,
    can_edit: bool,
    error: Option<SharedString>,
}

impl<B: History> EventEmitter<HistoryEvent> for HistoryPanel<B> {}

impl<B: History> HistoryPanel<B> {
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self {
            backend,
            workspace,
            resource,
            versions: Vec::new(),
            selected: None,
            view_mode: HistoryViewMode::Changes,
            text: None,
            previous_text: None,
            current_text: None,
            diff: None,
            versions_scroll: UniformListScrollHandle::new(),
            diff_scroll: UniformListScrollHandle::new(),
            loading_selected: false,
            loading_previous: false,
            loading_current: false,
            can_edit: false,
            error: None,
        };
        panel.refresh(cx);
        panel
    }

    #[cfg(test)]
    pub fn versions(&self) -> Vec<DocumentVersion> {
        self.versions.iter().map(|(version, _)| *version).collect()
    }

    #[cfg(test)]
    pub fn shown_text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    #[cfg(test)]
    pub fn shown_diff(&self) -> Option<&TextDiff> {
        self.diff.as_deref()
    }

    #[cfg(test)]
    pub fn view_mode(&self) -> HistoryViewMode {
        self.view_mode
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.versions(self.workspace, self.resource);
        settle(self, cx, reply, |this, result, cx| {
            let versions = result.unwrap_or_default();
            this.versions = versions.versions;
            this.can_edit = versions.can_edit;
            this.current_text = None;
            this.selected = this.selected.filter(|index| *index < this.versions.len());
            if this.selected.is_none() {
                this.text = None;
                this.previous_text = None;
                this.diff = None;
            }
            cx.notify();
        });
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = Some(index);
        self.text = None;
        self.previous_text = None;
        self.diff = None;
        self.loading_selected = true;
        self.loading_previous = false;

        let Some((version, _)) = self.versions.get(index).cloned() else {
            self.loading_selected = false;
            cx.notify();
            return;
        };

        let previous_version = self.versions.get(index + 1).map(|(v, _)| *v);
        if previous_version.is_none() {
            self.previous_text = Some(String::new());
        } else {
            self.loading_previous = true;
        }
        cx.notify();

        let reply = self
            .backend
            .version_text(self.workspace, self.resource, version);
        settle(self, cx, reply, move |this, result, cx| {
            if this.selected == Some(index) {
                this.loading_selected = false;
                this.text = result.ok().flatten();
                if index == 0 {
                    this.current_text = this.text.clone();
                }
                this.recompute_diff();
                cx.notify();
            }
        });

        if let Some(prev) = previous_version {
            let prev_reply = self
                .backend
                .version_text(self.workspace, self.resource, prev);
            settle(self, cx, prev_reply, move |this, result, cx| {
                if this.selected == Some(index) {
                    this.loading_previous = false;
                    this.previous_text = Some(result.ok().flatten().unwrap_or_default());
                    this.recompute_diff();
                    cx.notify();
                }
            });
        }

        if self.view_mode == HistoryViewMode::VsCurrent && index != 0 {
            self.ensure_current_text(cx);
        }
    }

    fn set_view_mode(&mut self, mode: HistoryViewMode, cx: &mut Context<Self>) {
        if self.view_mode == mode {
            return;
        }
        self.view_mode = mode;
        if mode == HistoryViewMode::VsCurrent {
            self.ensure_current_text(cx);
        }
        self.recompute_diff();
        cx.notify();
    }

    fn ensure_current_text(&mut self, cx: &mut Context<Self>) {
        if self.current_text.is_some() || self.loading_current {
            return;
        }
        let Some((latest, _)) = self.versions.first().cloned() else {
            return;
        };
        self.loading_current = true;
        let reply = self
            .backend
            .version_text(self.workspace, self.resource, latest);
        settle(self, cx, reply, move |this, result, cx| {
            this.loading_current = false;
            if this.versions.first().map(|(v, _)| *v) == Some(latest) {
                this.current_text = Some(result.ok().flatten().unwrap_or_default());
                this.recompute_diff();
                cx.notify();
            }
        });
    }

    fn recompute_diff(&mut self) {
        self.diff = match self.view_mode {
            HistoryViewMode::Full => None,
            HistoryViewMode::Changes => match (&self.previous_text, &self.text) {
                (Some(prev), Some(curr)) => Some(Rc::new(diff_texts(prev, curr))),
                _ => None,
            },
            HistoryViewMode::VsCurrent => match (&self.current_text, &self.text) {
                (Some(latest), Some(selected)) => Some(Rc::new(diff_texts(latest, selected))),
                _ => None,
            },
        };
        self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn is_loading_view(&self) -> bool {
        if self.loading_selected {
            return true;
        }
        match self.view_mode {
            HistoryViewMode::Changes => self.loading_previous,
            HistoryViewMode::VsCurrent => self.loading_current,
            HistoryViewMode::Full => false,
        }
    }

    fn is_initial_selected(&self) -> bool {
        self.selected
            .is_some_and(|index| index + 1 >= self.versions.len())
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        let Some((version, _)) = self
            .selected
            .and_then(|index| self.versions.get(index))
            .cloned()
        else {
            return;
        };
        let reply = self
            .backend
            .restore_version(self.workspace, self.resource, version);
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(()) => {
                    this.error = None;
                    cx.emit(HistoryEvent::Restored);
                }
                Err(error) => this.error = Some(error.into()),
            }
            this.refresh(cx);
        });
    }
}

/// A version as the list names it: when, and who made it: this device, this
/// account on another of its devices, or another account.
fn label(version: &DocumentVersion, email: Option<&String>) -> String {
    let who = if version.mine {
        tr("common.you").to_string()
    } else if version.own_account {
        tr("presence.own_device").to_string()
    } else {
        match version.author {
            Some(account) => email.cloned().unwrap_or_else(|| {
                let short = crate::shared::text::short_id(&account.0);
                tr_with("common.account_named", &[("short", &short)]).to_string()
            }),
            None => tr("common.someone").to_string(),
        }
    };
    match version.at {
        Some(at) => format!("{} · {who}", crate::shared::text::format_time(at)),
        None => tr_with("history.earlier", &[("who", &who)]).to_string(),
    }
}

fn render_diff_line(line: &DiffLine, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let (row_bg, marker, marker_color, emphasis_color) = match line.kind {
        DiffKind::Context => (None, " ", muted, None),
        DiffKind::Added => (
            Some(theme.success.opacity(0.12)),
            "+",
            theme.success,
            Some(theme.success.opacity(0.28)),
        ),
        DiffKind::Removed => (
            Some(theme.danger.opacity(0.12)),
            "-",
            theme.danger,
            Some(theme.danger.opacity(0.28)),
        ),
    };

    let old_no = line.old_line.map(|n| n.to_string()).unwrap_or_default();
    let new_no = line.new_line.map(|n| n.to_string()).unwrap_or_default();

    let display_text = if line.text.is_empty() {
        SharedString::from(" ")
    } else {
        SharedString::from(line.text.clone())
    };
    let mut styled = StyledText::new(display_text);
    if let (Some(range), Some(bg)) = (line.emphasis.clone(), emphasis_color)
        && range.end <= line.text.len()
    {
        styled = styled.with_highlights(vec![(
            range,
            HighlightStyle {
                background_color: Some(bg),
                ..Default::default()
            },
        )]);
    }

    h_flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap_1p5()
        .px_2()
        .py_0p5()
        .when_some(row_bg, |el, bg| el.bg(bg))
        .child(
            div()
                .w(px(28.))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(muted)
                .child(old_no),
        )
        .child(
            div()
                .w(px(28.))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(muted)
                .child(new_no),
        )
        .child(
            div()
                .w(px(12.))
                .flex_shrink_0()
                .text_center()
                .font_semibold()
                .text_color(marker_color)
                .child(marker),
        )
        .child(div().flex_1().min_w_0().child(styled))
        .into_any_element()
}

fn render_diff_rows(diff: &Rc<TextDiff>, scroll: &UniformListScrollHandle, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    if diff.is_empty() {
        return div()
            .p_3()
            .child(
                Label::new(tr("history.no_diff"))
                    .text_sm()
                    .text_color(muted),
            )
            .into_any_element();
    }

    let diff_rc = diff.clone();
    let row_count = diff_rc.rows.len();
    let list_height = px((row_count.clamp(1, 14) as f32) * 24.);
    div()
        .w_full()
        .min_w_0()
        .font_family(theme.mono_font_family.clone())
        .text_sm()
        .child(
            uniform_list(
                "history-diff-virtual-list",
                row_count,
                move |range, _, cx| {
                    let theme = cx.theme();
                    let muted = theme.muted_foreground;
                    range
                        .filter_map(|idx| {
                            let row = diff_rc.rows.get(idx)?;
                            Some(match row {
                                DiffRow::Line(line) => div()
                                    .w_full()
                                    .h(px(24.))
                                    .overflow_hidden()
                                    .child(render_diff_line(line, cx))
                                    .into_any_element(),
                                DiffRow::Collapsed { count } => div()
                                    .w_full()
                                    .h(px(24.))
                                    .px_3()
                                    .flex()
                                    .items_center()
                                    .bg(theme.muted.opacity(0.45))
                                    .border_y_1()
                                    .border_color(theme.border.opacity(0.6))
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr_with(
                                        "history.unchanged_lines",
                                        &[("count", &count.to_string())],
                                    ))
                                    .into_any_element(),
                            })
                        })
                        .collect()
                },
            )
            .track_scroll(scroll)
            .w_full()
            .h(list_height),
        )
        .into_any_element()
}

impl<B: History> Render for HistoryPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let danger = cx.theme().danger;
        let radius = cx.theme().radius;
        let border = cx.theme().border;
        let mono = cx.theme().mono_font_family.clone();
        let selected_any = self.selected.is_some();
        let loading = self.is_loading_view();
        let initial = self.is_initial_selected();
        let mode = self.view_mode;

        v_flex()
            .id("history-panel")
            .themed(&panel_chain(false), cx)
            .test_support()
            .w_full()
            .min_w_0()
            .gap_3()
            .when(self.versions.is_empty(), |this| {
                this.child(Label::new(tr("history.none")).text_color(muted))
            })
            .when(!self.versions.is_empty(), |this| {
                let versions = Rc::new(self.versions.clone());
                let count = versions.len();
                let selected_idx = self.selected;
                let view = cx.entity().downgrade();
                let list_height = px((count.clamp(1, 5) as f32) * 34.);
                this.child(
                    div().id("history-version-list").w_full().child(
                        uniform_list(
                            "history-version-virtual-list",
                            count,
                            move |range, _, cx| {
                                range
                                    .filter_map(|index| {
                                        let (version, email) = versions.get(index)?;
                                        let view = view.clone();
                                        Some(
                                            div()
                                                .w_full()
                                                .h(px(34.))
                                                .flex()
                                                .items_center()
                                                .child(
                                                    crate::shared::workbench::list_row(
                                                        ("version", index),
                                                        None,
                                                        label(version, email.as_ref()),
                                                        None,
                                                        cx,
                                                    )
                                                    .selected(selected_idx == Some(index))
                                                    .toggled(selected_idx == Some(index))
                                                    .on_click(move |_, _, cx| {
                                                        let _ = view.update(cx, |this, cx| {
                                                            this.select(index, cx)
                                                        });
                                                    }),
                                                )
                                                .into_any_element(),
                                        )
                                    })
                                    .collect()
                            },
                        )
                        .track_scroll(&self.versions_scroll)
                        .w_full()
                        .h(list_height),
                    ),
                )
            })
            .when(selected_any, |this| {
                let caption = match mode {
                    HistoryViewMode::Changes if initial => tr("history.initial_version"),
                    HistoryViewMode::Changes => tr("history.diff_from_previous"),
                    HistoryViewMode::VsCurrent => tr("history.diff_from_current"),
                    HistoryViewMode::Full => tr("history.mode_full"),
                };
                let diff_summary = self.diff.as_ref().map(|d| (d.added, d.removed));

                this.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .when_some(diff_summary, |el, (added, removed)| {
                                    el.when(added > 0, |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .font_semibold()
                                                .font_family(mono.clone())
                                                .text_color(success)
                                                .child(format!("+{added}")),
                                        )
                                    })
                                    .when(removed > 0, |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .font_semibold()
                                                .font_family(mono.clone())
                                                .text_color(danger)
                                                .child(format!("-{removed}")),
                                        )
                                    })
                                })
                                .child(Label::new(caption).text_xs().text_color(muted)),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new("history-mode-changes")
                                        .xsmall()
                                        .ghost()
                                        .selected(mode == HistoryViewMode::Changes)
                                        .aria_selected(mode == HistoryViewMode::Changes)
                                        .label(tr("history.mode_changes"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_view_mode(HistoryViewMode::Changes, cx)
                                        })),
                                )
                                .child(
                                    Button::new("history-mode-current")
                                        .xsmall()
                                        .ghost()
                                        .selected(mode == HistoryViewMode::VsCurrent)
                                        .aria_selected(mode == HistoryViewMode::VsCurrent)
                                        .label(tr("history.mode_current"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_view_mode(HistoryViewMode::VsCurrent, cx)
                                        })),
                                )
                                .child(
                                    Button::new("history-mode-full")
                                        .xsmall()
                                        .ghost()
                                        .selected(mode == HistoryViewMode::Full)
                                        .aria_selected(mode == HistoryViewMode::Full)
                                        .label(tr("history.mode_full"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_view_mode(HistoryViewMode::Full, cx)
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .rounded(radius)
                        .border_1()
                        .border_color(border)
                        .overflow_hidden()
                        .child(
                            div()
                                .id("version-text")
                                .w_full()
                                .min_w_0()
                                .max_h(px(340.))
                                .overflow_y_scroll()
                                .child(if loading {
                                    div()
                                        .p_3()
                                        .child(
                                            Label::new(tr("history.loading"))
                                                .text_sm()
                                                .text_color(muted),
                                        )
                                        .into_any_element()
                                } else if mode == HistoryViewMode::Full {
                                    div()
                                        .p_3()
                                        .font_family(mono.clone())
                                        .text_sm()
                                        .child(self.text.clone().unwrap_or_default())
                                        .into_any_element()
                                } else if let Some(diff) = &self.diff {
                                    render_diff_rows(diff, &self.diff_scroll, cx)
                                } else {
                                    div()
                                        .p_3()
                                        .child(
                                            Label::new(tr("history.unavailable"))
                                                .text_sm()
                                                .text_color(muted),
                                        )
                                        .into_any_element()
                                }),
                        ),
                )
                .when(self.can_edit && self.text.is_some(), |this| {
                    this.child(
                        h_flex().justify_end().child(
                            Button::new("restore-version")
                                .primary()
                                .label(tr("history.restore"))
                                .on_click(cx.listener(|this, _, _, cx| this.restore(cx))),
                        ),
                    )
                })
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).text_color(danger))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{DocumentVersion, label};
    use crate::shared::ItemId;

    #[test]
    fn versions_name_who_made_them() {
        let version = |mine, own_account, author| DocumentVersion {
            peer: 1,
            counter: 1,
            at: Some(0),
            author,
            mine,
            own_account,
        };
        let account = Some(ItemId([
            0xd8, 0x62, 0x4e, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ]));
        assert!(label(&version(true, true, account), None).ends_with("· You"));
        assert!(label(&version(false, true, account), None).ends_with("· You, on another device"));
        assert!(label(&version(false, false, account), None).ends_with("· Account D8624E"));
        let email = "bob@example.com".to_owned();
        assert!(
            label(&version(false, false, account), Some(&email)).ends_with("· bob@example.com")
        );
    }
}
