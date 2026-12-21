//! Device and session management for [`AccountPanel`]: shows a single
//! compact, non-resident summary on the Account page and opens one unified
//! protected dialog for managing enrolled devices, browser/OAuth sessions, and
//! removed-device history.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::label::Label;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AccountPanel, DeviceFilter, device_title};
use crate::i18n::{tr, tr_with};
use crate::shared::manage::{DeviceItem, Manage};
use crate::shared::settings_view::clamp_dialog_width;
use crate::shared::theme_parts::{protected_dialog, protected_surface};

/// Show the search bar inside the Devices dialog once an account has at least
/// this many active devices and sessions combined.
const SEARCH_THRESHOLD: usize = 4;

pub(super) struct PartitionedDevices<'a> {
    /// Total non-revoked devices before search/access filtering.
    pub total_active: usize,
    /// Whether active devices contain both full-access and limited-access
    /// entries, making the access-level filter meaningful.
    pub has_mixed_access: bool,
    /// Filtered active devices, with `this_device` pinned first, keeping each
    /// device's original index in `AccountPanel::devices`.
    pub active: Vec<(usize, &'a DeviceItem)>,
    /// Revoked devices matching the search query (collapsed by default).
    pub removed: Vec<(usize, &'a DeviceItem)>,
    /// Total revoked devices before search filtering.
    pub total_removed: usize,
}

pub(super) fn partition_devices<'a>(
    devices: &'a [DeviceItem],
    query: &str,
    filter: DeviceFilter,
) -> PartitionedDevices<'a> {
    let needle = query.trim().to_ascii_lowercase();
    let matches_query = |device: &DeviceItem| {
        if needle.is_empty() {
            return true;
        }
        let title = device_title(device).to_ascii_lowercase();
        let short = crate::shared::text::short_id(&device.device.0).to_ascii_lowercase();
        title.contains(&needle) || short.contains(&needle)
    };

    let mut total_active = 0usize;
    let mut total_removed = 0usize;
    let mut has_full = false;
    let mut has_limited = false;
    let mut active = Vec::new();
    let mut removed = Vec::new();

    for (index, device) in devices.iter().enumerate() {
        if device.revoked {
            total_removed += 1;
            if matches_query(device) {
                removed.push((index, device));
            }
            continue;
        }
        total_active += 1;
        if device.full {
            has_full = true;
        } else {
            has_limited = true;
        }
        let matches_access = match filter {
            DeviceFilter::All => true,
            DeviceFilter::Full => device.full,
            DeviceFilter::Limited => !device.full,
        };
        if matches_access && matches_query(device) {
            active.push((index, device));
        }
    }

    // Keep the current device pinned at the top while preserving server order
    // for all other devices.
    active.sort_by_key(|(_, device)| !device.this_device);

    PartitionedDevices {
        total_active,
        has_mixed_access: has_full && has_limited,
        active,
        removed,
        total_removed,
    }
}

/// Modal dialog that renders enrolled devices and active browser/OAuth
/// sessions together for an [`AccountPanel`].
struct DevicesDialog<B: Manage> {
    panel: Entity<AccountPanel<B>>,
    _subscription: Subscription,
}

impl<B: Manage> DevicesDialog<B> {
    fn new(panel: Entity<AccountPanel<B>>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&panel, |_, _, cx| cx.notify());
        Self {
            panel,
            _subscription: subscription,
        }
    }
}

impl<B: Manage> Render for DevicesDialog<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list_max_h = (window.viewport_size().height - px(280.)).clamp(px(200.), px(440.));
        self.panel.update(cx, |panel, cx| {
            panel.render_devices_dialog_body(list_max_h, cx)
        })
    }
}

