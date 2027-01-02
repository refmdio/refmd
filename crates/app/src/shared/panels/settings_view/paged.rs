use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::shared::theme_parts::{
    dialog_part_then, protect_controls, protected_surface, release_protected_page,
};

pub(crate) type Content = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;
type LazyContent = Box<dyn FnOnce(&mut Window, &mut App) -> Content>;

enum PageBody {
    Ready(Content),
    Lazy(LazyContent),
}

/// Text that resolves on each render, so dialogs like Settings reflect a
/// language change immediately without closing and reopening.
#[derive(Clone)]
pub enum DynamicText {
    Static(SharedString),
    Key(&'static str),
    Dynamic(Rc<dyn Fn() -> SharedString>),
}

impl DynamicText {
    pub fn key(key: &'static str) -> Self {
        Self::Key(key)
    }

    pub fn dynamic(f: impl Fn() -> SharedString + 'static) -> Self {
        Self::Dynamic(Rc::new(f))
    }

    pub fn resolve(&self) -> SharedString {
        match self {
            Self::Static(text) => text.clone(),
            Self::Key(key) => crate::i18n::tr(key),
            Self::Dynamic(f) => f(),
        }
    }
}

impl From<SharedString> for DynamicText {
    fn from(value: SharedString) -> Self {
        Self::Static(value)
    }
}

impl From<&'static str> for DynamicText {
    fn from(value: &'static str) -> Self {
        Self::Static(SharedString::from(value))
    }
}

impl From<String> for DynamicText {
    fn from(value: String) -> Self {
        Self::Static(SharedString::from(value))
    }
}

/// A page of a dialog of pages, such as the settings.
#[derive(Clone)]
pub struct SettingsPage {
    pub id: SharedString,
    pub icon: Icon,
    pub label: DynamicText,
    /// Optional sidebar section heading rendered above a group of pages
    /// (for example, plugin settings panels below the built-in pages).
    section: Option<DynamicText>,
    /// Whether the page is drawn as a protected surface (themes section 8),
    /// as the account's and the plugins' permissions are.
    protected: bool,
    body: Rc<RefCell<PageBody>>,
}

impl SettingsPage {
    pub fn new(
        id: impl Into<SharedString>,
        icon: impl Into<Icon>,
        label: impl Into<DynamicText>,
        content: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            icon: icon.into(),
            label: label.into(),
            section: None,
            protected: false,
            body: Rc::new(RefCell::new(PageBody::Ready(Rc::new(content)))),
        }
    }

    /// A page whose content builder runs only when the page is first shown.
    pub fn lazy(
        id: impl Into<SharedString>,
        icon: impl Into<Icon>,
        label: impl Into<DynamicText>,
        build: impl FnOnce(&mut Window, &mut App) -> Content + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            icon: icon.into(),
            label: label.into(),
            section: None,
            protected: false,
            body: Rc::new(RefCell::new(PageBody::Lazy(Box::new(build)))),
        }
    }

    /// A page whose view entity is constructed only when the page is first shown.
    pub fn lazy_view<V: Into<AnyView>>(
        id: impl Into<SharedString>,
        icon: impl Into<Icon>,
        label: impl Into<DynamicText>,
        build: impl FnOnce(&mut Window, &mut App) -> V + 'static,
    ) -> Self {
        Self::lazy(id, icon, label, move |window, cx| {
            let view: AnyView = build(window, cx).into();
            Rc::new(move |_, _| view.clone().into_any_element())
        })
    }

    /// Places this page under a sidebar section heading in [`PagedView`].
    pub fn in_section(mut self, section: impl Into<DynamicText>) -> Self {
        self.section = Some(section.into());
        self
    }

    /// Draws the page as a protected surface, in the theme's colors raised
    /// to the minimum contrast while it is shown.
    pub fn protected(mut self) -> Self {
        self.protected = true;
        self
    }

    /// A page that shows one view.
    pub fn view(
        id: impl Into<SharedString>,
        icon: impl Into<Icon>,
        label: impl Into<DynamicText>,
        view: impl Into<AnyView>,
    ) -> Self {
        let view: AnyView = view.into();
        Self::new(id, icon, label, move |_, _| view.clone().into_any_element())
    }

    /// Wraps this page's rendered content without forcing lazy pages to
    /// materialize eagerly.
    pub(super) fn wrap(&mut self, wrapper: impl FnOnce(Content) -> Content + 'static) {
        let placeholder: Content = Rc::new(|_, _| div().into_any_element());
        let prev = std::mem::replace(&mut *self.body.borrow_mut(), PageBody::Ready(placeholder));
        let next = match prev {
            PageBody::Ready(inner) => PageBody::Ready(wrapper(inner)),
            PageBody::Lazy(build) => {
                PageBody::Lazy(Box::new(move |window, cx| wrapper(build(window, cx))))
            }
        };
        *self.body.borrow_mut() = next;
    }

    /// Materializes a lazy page on first access and returns its cached [`Content`].
    pub(crate) fn materialize(&self, window: &mut Window, cx: &mut App) -> Content {
        if let PageBody::Ready(content) = &*self.body.borrow() {
            return content.clone();
        }
        let placeholder: Content = Rc::new(|_, _| div().into_any_element());
        let prev = std::mem::replace(&mut *self.body.borrow_mut(), PageBody::Ready(placeholder));
        match prev {
            PageBody::Ready(content) => {
                *self.body.borrow_mut() = PageBody::Ready(content.clone());
                content
            }
            PageBody::Lazy(build) => {
                let content = build(window, cx);
                *self.body.borrow_mut() = PageBody::Ready(content.clone());
                content
            }
        }
    }
}

