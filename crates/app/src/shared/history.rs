//! The history of the open document: its versions, the text of a chosen
//! version, and restoring it. Each client answers [`History`]: the desktop
//! from its engine, the web client from its engine worker.

use crate::shared::theme_parts::{Themed as _, panel_chain};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Selectable as _, h_flex, v_flex};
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

fn unsupported<T: 'static>() -> Reply<T> {
    Box::pin(futures::future::ready(Err(
        tr("manage.unavailable").to_string()
    )))
}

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

pub struct HistoryPanel<B: History> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    versions: Vec<(DocumentVersion, Option<String>)>,
    selected: Option<usize>,
    text: Option<String>,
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
            text: None,
            can_edit: false,
            error: None,
        };
        panel.refresh(cx);
        panel
    }

    pub fn versions(&self) -> Vec<DocumentVersion> {
        self.versions.iter().map(|(version, _)| *version).collect()
    }

    pub fn shown_text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.versions(self.workspace, self.resource);
        settle(self, cx, reply, |this, result, cx| {
            let versions = result.unwrap_or_default();
            this.versions = versions.versions;
            this.can_edit = versions.can_edit;
            this.selected = this.selected.filter(|index| *index < this.versions.len());
            cx.notify();
        });
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = Some(index);
        self.text = None;
        cx.notify();
        let Some((version, _)) = self.versions.get(index).cloned() else {
            return;
        };
        let reply = self
            .backend
            .version_text(self.workspace, self.resource, version);
        settle(self, cx, reply, move |this, result, cx| {
            if this.selected == Some(index) {
                this.text = result.ok().flatten();
                cx.notify();
            }
        });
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
        Some(at) => format!("{} · {who}", format_time(at)),
        None => tr_with("history.earlier", &[("who", &who)]).to_string(),
    }
}

/// A time in UTC, as `YYYY-MM-DD HH:MM`.
pub fn format_time(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    let days = (seconds / 86_400) as i64;
    let (hour, minute) = ((seconds % 86_400) / 3600, (seconds % 3600) / 60);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

impl<B: History> Render for HistoryPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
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
            .child(
                v_flex()
                    .gap_1()
                    .children(
                        self.versions
                            .iter()
                            .enumerate()
                            .map(|(index, (version, email))| {
                                crate::shared::workbench::list_row(
                                    ("version", index),
                                    None,
                                    label(version, email.as_ref()),
                                    None,
                                    cx,
                                )
                                .selected(self.selected == Some(index))
                                .toggled(self.selected == Some(index))
                                .on_click(cx.listener(move |this, _, _, cx| this.select(index, cx)))
                            }),
                    ),
            )
            .when_some(self.text.clone(), |this, text| {
                this.child(
                    div()
                        .id("version-text")
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_sm()
                        .child(text),
                )
                .when(self.can_edit, |this| {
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
                this.child(Label::new(error).text_color(cx.theme().danger))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{DocumentVersion, format_time, label};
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

    #[test]
    fn formats_times_in_utc() {
        assert_eq!(format_time(0), "1970-01-01 00:00 UTC");
        assert_eq!(
            format_time(1_796_428_800_000 + 3_660_000),
            "2026-12-05 01:01 UTC"
        );
    }
}