impl<B: Manage> AccountPanel<B> {
    /// Opens the dedicated protected dialog for managing account devices and
    /// active browser/OAuth sessions.
    pub(super) fn open_devices_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh(cx);
        let panel = cx.entity();
        let dialog_view = cx.new(|cx| DevicesDialog::new(panel, cx));
        window.open_dialog(
            cx,
            protected_dialog(move |dialog, window, _| {
                dialog
                    .title(tr("account.devices"))
                    .w(clamp_dialog_width(px(560.), window))
                    .centered()
                    .on_ok(|_, _, _| false)
                    .child(dialog_view.clone())
            }),
        );
    }

    /// Compact, non-resident Devices summary rendered on the Account page.
    pub(super) fn render_devices_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let active_count = self.devices.iter().filter(|d| !d.revoked).count();
        let session_count = self.sessions.len();
        let count_summary = if session_count > 0 {
            tr_with(
                "account.devices_summary_with_sessions",
                &[
                    ("active", &active_count.to_string()),
                    ("sessions", &session_count.to_string()),
                ],
            )
        } else {
            tr_with(
                "account.active_devices_count",
                &[("count", &active_count.to_string())],
            )
        };
        let current_summary = self
            .devices
            .iter()
            .find(|d| d.this_device && !d.revoked)
            .map(|device| {
                let name = device_title(device);
                let short = crate::shared::text::short_id(&device.device.0);
                tr_with(
                    "account.this_device_summary",
                    &[("name", &name), ("short", &short)],
                )
            });

        v_flex()
            .id("account-devices-section")
            .w_full()
            .gap_2()
            .child(crate::shared::workbench::section_heading(
                "heading-account-devices",
                tr("account.devices"),
            ))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(160.))
                            .gap_0p5()
                            .child(Label::new(count_summary).text_sm())
                            .when_some(current_summary, |col, summary| {
                                col.child(Label::new(summary).text_xs().text_color(muted))
                            }),
                    )
                    .child(
                        Button::new("manage-devices")
                            .outline()
                            .small()
                            .label(tr("account.manage_devices"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_devices_dialog(window, cx)
                            })),
                    ),
            )
            .when(self.backend.can_sign_out_everywhere(), |this| {
                this.child(
                    h_flex().child(
                        Button::new("sign-out-all-devices")
                            .label(tr("account.sign_out_all_ellipsis"))
                            .loading(self.signing_out)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_sign_out_everywhere(window, cx)
                            })),
                    ),
                )
            })
            .into_any_element()
    }

    /// Unified device and session management view rendered inside
    /// [`DevicesDialog`].
    fn render_devices_dialog_body(&self, list_max_h: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let query = self.device_search.read(cx).value().to_string();
        let filter_active = !query.trim().is_empty() || self.device_filter != DeviceFilter::All;
        let partitioned = partition_devices(&self.devices, &query, self.device_filter);
        let show_toolbar =
            partitioned.total_active + self.sessions.len() >= SEARCH_THRESHOLD || filter_active;
        let show_access_filter =
            partitioned.has_mixed_access || self.device_filter != DeviceFilter::All;

        let active_rows: Vec<AnyElement> = partitioned
            .active
            .iter()
            .map(|(orig_index, device)| self.render_device_row(*orig_index, device, cx))
            .collect();

        let removed_rows: Vec<AnyElement> = if self.show_removed_devices {
            partitioned
                .removed
                .iter()
                .map(|(orig_index, device)| self.render_device_row(*orig_index, device, cx))
                .collect()
        } else {
            Vec::new()
        };

        let session_rows = if self.device_filter == DeviceFilter::All {
            self.render_session_rows(&query, cx)
        } else {
            Vec::new()
        };
        let show_sessions = !session_rows.is_empty() || self.session_status.is_some();

        let this = cx.entity().downgrade();

        protected_surface(true, cx)
            .id("devices-dialog-body")
            .w_full()
            .child(
                v_flex()
                    .w_full()
                    .gap_3()
                    .when(show_toolbar, |el| {
                        let this = this.clone();
                        el.child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .flex_wrap()
                                .child(
                                    div().flex_1().min_w_40().child(
                                        Input::new(&self.device_search)
                                            .id("device-search")
                                            .small()
                                            .cleanable(true)
                                            .prefix(Icon::new(IconName::Search).small())
                                            .aria_label(tr("account.search_devices")),
                                    ),
                                )
                                .when(show_access_filter, |row| {
                                    row.child(
                                        TabBar::new("device-filter")
                                            .segmented()
                                            .small()
                                            .selected_index(match self.device_filter {
                                                DeviceFilter::All => 0,
                                                DeviceFilter::Full => 1,
                                                DeviceFilter::Limited => 2,
                                            })
                                            .on_click(move |index: &usize, _, cx| {
                                                let next = match *index {
                                                    1 => DeviceFilter::Full,
                                                    2 => DeviceFilter::Limited,
                                                    _ => DeviceFilter::All,
                                                };
                                                this.update(cx, |this, cx| {
                                                    this.device_filter = next;
                                                    cx.notify();
                                                })
                                                .ok();
                                            })
                                            .child(Tab::new().label(tr("account.filter_all")))
                                            .child(Tab::new().label(tr("account.filter_full")))
                                            .child(Tab::new().label(tr("account.filter_limited"))),
                                    )
                                }),
                        )
                    })
                    // Inline workflows stay pinned above the scrollable list.
                    .when_some(self.removing.clone(), |this, device| {
                        this.child(self.render_removing(&device, cx))
                    })
                    .when_some(self.changing.clone(), |this, device| {
                        this.child(self.render_changing(&device, cx))
                    })
                    .when_some(
                        self.removed
                            .clone()
                            .filter(|_| self.backend.can_sign_out_everywhere()),
                        |this, name| this.child(self.render_removed(&name, cx)),
                    )
                    // Scrollable unified devices + sessions region.
                    .child(
                        v_flex()
                            .id("devices-dialog-scroll")
                            .w_full()
                            .max_h(list_max_h)
                            .overflow_y_scroll()
                            .gap_3()
                            .child(
                                if active_rows.is_empty()
                                    && session_rows.is_empty()
                                    && filter_active
                                {
                                    h_flex()
                                        .w_full()
                                        .py_3()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            Label::new(tr("account.no_matching_devices"))
                                                .text_sm()
                                                .text_color(muted),
                                        )
                                        .child(
                                            Button::new("clear-device-filter")
                                                .ghost()
                                                .small()
                                                .label(tr("account.clear_device_filter"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.device_filter = DeviceFilter::All;
                                                    this.device_search.update(cx, |input, cx| {
                                                        input.set_value("", window, cx)
                                                    });
                                                    cx.notify();
                                                })),
                                        )
                                        .into_any_element()
                                } else {
                                    v_flex()
                                        .id("active-devices-list")
                                        .w_full()
                                        .gap_1()
                                        .children(active_rows)
                                        .into_any_element()
                                },
                            )
                            .when(show_sessions, |el| {
                                el.child(
                                    v_flex()
                                        .id("account-sessions-section")
                                        .w_full()
                                        .pt_3()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .gap_1()
                                        .child(crate::shared::workbench::section_heading(
                                            "heading-account-sessions",
                                            tr("sessions.section"),
                                        ))
                                        .children(session_rows)
                                        .when_some(
                                            self.session_status.clone(),
                                            |this, (msg, err)| {
                                                this.child(Label::new(msg).text_sm().text_color(
                                                    if err { theme.danger } else { muted },
                                                ))
                                            },
                                        ),
                                )
                            })
                            .when(partitioned.total_removed > 0, |el| {
                                let count_label = tr_with(
                                    "account.removed_devices_toggle",
                                    &[("count", &partitioned.total_removed.to_string())],
                                );
                                let chevron = if self.show_removed_devices {
                                    Lucide::ChevronDown
                                } else {
                                    Lucide::ChevronRight
                                };
                                el.child(
                                    v_flex()
                                        .w_full()
                                        .pt_2()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .gap_1()
                                        .child(
                                            h_flex().child(
                                                Button::new("toggle-removed-devices")
                                                    .ghost()
                                                    .small()
                                                    .icon(Icon::new(chevron).xsmall())
                                                    .label(count_label)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.show_removed_devices =
                                                            !this.show_removed_devices;
                                                        cx.notify();
                                                    })),
                                            ),
                                        )
                                        .when(self.show_removed_devices, |section| {
                                            section.child(
                                                v_flex()
                                                    .id("removed-devices-list")
                                                    .w_full()
                                                    .gap_1()
                                                    .children(removed_rows),
                                            )
                                        }),
                                )
                            }),
                    )
                    .when_some(self.error.clone(), |this, error| {
                        this.child(Label::new(error).text_sm().text_color(theme.danger))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .pt_1()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("devices-dialog-close")
                                    .small()
                                    .label(tr("common.close"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.removing = None;
                                        this.changing = None;
                                        this.error = None;
                                        window.close_dialog(cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_device_row(
        &self,
        orig_index: usize,
        device: &DeviceItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let detail = match (device.revoked, device.full) {
            (true, _) => tr("account.removed"),
            (false, true) => tr("account.full_access"),
            (false, false) => tr("account.limited_access"),
        };
        let removable = !device.this_device && !device.revoked;
        let changeable = removable && !device.full && self.is_full();
        let target = device.clone();
        let changed = device.device;
        // The name on one line, with the short identifier and the access below
        // it; the actions move to a line of their own when the dialog is narrow.
        let short = crate::shared::text::short_id(&device.device.0);
        let secondary = if device.this_device {
            format!("{} · {short} · {detail}", tr("account.this_device"))
        } else {
            format!("{short} · {detail}")
        };
        let actions = h_flex().gap_1().flex_none();

        h_flex()
            .id(("device", orig_index))
            .flex_wrap()
            .gap_2()
            .py_1()
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(160.))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(
                                Label::new(device_title(device))
                                    .text_sm()
                                    .when(device.revoked, |label| label.text_color(muted)),
                            ),
                    )
                    .child(Label::new(secondary).text_sm().text_color(muted)),
            )
            .child(
                actions
                    .when(changeable, |this| {
                        this.child(
                            Button::new(("change-device-workspaces", orig_index))
                                .ghost()
                                .small()
                                .label(tr("account.change_workspaces"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.start_changing(changed, cx)
                                })),
                        )
                    })
                    .when(removable, |this| {
                        this.child(
                            Button::new(("remove-device", orig_index))
                                .ghost()
                                .small()
                                .label(tr("common.remove"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.removing = Some(target.clone());
                                    this.error = None;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{DeviceFilter, partition_devices};
    use crate::shared::manage::DeviceItem;
    use crate::shared::model::ItemId;

    fn make_device(
        byte: u8,
        name: Option<&str>,
        full: bool,
        this_device: bool,
        revoked: bool,
    ) -> DeviceItem {
        DeviceItem {
            device: ItemId([byte; 16]),
            name: name.map(str::to_owned),
            full,
            this_device,
            revoked,
            scope: Vec::new(),
            edit: full,
        }
    }

    #[test]
    fn pins_this_device_first_separates_revoked_and_preserves_original_indices() {
        let devices = vec![
            make_device(1, Some("Old Laptop"), true, false, true),
            make_device(2, Some("CLI Bot"), false, false, false),
            make_device(3, Some("Workstation"), true, true, false),
            make_device(4, Some("Tablet"), true, false, false),
        ];

        let p = partition_devices(&devices, "", DeviceFilter::All);
        assert_eq!(p.total_active, 3);
        assert!(p.has_mixed_access);
        assert_eq!(p.total_removed, 1);
        let active_indices: Vec<usize> = p.active.iter().map(|(i, _)| *i).collect();
        assert_eq!(active_indices, vec![2, 1, 3]);
        assert_eq!(p.removed.len(), 1);
        assert_eq!(p.removed[0].0, 0);
    }

    #[test]
    fn detects_uniform_access_levels() {
        let devices = vec![
            make_device(1, Some("Laptop"), true, true, false),
            make_device(2, Some("Desktop"), true, false, false),
            make_device(3, Some("Removed Limited"), false, false, true),
        ];

        let p = partition_devices(&devices, "", DeviceFilter::All);
        assert_eq!(p.total_active, 2);
        assert!(!p.has_mixed_access);
    }

    #[test]
    fn filters_active_devices_by_access_and_name_or_short_id() {
        let devices = vec![
            make_device(1, Some("MacBook Pro"), true, true, false),
            make_device(2, Some("CI Runner"), false, false, false),
            make_device(3, Some("Desktop Linux"), true, false, false),
        ];

        let limited = partition_devices(&devices, "", DeviceFilter::Limited);
        assert_eq!(limited.total_active, 3);
        assert_eq!(limited.active.len(), 1);
        assert_eq!(limited.active[0].0, 1);

        let by_name = partition_devices(&devices, "linux", DeviceFilter::All);
        assert_eq!(by_name.active.len(), 1);
        assert_eq!(by_name.active[0].0, 2);

        let short = crate::shared::text::short_id(&devices[1].device.0);
        let by_id = partition_devices(&devices, &short, DeviceFilter::All);
        assert_eq!(by_id.active.len(), 1);
        assert_eq!(by_id.active[0].0, 1);
    }
}
