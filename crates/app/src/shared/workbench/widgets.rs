//! Shared screen-reader announcements and reusable workbench UI primitives.

use super::*;

/// The message a notification showed last, and how many have been shown,
/// for the live region that announces them (WCAG 4.1.3).
#[derive(Default)]
struct Announcement(SharedString, u64);

impl Global for Announcement {}

/// Shows a message in a notification and announces it to assistive
/// technology, which GPUI Kit's notifications do not do themselves.
pub fn notify(window: &mut Window, message: impl Into<SharedString>, cx: &mut App) {
    let message = message.into();
    window.push_notification(message.clone(), cx);
    let shown = cx.try_global::<Announcement>().map_or(0, |last| last.1) + 1;
    cx.set_global(Announcement(message, shown));
}

/// Clears the last live-region announcement (on sign-out or account switch).
pub fn clear_announcement(cx: &mut App) {
    let shown = cx.try_global::<Announcement>().map_or(0, |last| last.1) + 1;
    cx.set_global(Announcement(SharedString::default(), shown));
}

/// Clears all per-session GPUI global state (appearance, language sync
/// callback, attachment/link handlers, and live-region announcement) on
/// sign-out or account switch so nothing from the previous account leaks.
pub fn clear_session_globals(window: &mut Window, cx: &mut App) {
    window.set_window_title("RefMD");
    crate::shared::appearance::Appearance::reset_to_default(Some(window), cx);
    crate::shared::tabs::reset_zoom(cx);
    crate::shared::attachments::clear_handlers(window, cx);
    crate::shared::links::clear_handlers(window, cx);
    crate::shared::links::clear_image_cache();
    crate::shared::plugins::view::clear_caches();
    crate::shared::properties::reset_enabled(cx);
    clear_announcement(cx);
}

/// The live region that announces the last notification; each one has its
/// own node, so that a message shown again is announced again.
pub fn announcer(cx: &App) -> AnyElement {
    let (text, shown) = cx
        .try_global::<Announcement>()
        .map(|last| (last.0.clone(), last.1))
        .unwrap_or_default();
    // Before the first notification there is nothing to announce, and no
    // empty status for a reader to meet.
    if text.is_empty() {
        return div().into_any_element();
    }
    gpui_kit::component::live_region::LiveRegion::new(
        ElementId::NamedInteger("announcement".into(), shown),
        text,
    )
    .absolute()
    .size_0()
    .overflow_hidden()
    .into_any_element()
}

/// A row of a list the user picks from, such as search results or members:
/// a quiet full-width button whose content starts at the leading edge, with
/// an optional icon and a muted detail at the trailing edge. Its accessible
/// name carries both texts.
pub fn list_row(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    detail: Option<SharedString>,
    cx: &App,
) -> Button {
    let label: SharedString = label.into();
    let name: SharedString = match &detail {
        Some(detail) => format!("{label}, {detail}").into(),
        None => label.clone(),
    };
    let muted = cx.theme().muted_foreground;
    Button::new(id)
        .ghost()
        .w_full()
        .accessibility_label(name)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .items_center()
                .when_some(icon, |this, icon| {
                    this.child(Icon::new(icon).small().text_color(muted))
                })
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when_some(detail, |this, detail| {
                    this.child(div().flex_none().text_xs().text_color(muted).child(detail))
                }),
        )
}

/// A column of [`list_row`]s in a page or dialog, whose fills reach past
/// the column's edges by the rows' padding, so that the rows' text lines up
/// with the headings and fields above them.
pub fn list_rows() -> Div {
    v_flex().mx(rems(-0.625))
}