/// A setting: its name and what it does at the start, its control at the
/// end.
pub fn setting_row(
    name: impl Into<SharedString>,
    description: Option<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> AnyElement {
    h_flex()
        .w_full()
        .flex_wrap()
        .gap_x_4()
        .gap_y_2()
        .items_center()
        .justify_between()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().text_sm().child(name.into()))
                .when_some(description, |this, description| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(description),
                    )
                }),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}

/// Clamps a preferred dialog width so it never overflows narrow mobile viewports.
pub fn clamp_dialog_width(preferred: Pixels, window: &Window) -> Pixels {
    let viewport = window.viewport_size().width;
    let margin = if viewport < px(640.) {
        px(16.)
    } else {
        px(24.)
    };
    preferred.min((viewport - margin).max(px(280.)))
}

/// The pages of a dialog and the one shown.
pub struct PagedView {
    /// What the list of pages is named, and the heading above it, if any.
    label: DynamicText,
    group: Option<DynamicText>,
    pages: Vec<SettingsPage>,
    selected: usize,
    /// In narrow (mobile) viewports, whether the page list is shown instead of
    /// the selected page's detail view.
    mobile_list: bool,
    focus: FocusHandle,
}

impl PagedView {
    pub fn new(
        label: impl Into<DynamicText>,
        group: Option<DynamicText>,
        pages: Vec<SettingsPage>,
        selected: usize,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = Self {
            label: label.into(),
            group,
            selected: selected.min(pages.len().saturating_sub(1)),
            pages,
            mobile_list: selected == 0,
            focus: cx.focus_handle().tab_stop(true),
        };
        if view
            .pages
            .get(view.selected)
            .is_some_and(|page| page.protected)
        {
            protect_controls(cx);
        }
        view
    }

    #[cfg(feature = "perf-harness")]
    pub fn page_ids(&self) -> Vec<SharedString> {
        self.pages.iter().map(|p| p.id.clone()).collect()
    }

    /// Shows the page at `index`, raising the theme's colors while a
    /// protected page is shown and restoring them when it gives way.
    fn show(&mut self, index: usize, cx: &mut Context<Self>) {
        let was = self
            .pages
            .get(self.selected)
            .is_some_and(|page| page.protected);
        self.selected = index.min(self.pages.len().saturating_sub(1));
        self.mobile_list = false;
        let is = self
            .pages
            .get(self.selected)
            .is_some_and(|page| page.protected);
        if is {
            protect_controls(cx);
        } else if was {
            release_protected_page(cx);
        }
        cx.notify();
    }

    /// The page shown, by its id.
    pub fn selected(&self) -> Option<&str> {
        self.pages.get(self.selected).map(|page| page.id.as_ref())
    }

    /// Shows a page, by its id. Returns `true` if a matching page exists.
    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        if let Some(index) = self.pages.iter().position(|page| page.id.as_ref() == id) {
            self.show(index, cx);
            true
        } else {
            false
        }
    }
}

/// The width of the list of pages, in rem.
const NAV: f32 = 14.0625;

