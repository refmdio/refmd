//! Adding a device to the account (key hierarchy, section 2.5): the seven
//! emoji that the new device and the account's full devices show, drawn from
//! bundled images so that every platform and theme shows the same pictures,
//! and the prompt with which a full device approves or denies a request.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{EnrollmentAccess, Manage};
use crate::shared::model::{EnrollmentPromptItem, ItemId, WorkspaceItem};
use crate::shared::theme_parts::{
    PinnedSans as _, SafeButton, SafeTone, protected_surface, safe_button, safe_colors, safe_text,
};

/// The images of the emoji, in the order of the list of the wire format
/// (section 5.1): Noto Emoji, under the Apache License 2.0
/// (`assets/emoji/LICENSE`).
const IMAGES: [&[u8]; 64] = [
    include_bytes!("../../../assets/emoji/dog.svg"),
    include_bytes!("../../../assets/emoji/cat.svg"),
    include_bytes!("../../../assets/emoji/lion.svg"),
    include_bytes!("../../../assets/emoji/horse.svg"),
    include_bytes!("../../../assets/emoji/unicorn.svg"),
    include_bytes!("../../../assets/emoji/pig.svg"),
    include_bytes!("../../../assets/emoji/elephant.svg"),
    include_bytes!("../../../assets/emoji/rabbit.svg"),
    include_bytes!("../../../assets/emoji/panda.svg"),
    include_bytes!("../../../assets/emoji/rooster.svg"),
    include_bytes!("../../../assets/emoji/penguin.svg"),
    include_bytes!("../../../assets/emoji/turtle.svg"),
    include_bytes!("../../../assets/emoji/fish.svg"),
    include_bytes!("../../../assets/emoji/octopus.svg"),
    include_bytes!("../../../assets/emoji/butterfly.svg"),
    include_bytes!("../../../assets/emoji/flower.svg"),
    include_bytes!("../../../assets/emoji/tree.svg"),
    include_bytes!("../../../assets/emoji/cactus.svg"),
    include_bytes!("../../../assets/emoji/mushroom.svg"),
    include_bytes!("../../../assets/emoji/globe.svg"),
    include_bytes!("../../../assets/emoji/moon.svg"),
    include_bytes!("../../../assets/emoji/cloud.svg"),
    include_bytes!("../../../assets/emoji/fire.svg"),
    include_bytes!("../../../assets/emoji/banana.svg"),
    include_bytes!("../../../assets/emoji/apple.svg"),
    include_bytes!("../../../assets/emoji/strawberry.svg"),
    include_bytes!("../../../assets/emoji/corn.svg"),
    include_bytes!("../../../assets/emoji/pizza.svg"),
    include_bytes!("../../../assets/emoji/cake.svg"),
    include_bytes!("../../../assets/emoji/heart.svg"),
    include_bytes!("../../../assets/emoji/smiley.svg"),
    include_bytes!("../../../assets/emoji/robot.svg"),
    include_bytes!("../../../assets/emoji/hat.svg"),
    include_bytes!("../../../assets/emoji/glasses.svg"),
    include_bytes!("../../../assets/emoji/spanner.svg"),
    include_bytes!("../../../assets/emoji/santa.svg"),
    include_bytes!("../../../assets/emoji/thumbs_up.svg"),
    include_bytes!("../../../assets/emoji/umbrella.svg"),
    include_bytes!("../../../assets/emoji/hourglass.svg"),
    include_bytes!("../../../assets/emoji/clock.svg"),
    include_bytes!("../../../assets/emoji/gift.svg"),
    include_bytes!("../../../assets/emoji/light_bulb.svg"),
    include_bytes!("../../../assets/emoji/book.svg"),
    include_bytes!("../../../assets/emoji/pencil.svg"),
    include_bytes!("../../../assets/emoji/paperclip.svg"),
    include_bytes!("../../../assets/emoji/scissors.svg"),
    include_bytes!("../../../assets/emoji/lock.svg"),
    include_bytes!("../../../assets/emoji/key.svg"),
    include_bytes!("../../../assets/emoji/hammer.svg"),
    include_bytes!("../../../assets/emoji/telephone.svg"),
    include_bytes!("../../../assets/emoji/flag.svg"),
    include_bytes!("../../../assets/emoji/train.svg"),
    include_bytes!("../../../assets/emoji/bicycle.svg"),
    include_bytes!("../../../assets/emoji/aeroplane.svg"),
    include_bytes!("../../../assets/emoji/rocket.svg"),
    include_bytes!("../../../assets/emoji/trophy.svg"),
    include_bytes!("../../../assets/emoji/ball.svg"),
    include_bytes!("../../../assets/emoji/guitar.svg"),
    include_bytes!("../../../assets/emoji/trumpet.svg"),
    include_bytes!("../../../assets/emoji/bell.svg"),
    include_bytes!("../../../assets/emoji/anchor.svg"),
    include_bytes!("../../../assets/emoji/headphones.svg"),
    include_bytes!("../../../assets/emoji/folder.svg"),
    include_bytes!("../../../assets/emoji/pin.svg"),
];