/// A segmented control: a group of mutually exclusive choices drawn as one
/// track, such as the language or the appearance, or a pane's view. Add
/// the choices with [`segment`].
/// The choice of the interface's language: a menu of the system's language
/// and each language the clients are translated into, which grows as
/// translations are added. `choose` takes `None` for the system's.
pub fn language_menu(
    current: Option<crate::i18n::Language>,
    choose: impl Fn(Option<crate::i18n::Language>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    use crate::i18n::Language;
    use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
    let name = |choice: Option<Language>| match choice {
        Some(language) => SharedString::from(language.name()),
        None => tr("language.system"),
    };
    let choose = std::rc::Rc::new(choose);
    Button::new("language-choice")
        .small()
        .outline()
        .label(name(current))
        .dropdown_caret(true)
        .accessibility_label(tr_with("language.choice", &[("name", &name(current))]))
        .dropdown_menu(move |menu, _, _| {
            let options = std::iter::once(None).chain(Language::all().into_iter().map(Some));
            let mut menu = menu.scrollable(true).max_h(px(420.));
            for (index, choice) in options.enumerate() {
                let choose = choose.clone();
                menu = menu.item(
                    PopupMenuItem::new(name(choice))
                        .checked(choice == current)
                        .on_click(move |_, window, cx| choose(choice, window, cx)),
                );
                if index == 0 {
                    menu = menu.separator();
                }
            }
            menu
        })
}

pub fn segmented(id: impl Into<ElementId>, label: SharedString, cx: &App) -> Stateful<Div> {
    h_flex()
        .id(id)
        .role(Role::Group)
        .aria_label(label)
        .flex_wrap()
        .gap_0p5()
        .p_0p5()
        .rounded(cx.theme().radius)
        .bg(cx.theme().muted)
}

/// One choice of a [`segmented`] control: the chosen one raised on the
/// page's background, as a segmented tab is, which reads in every theme.
pub fn segment(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &App,
) -> Button {
    use gpui_kit::component::Selectable as _;
    Button::new(id)
        .ghost()
        .small()
        .label(label.into())
        .selected(selected)
        .toggled(selected)
        .when(selected, |this| {
            this.bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .shadow_xs()
        })
}

/// A segmented tab bar built directly on [`gpui_kit::base::Tabs`] /
/// [`gpui_kit::base::Tab`].
///
/// Unlike `gpui_component::tab::TabBar::segmented()`, this never combines
/// `rounded` + `overflow_hidden` on the same element, avoiding `gpui-fast`'s
/// `Rgba32Float` rounded-clip mask layer that discards tab labels in browser
/// WebGPU/WebGL2 renderers.
pub fn segmented_tabs(
    id: &'static str,
    labels: Vec<SharedString>,
    selected_index: usize,
    fill: bool,
    small: bool,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> gpui_kit::base::Tabs {
    let theme = cx.theme();
    let bar_radius = if small { theme.radius } else { theme.radius_lg };
    let inner_radius = (bar_radius - px(2.)).max(px(0.));
    let height = if small { rems(1.375) } else { rems(1.75) };
    let ring = theme.ring;
    let active_bg = theme.background;
    let active_fg = theme.tab_active_foreground;
    let normal_fg = theme.tab_foreground;
    let count = labels.len();
    let on_select = std::rc::Rc::new(on_select);

    gpui_kit::base::Tabs::new(id)
        .flex()
        .flex_row()
        .items_center()
        .when(fill, |this| this.w_full())
        .gap_0p5()
        .p_0p5()
        .rounded(bar_radius)
        .bg(theme.tab_bar_segmented)
        .children(labels.into_iter().enumerate().map(|(ix, label)| {
            let selected = ix == selected_index;
            let on_select = on_select.clone();
            gpui_kit::base::Tab::new((id, ix))
                .selected(selected)
                .set_position(ix + 1, count)
                .accessibility_label(label.clone())
                .when(fill, |this| this.flex_1().min_w_0())
                .h(height)
                .when(small, |this| this.px_2().text_xs())
                .when(!small, |this| this.px_3().text_sm())
                .rounded(inner_radius)
                .cursor_pointer()
                .text_color(if selected { active_fg } else { normal_fg })
                .when(selected, |this| this.bg(active_bg).shadow_xs())
                .hover(move |this| {
                    if selected {
                        this
                    } else {
                        this.text_color(active_fg)
                    }
                })
                .focus_visible(move |style| {
                    style.shadow(vec![gpui_kit::BoxShadow {
                        color: ring,
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(2.),
                        inset: true,
                    }])
                })
                .on_click(move |_, window, cx| on_select(ix, window, cx))
                .child(
                    // Clipping stays on an unrounded inner div (matching
                    // `Button`'s label wrapper) so `rounded` and
                    // `overflow_hidden` never meet on the same element.
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(label),
                )
        }))
}

/// The heading of a section of a panel, sheet, or screen, which assistive
/// technology lists and navigates by (WCAG 1.3.1, 2.4.6).
pub fn section_heading(id: &'static str, text: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(text.clone())
        .font_weight(FontWeight::SEMIBOLD)
        .child(Label::new(text))
}
