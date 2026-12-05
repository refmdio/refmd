//! The history of the open document: its versions, the text of a chosen
//! version, and restoring it.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_engine::{DocumentVersion, Id, Permission};

use super::backend::{Backend, describe, now};
use crate::i18n::{tr, tr_with};

pub enum HistoryEvent {
    /// A past version was restored as a new change.
    Restored,
}

pub struct HistoryPanel {
    backend: Rc<Backend>,
    workspace: Id,
    resource: Id,
    versions: Vec<DocumentVersion>,
    selected: Option<usize>,
    text: Option<String>,
    can_edit: bool,
    error: Option<SharedString>,
}

impl EventEmitter<HistoryEvent> for HistoryPanel {}

impl HistoryPanel {
    pub fn new(backend: Rc<Backend>, workspace: Id, resource: Id, cx: &mut Context<Self>) -> Self {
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

    pub fn versions(&self) -> &[DocumentVersion] {
        &self.versions
    }

    pub fn shown_text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let engine = self.backend.engine();
        self.versions = engine
            .document_versions(self.workspace, self.resource)
            .unwrap_or_default();
        self.can_edit = engine
            .permissions(self.workspace)
            .is_some_and(|permissions| permissions.contains(Permission::Edit));
        drop(engine);
        self.selected = self.selected.filter(|index| *index < self.versions.len());
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = Some(index);
        self.text = self.versions.get(index).and_then(|version| {
            self.backend
                .engine()
                .document_text_at(self.workspace, self.resource, version)
                .ok()
                .flatten()
        });
        cx.notify();
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        let Some(version) = self
            .selected
            .and_then(|index| self.versions.get(index))
            .copied()
        else {
            return;
        };
        let result =
            self.backend
                .engine()
                .restore_version(self.workspace, self.resource, &version, now());
        match result {
            Ok(_) => {
                self.error = None;
                self.backend.changed();
                cx.emit(HistoryEvent::Restored);
            }
            Err(error) => self.error = Some(describe(&error).into()),
        }
        self.refresh(cx);
    }

    fn label(&self, version: &DocumentVersion) -> String {
        let who = if version.mine {
            tr("common.you").to_string()
        } else {
            match version.author {
                Some(account) => self
                    .backend
                    .engine()
                    .member_email(account)
                    .unwrap_or_else(|| {
                        let short: String = account.0[..3]
                            .iter()
                            .map(|byte| format!("{byte:02X}"))
                            .collect();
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

impl Render for HistoryPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("history-panel")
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
                    .children(self.versions.iter().enumerate().map(|(index, version)| {
                        Button::new(("version", index))
                            .ghost()
                            .w_full()
                            .justify_start()
                            .selected(self.selected == Some(index))
                            .label(self.label(version))
                            .on_click(cx.listener(move |this, _, _, cx| this.select(index, cx)))
                    })),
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
    use super::format_time;

    #[test]
    fn formats_times_in_utc() {
        assert_eq!(format_time(0), "1970-01-01 00:00 UTC");
        assert_eq!(
            format_time(1_796_428_800_000 + 3_660_000),
            "2026-12-05 01:01 UTC"
        );
    }
}