impl Render for PagedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let count = self.pages.len();
        let selected = self.selected;
        let page = self.pages.get(selected).cloned();
        let narrow = window.viewport_size().width < px(680.);
        let height = if narrow {
            (window.viewport_size().height - px(140.)).clamp(px(300.), px(720.))
        } else {
            (window.viewport_size().height - px(200.)).clamp(px(320.), px(720.))
        };
        let nav_label = self.label.resolve();
        let nav = v_flex()
            .id("settings-pages")
            .role(Role::TabList)
            .aria_label(nav_label.clone())
            .test_support()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let step: isize = match event.keystroke.key.as_str() {
                    "down" => 1,
                    "up" => -1,
                    _ => return,
                };
                cx.stop_propagation();
                let next = (this.selected as isize + step).clamp(0, count as isize - 1);
                this.show(next as usize, cx);
            }))
            .when(!narrow, |this| {
                this.w(rems(NAV))
                    .flex_none()
                    .border_r_1()
                    .border_color(theme.border)
            })
            .when(narrow, |this| this.w_full())
            .h_full()
            .overflow_y_scroll()
            .px_2()
            .py_3()
            .gap_0p5()
            .when_some(
                self.group.as_ref().map(DynamicText::resolve),
                |this, group| {
                    this.child(
                        div()
                            .px_2()
                            .pb_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(group),
                    )
                },
            )
            .children({
                let mut items: Vec<AnyElement> = Vec::with_capacity(self.pages.len());
                let mut current_section: Option<SharedString> = None;
                for (index, page) in self.pages.iter().enumerate() {
                    if let Some(section) = page.section.as_ref().map(DynamicText::resolve)
                        && current_section.as_ref() != Some(&section)
                    {
                        current_section = Some(section.clone());
                        items.push(
                            div()
                                .pt_3()
                                .px_2()
                                .pb_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(section)
                                .into_any_element(),
                        );
                    }
                    let on = index == selected;
                    let page_label = page.label.resolve();
                    items.push(
                        div()
                            .id(("settings-page", index))
                            .role(Role::Tab)
                            .aria_label(page_label.clone())
                            .aria_selected(on)
                            .test_support()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(narrow, |this| this.h(px(42.)))
                            .when(!narrow, |this| this.h(rems(1.6875)))
                            .px_2()
                            .rounded(rems(0.5))
                            .text_size(rems(0.875))
                            // The shown page and the one under the pointer are
                            // tinted with the text's color.
                            .when(on, |this| this.bg(theme.foreground.opacity(0.067)))
                            .when(!on, |this| {
                                this.hover(|this| this.bg(theme.foreground.opacity(0.067)))
                            })
                            .child(page.icon.clone().small().text_color(theme.muted_foreground))
                            .child(div().flex_1().min_w_0().truncate().child(page_label))
                            .on_click(cx.listener(move |this, _, _, cx| this.show(index, cx)))
                            .into_any_element(),
                    );
                }
                items
            });
        let show_content = !narrow || !self.mobile_list;
        let content = show_content.then_some(page).flatten().map(|page| {
            let page_content = page.materialize(window, cx);
            let page_label = page.label.resolve();
            let back_button = narrow.then(|| {
                Button::new("settings-mobile-back")
                    .ghost()
                    .icon(gpui_kit::assets::IconName::ChevronLeft)
                    .label(nav_label.clone())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mobile_list = true;
                        cx.notify();
                    }))
            });
            let column = v_flex()
                .id("settings-content")
                .role(Role::TabPanel)
                .aria_label(page_label.clone())
                .test_support()
                .size_full()
                .overflow_y_scroll()
                .when(!narrow, |this| this.px_8().py_6())
                .when(narrow, |this| this.px_4().py_4())
                .gap_4()
                .when_some(back_button, |this, btn| this.child(btn))
                .child(
                    div()
                        .id("settings-heading")
                        .role(Role::Heading)
                        .aria_level(2)
                        .test_support()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(page_label),
                )
                .child(page_content(window, cx));
            // A protected page is protected as a whole, heading and all, in
            // the colors of the dialog's surface raised to the minimum
            // contrast, so that it shows no box of other colors within the
            // dialog.
            let pane = if page.protected {
                protected_surface(false, cx).id("protected-page")
            } else {
                div().id("page")
            };
            pane.test_support()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(column)
        });
        if narrow {
            let body: AnyElement = if self.mobile_list {
                nav.into_any_element()
            } else {
                content
                    .map(|c| c.into_any_element())
                    .unwrap_or_else(|| nav.into_any_element())
            };
            return div().id("settings").w_full().h(height).child(body);
        }
        h_flex()
            .id("settings")
            .w_full()
            .h(height)
            .child(nav)
            .children(content)
    }
}