/// The names of the emoji, in the same order, as the keys of their
/// translations.
const NAMES: [&str; 64] = [
    "dog",
    "cat",
    "lion",
    "horse",
    "unicorn",
    "pig",
    "elephant",
    "rabbit",
    "panda",
    "rooster",
    "penguin",
    "turtle",
    "fish",
    "octopus",
    "butterfly",
    "flower",
    "tree",
    "cactus",
    "mushroom",
    "globe",
    "moon",
    "cloud",
    "fire",
    "banana",
    "apple",
    "strawberry",
    "corn",
    "pizza",
    "cake",
    "heart",
    "smiley",
    "robot",
    "hat",
    "glasses",
    "spanner",
    "santa",
    "thumbs_up",
    "umbrella",
    "hourglass",
    "clock",
    "gift",
    "light_bulb",
    "book",
    "pencil",
    "paperclip",
    "scissors",
    "lock",
    "key",
    "hammer",
    "telephone",
    "flag",
    "train",
    "bicycle",
    "aeroplane",
    "rocket",
    "trophy",
    "ball",
    "guitar",
    "trumpet",
    "bell",
    "anchor",
    "headphones",
    "folder",
    "pin",
];

thread_local! {
    static DECODED: RefCell<Vec<Option<Arc<Image>>>> = RefCell::new(vec![None; 64]);
}

/// The image of the emoji with index `index`.
pub fn emoji_image(index: u8) -> Arc<Image> {
    let index = usize::from(index % 64);
    DECODED.with(|decoded| {
        decoded.borrow_mut()[index]
            .get_or_insert_with(|| {
                Arc::new(Image::from_bytes(ImageFormat::Svg, IMAGES[index].to_vec()))
            })
            .clone()
    })
}

/// The name of the emoji with index `index`, in the interface's language.
pub fn emoji_name(index: u8) -> SharedString {
    tr(&format!(
        "enrollment.emoji.{}",
        NAMES[usize::from(index % 64)]
    ))
}

/// The seven emoji to compare, each with its name: a protected part (themes
/// section 8), since it decides whether a device joins the account. The row
/// is a Tab stop, focused when it appears, so that a screen reader reads the
/// seven names in order and `description`, what to do with them; each emoji
/// is its own node too.
pub fn emoji_row(
    id: &'static str,
    emoji: &[u8; 7],
    overlay: bool,
    description: SharedString,
    focus: &FocusHandle,
    cx: &App,
) -> AnyElement {
    let names: Vec<SharedString> = emoji.iter().map(|index| emoji_name(*index)).collect();
    let ring = cx.theme().ring;
    protected_surface(overlay, cx)
        .id(id)
        .role(Role::Group)
        .aria_label(SharedString::from(names.join(", ")))
        .aria_description(description)
        .test_support()
        .track_focus(focus)
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .focus_visible(move |style| style.border_color(ring))
        // One row of seven, on both devices alike, so that the order is
        // compared at a glance: the cells share the row's width, and their
        // tops align however their names wrap.
        .child(
            h_flex().justify_center().items_start().gap_1().children(
                emoji
                    .iter()
                    .zip(names)
                    .enumerate()
                    .map(|(position, (index, name))| {
                        v_flex()
                            .id(("enrollment-emoji-cell", position))
                            .role(Role::Image)
                            .aria_label(name.clone())
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .max_w(px(72.))
                            .items_center()
                            .gap_1()
                            .child(img(emoji_image(*index)).size(px(40.)))
                            // The cell is the name's node; the text is drawn
                            // only, in the safe colors and pinned face.
                            .child(
                                div()
                                    .text_color(safe_colors(cx).popover_foreground)
                                    .pinned_sans()
                                    .text_xs()
                                    .text_center()
                                    .child(name),
                            )
                    }),
            ),
        )
        .into_any_element()
}

