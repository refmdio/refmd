//! The audit log of a workspace (requirement F-ACCT-5): what members did and
//! when, for members who may view it. It combines changes the server
//! verified, such as members and share links, with operations on documents
//! that members' clients reported in encrypted entries.

use crate::shared::theme_parts::{Themed as _, panel_chain};
use crate::shared::theme_parts::{dialog_sheet, focus_sheet, sheet_part};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::label::Label;
use gpui_kit::component::select::{Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub use refmd_web_api::{AuditKind, AuditLog, AuditRow};

use super::backend::{Backend, Reply, settle_in};
use super::model::ItemId;
use super::text::{display_title, format_time};
use crate::i18n::{count, tr, tr_with};

/// What the audit log needs from a client's engine.
pub trait Audit: Backend {
    /// The audit log of a workspace, newest first; empty and not permitted
    /// when this device may not read it.
    fn audit_log(&self, workspace: ItemId) -> Reply<AuditLog>;
}

/// A choice of the resource filter: every item, or one resource.
#[derive(Clone, Debug, PartialEq)]
struct FilterChoice {
    resource: Option<ItemId>,
    title: SharedString,
}

impl SelectItem for FilterChoice {
    type Value = Option<ItemId>;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.resource
    }
}

/// The audit log of one workspace.
pub struct AuditPanel<B: Audit> {
    backend: Rc<B>,
    workspace: ItemId,
    /// `None` until the log arrives.
    log: Option<AuditLog>,
    error: Option<SharedString>,
    filter: Option<ItemId>,
    filter_state: Entity<SelectState<Vec<FilterChoice>>>,
    _subscription: Subscription,
}

impl<B: Audit> AuditPanel<B> {
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_state = cx
            .new(|cx| SelectState::new(all_choices(None), Some(IndexPath::default()), window, cx));
        let subscription = cx.subscribe(&filter_state, |this: &mut Self, _, event, cx| {
            let SelectEvent::Confirm(choice) = event;
            this.filter = choice.flatten();
            cx.notify();
        });
        let mut panel = Self {
            backend,
            workspace,
            log: None,
            error: None,
            filter: None,
            filter_state,
            _subscription: subscription,
        };
        panel.refresh(window, cx);
        panel
    }

    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    /// The items shown now, after the filter.
    pub fn rows(&self) -> Vec<&AuditRow> {
        let Some(log) = &self.log else {
            return Vec::new();
        };
        log.rows
            .iter()
            .filter(|row| {
                self.filter.is_none_or(|resource| {
                    row.resource.as_deref().and_then(ItemId::decode) == Some(resource)
                })
            })
            .collect()
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Shows only the items about one resource, or every item.
    pub fn set_filter(
        &mut self,
        resource: Option<ItemId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter = resource;
        self.filter_state.update(cx, |state, cx| {
            state.set_selected_value(&resource, window, cx);
        });
        cx.notify();
    }

    /// Reads the log again.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.audit_log(self.workspace);
        settle_in(self, window, cx, reply, |this, result, window, cx| {
            match result {
                Ok(log) => {
                    let choices = all_choices(Some(&log));
                    // A filter on a resource no longer in the log is cleared.
                    if this.filter.is_some_and(|filter| {
                        !choices.iter().any(|choice| choice.resource == Some(filter))
                    }) {
                        this.filter = None;
                    }
                    let filter = this.filter;
                    this.filter_state.update(cx, |state, cx| {
                        state.set_items(choices, window, cx);
                        state.set_selected_value(&filter, window, cx);
                    });
                    this.log = Some(log);
                    this.error = None;
                }
                Err(error) => {
                    this.log = None;
                    this.error = Some(error.into());
                }
            }
            cx.notify();
        });
    }
}