/// Opens a dialog of pages titled `title`, at the page `page` when it is
/// one of them, and gives its list of pages focus.
pub fn open_paged_dialog(
    title: impl Into<DynamicText>,
    group: Option<DynamicText>,
    pages: Vec<SettingsPage>,
    page: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<PagedView> {
    let title: DynamicText = title.into();
    let selected = page
        .and_then(|page| pages.iter().position(|candidate| candidate.id == page))
        .unwrap_or(0);
    let view = cx.new(|cx| PagedView::new(title.clone(), group, pages, selected, cx));
    let shown = view.clone();
    let width = cx.theme().font_size * 56.25;
    window.open_dialog(
        cx,
        dialog_part_then(
            move |dialog, window, _| {
                let width = width.min(window.viewport_size().width - px(48.));
                // In the middle of the window, which a fixed offset from its
                // top left only in windows of the dialog's own height. It has
                // nothing to confirm: Enter in one of its fields, which
                // reaches the dialog after the field, leaves it open.
                dialog
                    .title(title.resolve())
                    .w(width)
                    .centered()
                    .on_ok(|_, _, _| false)
            },
            // The list and the page reach the dialog's sides, past the
            // padding its title keeps, so that each is inset evenly on both
            // of its sides and the page scrolls at the dialog's edge.
            move |mut dialog, window, _| {
                let (base, rem) = (window.text_style().font_size, window.rem_size());
                let padding = &gpui_kit::Styled::style(&mut dialog).padding;
                let side = |length: Option<DefiniteLength>| {
                    length.map_or(px(16.), |length| length.to_pixels(base, rem))
                };
                let (left, right) = (side(padding.left), side(padding.right));
                dialog.child(div().ml(-left).mr(-right).child(shown.clone()))
            },
        ),
    );
    let focus = view.read(cx).focus.clone();
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
    view
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, InteractiveElement as _, IntoElement as _, TestAppContext,
        WindowBounds, WindowOptions, div, point, px, size,
    };

    use super::{PagedView, SettingsPage};

    #[gpui_kit::test]
    fn lazy_pages_materialize_once_on_first_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let built_a = Rc::new(Cell::new(0usize));
        let built_b = Rc::new(Cell::new(0usize));
        let counter_a = built_a.clone();
        let counter_b = built_b.clone();

        let (handle, paged) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(960.), px(640.)),
                ))),
                ..Default::default()
            },
            cx,
            move |_, cx| {
                let pages = vec![
                    SettingsPage::lazy(
                        "first",
                        gpui_kit::assets::IconName::Settings,
                        "First",
                        move |_, _| {
                            counter_a.set(counter_a.get() + 1);
                            Rc::new(|_, _| div().id("first-body").into_any_element())
                        },
                    ),
                    SettingsPage::lazy(
                        "second",
                        gpui_kit::assets::IconName::Puzzle,
                        "Second",
                        move |_, _| {
                            counter_b.set(counter_b.get() + 1);
                            Rc::new(|_, _| div().id("second-body").into_any_element())
                        },
                    ),
                ];
                cx.new(|cx| PagedView::new("Settings", None, pages, 0, cx))
            },
        )
        .expect("open window");

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(built_a.get(), 1);
        assert_eq!(built_b.get(), 0, "hidden lazy page must not materialize");

        cx.update_window(handle, |_, window, cx| {
            assert!(paged.update(cx, |pv, cx| pv.select("second", cx)));
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(built_a.get(), 1);
        assert_eq!(built_b.get(), 1);

        // Revisiting pages reuses the cached content without rebuilding.
        cx.update_window(handle, |_, window, cx| {
            assert!(paged.update(cx, |pv, cx| pv.select("first", cx)));
            window.render_frame(cx);
            assert!(paged.update(cx, |pv, cx| pv.select("second", cx)));
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(built_a.get(), 1);
        assert_eq!(built_b.get(), 1);
    }

    #[test]
    fn dynamic_text_follows_active_locale() {
        let label = super::DynamicText::key("settings.appearance");
        crate::i18n::apply(crate::i18n::Language::from_tag("en"), None);
        let en = label.resolve();
        crate::i18n::apply(crate::i18n::Language::from_tag("ja"), None);
        let ja = label.resolve();
        crate::i18n::apply(crate::i18n::Language::from_tag("en"), None);
        assert_ne!(en, ja);
        assert_eq!(en, "Appearance");
    }
}