/// The title of a new device's screen: its level-one heading.
pub fn screen_heading(id: &'static str, text: SharedString) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(text.clone())
        .test_support()
        .child(
            gpui_kit::component::label::Label::new(text)
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD),
        )
}

/// What a new device's screen tells about its request as it changes, for a
/// screen reader to announce while focus is on the screen's main control.
pub fn progress_announcement(
    id: &'static str,
    text: SharedString,
) -> gpui_kit::component::live_region::LiveRegion {
    gpui_kit::component::live_region::LiveRegion::new(id, text)
}

pub enum PromptEvent {
    /// The request was approved or denied, or is no longer open.
    Done,
    /// Every device was signed out; this one must sign in again.
    SignedOutEverywhere,
}

/// A request to join the account, on a full device: the seven emoji to
/// compare with the new device, what the new device may do, and approval or
/// denial. After a denial it offers to sign out every device, since a request
/// the user did not make means that someone else has their sign-in.
pub struct EnrollmentPromptView<B: Manage> {
    backend: Rc<B>,
    prompt: EnrollmentPromptItem,
    workspaces: Vec<WorkspaceItem>,
    limited: bool,
    chosen: BTreeSet<ItemId>,
    edit: bool,
    denied: bool,
    busy: bool,
    error: Option<SharedString>,
    /// The emoji's place in the Tab order, which takes focus when the
    /// prompt opens or shows another request.
    pub emoji_focus: FocusHandle,
}

impl<B: Manage> EventEmitter<PromptEvent> for EnrollmentPromptView<B> {}

impl<B: Manage> EnrollmentPromptView<B> {
    pub fn new(
        backend: Rc<B>,
        prompt: EnrollmentPromptItem,
        workspaces: Vec<WorkspaceItem>,
        emoji_focus: FocusHandle,
    ) -> Self {
        Self {
            backend,
            prompt,
            workspaces,
            emoji_focus,
            limited: false,
            chosen: BTreeSet::new(),
            edit: false,
            denied: false,
            busy: false,
            error: None,
        }
    }

    pub fn request(&self) -> &str {
        &self.prompt.request
    }

    /// Shows another request in place of this one, as when the new device
    /// asked again: what was chosen for the earlier one does not carry over.
    pub fn show(&mut self, prompt: EnrollmentPromptItem, cx: &mut Context<Self>) {
        self.prompt = prompt;
        self.limited = false;
        self.chosen.clear();
        self.edit = false;
        self.busy = false;
        self.error = None;
        cx.notify();
    }

    /// Updates the workspace choices shown for limited-access approval once
    /// the workbench finishes loading its workspace list.
    pub fn set_workspaces(&mut self, workspaces: Vec<WorkspaceItem>, cx: &mut Context<Self>) {
        self.workspaces = workspaces;
        cx.notify();
    }

    pub fn denied(&self) -> bool {
        self.denied
    }

    /// Approves the request with the access chosen, after the user saw the
    /// same emoji on the new device.
    pub fn approve(&mut self, cx: &mut Context<Self>) {
        let access = if self.limited {
            if self.chosen.is_empty() {
                self.error = Some(tr("account.choose_workspaces"));
                cx.notify();
                return;
            }
            EnrollmentAccess::Limited {
                workspaces: self.chosen.iter().copied().collect(),
                edit: self.edit,
            }
        } else {
            EnrollmentAccess::Full
        };
        self.busy = true;
        cx.notify();
        let request = self.prompt.request.clone();
        let reply = self
            .backend
            .approve_enrollment(request.clone(), self.prompt.emoji, access);
        settle(self, cx, reply, move |this, result, cx| {
            if this.prompt.request != request {
                return;
            }
            this.busy = false;
            match result {
                Ok(()) => cx.emit(PromptEvent::Done),
                Err(error) => this.error = Some(error.into()),
            }
            cx.notify();
        });
    }

    /// Denies the request: it closes on every device and the new device is
    /// told.
    pub fn deny(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let request = self.prompt.request.clone();
        let reply = self.backend.deny_enrollment(request.clone());
        settle(self, cx, reply, move |this, result, cx| {
            if this.prompt.request != request {
                return;
            }
            this.busy = false;
            match result {
                Ok(()) => this.denied = true,
                Err(error) => this.error = Some(error.into()),
            }
            cx.notify();
        });
    }