/// Opens the audit log of a workspace in a sheet.
pub fn open_audit<B: Audit>(
    backend: Rc<B>,
    workspace: ItemId,
    window: &mut Window,
    cx: &mut App,
) -> Entity<AuditPanel<B>> {
    use gpui_kit::component::WindowExt as _;
    let panel = cx.new(|cx| AuditPanel::new(backend, workspace, window, cx));
    let shown = panel.clone();
    // The sheet is a dialog named by its title, and takes focus.
    let sheet_focus = cx.focus_handle();
    let content_focus = sheet_focus.clone();
    window.open_sheet(
        cx,
        sheet_part(move |sheet, _, _| {
            dialog_sheet(
                sheet,
                tr("audit.title"),
                px(520.),
                &content_focus,
                shown.clone(),
            )
        }),
    );
    focus_sheet(&sheet_focus, window, cx);
    panel
}

/// The workspace menu's command that opens the selected workspace's audit
/// log.
pub fn audit_menu_item<H: super::workbench::Hooks + Audit>(
    workbench: &WeakEntity<super::workbench::Workbench<H>>,
) -> gpui_kit::component::menu::PopupMenuItem {
    let workbench = workbench.clone();
    gpui_kit::component::menu::PopupMenuItem::new(tr("audit.menu")).on_click(
        move |_, window, cx| {
            workbench
                .update(cx, |this, cx| {
                    if let Some(workspace) = this.workspace {
                        open_audit(this.backend.clone(), workspace, window, cx);
                    }
                })
                .ok();
        },
    )
}

/// The filter's choices: every item, then each resource the log names, by
/// title.
fn all_choices(log: Option<&AuditLog>) -> Vec<FilterChoice> {
    let mut choices = vec![FilterChoice {
        resource: None,
        title: tr("audit.filter_all"),
    }];
    let mut seen = std::collections::BTreeSet::new();
    for row in log.map(|log| log.rows.as_slice()).unwrap_or_default() {
        let Some(resource) = row.resource.as_deref().and_then(ItemId::decode) else {
            continue;
        };
        if seen.insert(resource) {
            choices.push(FilterChoice {
                resource: Some(resource),
                title: resource_title(row).into(),
            });
        }
    }
    choices[1..].sort_by_key(|choice| choice.title.to_lowercase());
    choices
}

fn resource_title(row: &AuditRow) -> String {
    match &row.title {
        Some(title) => display_title(title),
        None => tr("audit.unknown_document").to_string(),
    }
}

/// The sentence that describes an item.
pub fn describe(row: &AuditRow) -> String {
    let title = resource_title(row);
    let member = row
        .subject_name
        .clone()
        .unwrap_or_else(|| tr("audit.unknown_member").to_string());
    let role = row.role_name.as_deref().map_or_else(
        || tr("audit.unknown_role").to_string(),
        |name| crate::shared::panels::members::role_label(name).to_string(),
    );
    let key = match row.action {
        AuditKind::Created => "audit.created",
        AuditKind::Moved => "audit.moved",
        AuditKind::Renamed => "audit.renamed",
        AuditKind::Trashed => "audit.trashed",
        AuditKind::Restored => "audit.restored",
        AuditKind::Purged => "audit.purged",
        AuditKind::Published => "audit.published",
        AuditKind::Withdrew => "audit.withdrew",
        AuditKind::RestoredVersion => "audit.restored_version",
        AuditKind::CreatedWorkspace => "audit.created_workspace",
        AuditKind::AddedMember => "audit.added_member",
        AuditKind::ChangedMemberRole => "audit.changed_member_role",
        AuditKind::RemovedMember => "audit.removed_member",
        AuditKind::DefinedRole => "audit.defined_role",
        AuditKind::ChangedRole => "audit.changed_role",
        AuditKind::DeletedRole => "audit.deleted_role",
        AuditKind::CreatedShareLink => "audit.created_share_link",
        AuditKind::ChangedShareLink => "audit.changed_share_link",
        AuditKind::RevokedShareLink => "audit.revoked_share_link",
        AuditKind::ReplacedKeys => "audit.replaced_keys",
        AuditKind::RecordedAuditKey => "audit.recorded_audit_key",
        AuditKind::ChangedSettings => "audit.changed_settings",
        AuditKind::DeletedWorkspace => "audit.deleted_workspace",
        AuditKind::AddedDevice => "audit.added_device",
        AuditKind::RemovedDevice => "audit.removed_device",
        AuditKind::ReplacedIdentityKey => "audit.replaced_identity_key",
    };
    tr_with(
        key,
        &[("title", &title), ("member", &member), ("role", &role)],
    )
    .to_string()
}

