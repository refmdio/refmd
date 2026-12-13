//! Device list management section for [`AccountPanel`]: pins the current
//! device first, supports search and access-level filtering when an account
//! has many devices, constrains tall lists to their own scroll region, and
//! collapses revoked devices by default.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::label::Label;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AccountPanel, DeviceFilter, device_title};
use crate::i18n::{tr, tr_with};
use crate::shared::manage::{DeviceItem, Manage};

/// Show the search and access-level filter bar once an account has at least
/// this many active devices.
const SEARCH_THRESHOLD: usize = 4;

/// Bound the active-device list height once it has at least this many rows so
/// large accounts never push the rest of the settings page out of reach.
const SCROLL_THRESHOLD: usize = 6;

pub(super) struct PartitionedDevices<'a> {
    /// Total non-revoked devices before search/access filtering.
    pub total_active: usize,
    /// Filtered active devices, with `this_device` pinned first, keeping each
    /// device's original index in `AccountPanel::devices`.
    pub active: Vec<(usize, &'a DeviceItem)>,
    /// Revoked devices matching the search query (hidden behind a disclosure
    /// by default).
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
        active,
        removed,
        total_removed,
    }
}

impl<B: Manage> AccountPanel<B> {
    pub(super) fn render_devices_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let query = self.device_search.read(cx).value().to_string();
        let filter_active = !query.trim().is_empty() || self.device_filter != DeviceFilter::All;
        let partitioned = partition_devices(&self.devices, &query, self.device_filter);
        let show_toolbar = partitioned.total_active >= SEARCH_THRESHOLD || filter_active;
        let scroll_active = partitioned.active.len() >= SCROLL_THRESHOLD;

        let active_rows: Vec<AnyElement> = partitioned
            .active
            .iter()
            .enumerate()
            .map(|(row_pos, (orig_index, device))| {
                self.render_device_row(*orig_index, device, row_pos > 0, cx)
            })
            .collect();

        let removed_rows: Vec<AnyElement> = if self.show_removed_devices {
            partitioned
                .removed
                .iter()
                .enumerate()
                .map(|(row_pos, (orig_index, device))| {
                    self.render_device_row(*orig_index, device, row_pos > 0, cx)
                })
                .collect()
        } else {
            Vec::new()
        };

        let this = cx.entity().downgrade();
        let active_count_badge = tr_with(
            "account.active_devices_count",
            &[("count", &partitioned.total_active.to_string())],
        );

        v_flex()
            .id("account-devices-section")
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            // Header: section title + active count + quiet global sign-out action.
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .pt_4()
                    .pb_3()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(crate::shared::workbench::section_heading(
                                "heading-account-devices",
                                tr("account.devices"),
                            ))
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(theme.secondary)
                                    .text_xs()
                                    .text_color(theme.secondary_foreground)
                                    .child(active_count_badge),
                            ),
                    )
                    .when(self.backend.can_sign_out_everywhere(), |el| {
                        el.child(
                            Button::new("sign-out-all-devices")
                                .outline()
                                .small()
                                .label(tr("account.sign_out_all_ellipsis"))
                                .loading(self.signing_out)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.confirm_sign_out_everywhere(window, cx)
                                })),
                        )
                    }),
            )
            // Search & access filter toolbar when managing many devices.
            .when(show_toolbar, |el| {
                let this = this.clone();
                el.child(
                    h_flex()
                        .w_full()
                        .px_4()
                        .pb_3()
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
                        .child(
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
                        ),
                )
            })
            // Inline workflows right below the header so they stay immediately
            // visible even when the account has many devices.
            .when_some(self.removing.clone(), |el, device| {
                el.child(
                    div()
                        .w_full()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(self.render_removing(&device, cx)),
                )
            })
            .when_some(self.changing.clone(), |el, device| {
                el.child(
                    div()
                        .w_full()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(self.render_changing(&device, cx)),
                )
            })
            .when_some(
                self.removed
                    .clone()
                    .filter(|_| self.backend.can_sign_out_everywhere()),
                |el, name| {
                    el.child(
                        div()
                            .w_full()
                            .px_4()
                            .py_3()
                            .border_t_1()
                            .border_color(theme.border)
                            .child(self.render_removed(&name, cx)),
                    )
                },
            )
            // Active devices list (bounded scroll region when tall).
            .child(if active_rows.is_empty() && filter_active {
                h_flex()
                    .w_full()
                    .px_4()
                    .py_4()
                    .border_t_1()
                    .border_color(theme.border)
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
                                this.device_search
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            } else {
                v_flex()
                    .id("active-devices-list")
                    .w_full()
                    .border_t_1()
                    .border_color(theme.border)
                    .when(scroll_active, |list| {
                        list.max_h(rems(20.)).overflow_y_scroll()
                    })
                    .children(active_rows)
                    .into_any_element()
            })
            // Revoked devices collapsed behind a disclosure row so historical
            // entries never bury active devices.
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
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            h_flex().w_full().px_2().py_1p5().child(
                                Button::new("toggle-removed-devices")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(chevron).xsmall())
                                    .label(count_label)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_removed_devices = !this.show_removed_devices;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .when(self.show_removed_devices, |section| {
                            section.child(
                                v_flex()
                                    .id("removed-devices-list")
                                    .w_full()
                                    .border_t_1()
                                    .border_color(theme.border)
                                    .when(removed_rows.len() >= SCROLL_THRESHOLD, |list| {
                                        list.max_h(rems(14.)).overflow_y_scroll()
                                    })
                                    .children(removed_rows),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    fn render_device_row(
        &self,
        orig_index: usize,
        device: &DeviceItem,
        top_border: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let detail = match (device.revoked, device.full) {
            (true, _) => tr("account.removed"),
            (false, true) => tr("account.full_access"),
            (false, false) => tr("account.limited_access"),
        };
        let removable = !device.this_device && !device.revoked;
        let changeable = removable && !device.full && self.is_full();
        let target = device.clone();
        let changed = device.device;
        let short = crate::shared::text::short_id(&device.device.0);

        h_flex()
            .id(("device", orig_index))
            .w_full()
            .px_4()
            .py_2p5()
            .gap_3()
            .items_center()
            .flex_wrap()
            .when(top_border, |row| {
                row.border_t_1().border_color(theme.border)
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_40()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .when(device.revoked, |el| el.text_color(muted))
                                    .child(device_title(device)),
                            )
                            .when(device.this_device, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.secondary)
                                        .text_xs()
                                        .text_color(theme.secondary_foreground)
                                        .child(tr("account.this_device")),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .text_color(muted)
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(short),
                            )
                            .child("·")
                            .child(detail),
                    ),
            )
            .when(changeable || removable, |row| {
                row.child(
                    h_flex()
                        .gap_1()
                        .flex_none()
                        .when(changeable, |actions| {
                            actions.child(
                                Button::new(("change-device-workspaces", orig_index))
                                    .ghost()
                                    .small()
                                    .label(tr("account.change_workspaces"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_changing(changed, cx)
                                    })),
                            )
                        })
                        .when(removable, |actions| {
                            actions.child(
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
            })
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
        assert_eq!(p.total_removed, 1);
        let active_indices: Vec<usize> = p.active.iter().map(|(i, _)| *i).collect();
        assert_eq!(active_indices, vec![2, 1, 3]);
        assert_eq!(p.removed.len(), 1);
        assert_eq!(p.removed[0].0, 0);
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