    fn sign_out_everywhere(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let reply = self.backend.sign_out_everywhere();
        settle(self, cx, reply, |this, result, cx| {
            this.busy = false;
            match result {
                Ok(()) => cx.emit(PromptEvent::SignedOutEverywhere),
                Err(error) => this.error = Some(error.into()),
            }
            cx.notify();
        });
    }

    fn render_access(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::shared::workbench::segmented;
        v_flex()
            .gap_2()
            // A segmented choice, as elsewhere, on the protected surface's
            // own colors.
            .child(
                h_flex().child(
                    segmented("access-choice", tr("enrollment.access"), cx)
                        .bg(crate::shared::theme_parts::safe_colors(cx).muted)
                        .child(
                            safe_segment(
                                "access-full",
                                tr("account.full_access_choice"),
                                !self.limited,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.limited = false;
                                cx.notify();
                            })),
                        )
                        .child(
                            safe_segment(
                                "access-limited",
                                tr("account.limited_access_choice"),
                                self.limited,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.limited = true;
                                cx.notify();
                            })),
                        ),
                ),
            )
            .child(
                safe_text(
                    if self.limited {
                        tr("account.limited_hint")
                    } else {
                        tr("account.full_hint")
                    },
                    SafeTone::Muted,
                    cx,
                )
                .text_sm(),
            )
            .when(self.limited, |this| {
                this.children(
                    self.workspaces
                        .iter()
                        .enumerate()
                        .map(|(index, workspace)| {
                            let id = workspace.workspace;
                            let name = crate::shared::workbench::workspace_display_name(
                                workspace,
                                &self.workspaces,
                            );
                            Checkbox::new(("limited-workspace", index))
                                .label(name)
                                .checked(self.chosen.contains(&id))
                                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                    if *checked {
                                        this.chosen.insert(id);
                                    } else {
                                        this.chosen.remove(&id);
                                    }
                                    cx.notify();
                                }))
                        }),
                )
                .child(
                    Checkbox::new("limited-edit")
                        .label(tr("account.can_edit"))
                        .checked(self.edit)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.edit = *checked;
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    fn render_denied(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_3()
            .child(safe_text(
                tr("enrollment.denied_hint"),
                SafeTone::Normal,
                cx,
            ))
            .child(safe_text(tr("enrollment.sign_in_methods_hint"), SafeTone::Muted, cx).text_sm())
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        safe_button(Button::new("enrollment-close"), SafeButton::Secondary, cx)
                            .label(tr("common.close"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PromptEvent::Done))),
                    )
                    .when(self.backend.can_sign_out_everywhere(), |this| {
                        this.child(
                            safe_button(
                                Button::new("enrollment-sign-out-all"),
                                SafeButton::Danger,
                                cx,
                            )
                            .label(tr("account.sign_out_all"))
                            .loading(self.busy)
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.sign_out_everywhere(cx))),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl<B: Manage> Render for EnrollmentPromptView<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = if self.denied {
            self.render_denied(cx)
        } else {
            let description = if self.prompt.description.trim().is_empty() {
                tr("enrollment.no_description")
            } else {
                SharedString::from(self.prompt.description.clone())
            };
            v_flex()
                .gap_3()
                .child(
                    safe_text(
                        tr_with(
                            "enrollment.stated",
                            &[
                                ("description", &description),
                                ("time", &time_of(self.prompt.stored)),
                            ],
                        ),
                        SafeTone::Muted,
                        cx,
                    )
                    .text_sm(),
                )
                .child(safe_text(
                    tr("enrollment.check_emoji"),
                    SafeTone::Normal,
                    cx,
                ))
                .child(emoji_row(
                    "enrollment-emoji",
                    &self.prompt.emoji,
                    true,
                    tr("enrollment.check_emoji"),
                    &self.emoji_focus,
                    cx,
                ))
                .child(self.render_access(cx))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            safe_button(Button::new("enrollment-deny"), SafeButton::Danger, cx)
                                .label(tr("enrollment.deny"))
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| this.deny(cx))),
                        )
                        .child(
                            safe_button(Button::new("enrollment-approve"), SafeButton::Primary, cx)
                                .label(tr("enrollment.approve"))
                                .loading(self.busy)
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| this.approve(cx))),
                        ),
                )
                .into_any_element()
        };
        protected_surface(true, cx)
            .child(body)
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .id("enrollment-error")
                        .role(Role::Status)
                        .aria_label(error.clone())
                        .test_support()
                        .child(safe_text(error, SafeTone::Danger, cx)),
                )
            })
    }
}