/// Who performed an item's action.
pub fn actor(row: &AuditRow) -> String {
    match (&row.actor, &row.actor_name) {
        (None, _) => tr("audit.guest").to_string(),
        (Some(_), Some(name)) => name.clone(),
        (Some(_), None) => tr("audit.unknown_member").to_string(),
    }
}

impl<B: Audit> Render for AuditPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let border = cx.theme().border;
        let rows = self.rows();
        let unreadable = self.log.as_ref().map_or(0, |log| log.unreadable);
        let forbidden = self.log.as_ref().is_some_and(|log| !log.permitted);
        let filtered = self.filter.is_some();
        v_flex()
            .id("audit-panel")
            .themed(&panel_chain(false), cx)
            .test_support()
            .w_full()
            .gap_3()
            .child(Label::new(tr("audit.hint")).text_sm().text_color(muted))
            .when(forbidden, |this| {
                this.child(
                    div()
                        .id("audit-forbidden")
                        .test_support()
                        .text_color(muted)
                        .child(tr("audit.forbidden")),
                )
            })
            .when(self.log.is_some() && !forbidden, |this| {
                this.child(
                    Select::new(&self.filter_state)
                        .id("audit-filter")
                        .small()
                        .accessibility_label(tr("audit.filter")),
                )
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .id("audit-error")
                        .role(Role::Status)
                        .aria_label(error.clone())
                        .test_support()
                        .text_color(danger)
                        .child(error),
                )
            })
            .when(self.log.is_none() && self.error.is_none(), |this| {
                this.child(Label::new(tr("audit.loading")).text_color(muted))
            })
            .when(
                self.log.is_some() && !forbidden && rows.is_empty(),
                |this| {
                    this.child(
                        Label::new(if filtered {
                            tr("audit.empty_filtered")
                        } else {
                            tr("audit.empty")
                        })
                        .text_color(muted),
                    )
                },
            )
            .child(
                // The sheet scrolls the rows: a region of its own here
                // would have no height to fill.
                v_flex()
                    .id("audit-rows")
                    .children(rows.into_iter().map(|row| {
                        let id = SharedString::from(format!(
                            "audit-{}-{:?}-{}",
                            row.at,
                            row.action,
                            row.resource
                                .as_deref()
                                .or(row.subject.as_deref())
                                .unwrap_or("")
                        ));
                        v_flex()
                            .id(ElementId::Name(id))
                            .py_2()
                            .gap_0p5()
                            .border_b_1()
                            .border_color(border)
                            .child(div().text_sm().child(describe(row)))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(actor(row))
                                    .child(format_time(row.at))
                                    .when(!row.verified, |this| this.child(tr("audit.reported")))
                                    .when(!row.permitted, |this| {
                                        this.child(
                                            div()
                                                .text_color(danger)
                                                .child(tr("audit.not_permitted")),
                                        )
                                    }),
                            )
                    })),
            )
            .when(unreadable > 0, |this| {
                this.child(
                    Label::new(tr_with(
                        "audit.unreadable",
                        &[("entries", &count("count.entries", unreadable as usize))],
                    ))
                    .text_xs()
                    .text_color(muted),
                )
            })
    }
}

#[cfg(test)]
#[path = "audit_tests.rs"]
mod tests;