/// The time the server stored a request, as hours and minutes in UTC.
fn time_of(stored: u64) -> String {
    let minutes = stored / 60_000;
    format!("{:02}:{:02} UTC", (minutes / 60) % 24, minutes % 60)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    #[test]
    fn the_emoji_follow_the_list_of_the_wire_format() {
        let names: Vec<&str> = refmd_protocol::account::ENROLLMENT_EMOJI
            .iter()
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(names, super::NAMES);
        for (index, name) in super::NAMES.iter().enumerate() {
            let key = format!("enrollment.emoji.{name}");
            for language in ["en", "ja"] {
                let text = rust_i18n::t!(&key, locale = language);
                assert_ne!(text, key, "{language} names emoji {index}");
            }
            let image = std::str::from_utf8(super::IMAGES[index]).unwrap();
            assert!(image.contains("<svg"), "{name} is an SVG image");
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod row_tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Pixels, Render,
        Styled as _, TestAppContext, Window, WindowOptions, div, px,
    };

    /// The emoji row in a narrow space, as on a new device's screen.
    struct Row(gpui_kit::FocusHandle);

    impl Render for Row {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            // Short and long names: "Cat" and "Elephant", which wraps.
            div().w(px(300.)).child(super::emoji_row(
                "row",
                &[1, 6, 1, 4, 1, 6, 1],
                false,
                gpui_kit::SharedString::default(),
                &self.0,
                cx,
            ))
        }
    }

    /// The seven emoji stay one row, their tops aligned, when some names
    /// wrap and others don't.
    #[gpui_kit::test]
    fn the_emoji_stay_one_row_with_aligned_tops(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, _) = {
            crate::shared::open_test_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| Row(cx.focus_handle()))
            })
            .expect("open test window")
        };
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let cells: Vec<Bounds<Pixels>> = (0..7usize)
                .map(|position| window.find(("enrollment-emoji-cell", position)).bounds())
                .collect();
            let heights: Vec<Pixels> = cells.iter().map(|cell| cell.size.height).collect();
            assert!(
                heights.iter().any(|height| *height != heights[0]),
                "{heights:?}"
            );
            assert!(
                cells.iter().all(|cell| cell.origin.y == cells[0].origin.y),
                "{cells:?}"
            );
            assert!(
                cells
                    .windows(2)
                    .all(|pair| pair[0].origin.x < pair[1].origin.x)
            );
        })
        .unwrap();
    }
}

/// A choice of a segmented control on this protected screen, in its
/// protected colors.
fn safe_segment(
    id: &'static str,
    label: SharedString,
    selected: bool,
    cx: &App,
) -> gpui_kit::component::button::Button {
    let colors = crate::shared::theme_parts::safe_colors(cx);
    crate::shared::workbench::segment(id, label, selected, cx)
        .text_color(colors.foreground)
        .when(selected, |this| this.bg(colors.background))
}

/// Client-agnostic view of the enrollment progress for [`render_enroll_screen`].
pub enum EnrollProgress {
    Waiting { offline: bool, online: Option<u32> },
    Compare([u8; 7]),
    Enrolled,
    Declined,
    Expired,
}

/// Click callback stored in [`EnrollHandlers`].
pub type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Callbacks wired from desktop or web `EnrollView` into [`render_enroll_screen`].
pub struct EnrollHandlers {
    pub on_ask_again: ClickHandler,
    pub on_back: ClickHandler,
    pub on_restore: ClickHandler,
    pub on_offer_reset: ClickHandler,
    pub on_cancel: ClickHandler,
    pub on_use_recovery_key: ClickHandler,
}

/// Props passed to [`render_enroll_screen`] by desktop or web `EnrollView`.
pub struct EnrollScreenProps<'a> {
    pub title: SharedString,
    pub hint: SharedString,
    pub added_label: SharedString,
    pub offline_label: SharedString,
    pub progress: EnrollProgress,
    pub main_focus: &'a FocusHandle,
    pub recovery_input: &'a Entity<gpui_kit::component::input::InputState>,
    pub using_recovery_key: bool,
    pub restoring: bool,
    pub error: Option<SharedString>,
    pub reset: Option<Entity<crate::shared::account_reset::ResetForm>>,
}

/// Shared enrollment / recovery-key screen used by both desktop and web clients.
pub fn render_enroll_screen(
    props: EnrollScreenProps<'_>,
    handlers: EnrollHandlers,
    cx: &App,
) -> AnyElement {
    let EnrollScreenProps {
        title,
        hint,
        added_label,
        offline_label,
        progress,
        main_focus,
        recovery_input,
        using_recovery_key,
        restoring,
        error,
        reset,
    } = props;
    use gpui_kit::component::input::Input;
    use gpui_kit::component::label::Label;

    let muted = cx.theme().muted_foreground;
    let is_waiting = matches!(progress, EnrollProgress::Waiting { .. });
    let progress_el: AnyElement = match progress {
        EnrollProgress::Compare(emoji) => v_flex()
            .gap_3()
            .child(safe_text(
                tr("enrollment.compare_here"),
                SafeTone::Normal,
                cx,
            ))
            .child(emoji_row(
                "enrollment-emoji",
                &emoji,
                false,
                tr("enrollment.compare_here"),
                main_focus,
                cx,
            ))
            .into_any_element(),
        EnrollProgress::Enrolled => v_flex()
            .w_56()
            .max_w_full()
            .items_center()
            .gap_3()
            .child(Label::new(added_label.clone()))
            .child(
                gpui_kit::component::progress::Progress::new("enroll-opening-progress")
                    .small()
                    .loading(true)
                    .accessibility_label(added_label),
            )
            .into_any_element(),
        EnrollProgress::Declined => v_flex()
            .gap_2()
            .child(Label::new(tr("enrollment.declined")).text_color(muted))
            .child(
                h_flex().child(
                    Button::new("ask-again")
                        .track_focus(main_focus)
                        .label(tr("enrollment.ask_again"))
                        .on_click(handlers.on_ask_again),
                ),
            )
            .into_any_element(),
        EnrollProgress::Expired => v_flex()
            .gap_2()
            .child(Label::new(tr("enrollment.expired")).text_color(muted))
            .child(
                h_flex().child(
                    Button::new("ask-again")
                        .track_focus(main_focus)
                        .label(tr("enrollment.ask_again"))
                        .on_click(handlers.on_ask_again),
                ),
            )
            .into_any_element(),
        EnrollProgress::Waiting { offline, online } => {
            let text = match (offline, online) {
                (true, _) => offline_label,
                (_, Some(0)) => tr("enrollment.none_online"),
                (_, Some(count)) => tr_with("enrollment.online", &[("count", &count.to_string())]),
                (_, None) => tr("enrollment.waiting"),
            };
            progress_announcement("enroll-progress", text)
                .text_color(muted)
                .into_any_element()
        }
    };

    let recovery = v_flex()
        .gap_2()
        .child(Label::new(tr("common.recovery_key")))
        .child(
            Input::new(recovery_input)
                .id("recovery-key-input")
                .aria_label(tr("common.recovery_key")),
        )
        .when_some(error, |this, error| {
            this.child(
                div()
                    .id("enroll-error")
                    .role(Role::Status)
                    .aria_label(error.clone())
                    .test_support()
                    .text_color(cx.theme().danger)
                    .child(error),
            )
        })
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("back-to-device")
                        .ghost()
                        .label(tr("common.back"))
                        .on_click(handlers.on_back),
                )
                .child(
                    Button::new("restore-account")
                        .primary()
                        .label(tr("enroll.restore"))
                        .loading(restoring)
                        .on_click(handlers.on_restore),
                ),
        )
        .child(
            h_flex().child(
                Button::new("lost-everything")
                    .ghost()
                    .label(tr("reset.lost_everything"))
                    .on_click(handlers.on_offer_reset),
            ),
        );

    let waiting = v_flex().gap_4().child(progress_el).child(
        h_flex()
            .justify_between()
            .child(
                Button::new("cancel-enrollment")
                    .ghost()
                    .label(tr("common.cancel"))
                    .on_click(handlers.on_cancel),
            )
            .child(
                Button::new("use-recovery-key")
                    .when(is_waiting, |button| button.track_focus(main_focus))
                    .label(tr("enroll.use_recovery_key"))
                    .on_click(handlers.on_use_recovery_key),
            ),
    );

    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .bg(cx.theme().background)
        .text_color(cx.theme().foreground)
        .child(
            v_flex()
                .w(px(460.))
                .max_w_full()
                .p_6()
                .gap_4()
                .child(screen_heading("enroll-heading", title))
                .child(Label::new(hint).text_color(muted))
                .map(|this| {
                    if let Some(reset) = reset {
                        this.child(reset)
                    } else if using_recovery_key {
                        this.child(recovery)
                    } else {
                        this.child(waiting)
                    }
                }),
        )
        .into_any_element()
}
