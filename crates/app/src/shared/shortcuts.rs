//! The keyboard shortcut settings: every command with its shortcut, which the
//! user records anew, removes, or resets; a shortcut another command uses is
//! moved only after the user confirms.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::commands::{self, Command, Keymap, assignable};
use super::workbench::{Hooks, Workbench};
use crate::i18n::{tr, tr_with};

pub struct ShortcutsView<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    keymap: Keymap,
    /// The command whose new shortcut the next keystroke sets.
    recording: Option<Command>,
    message: Option<SharedString>,
    /// A recorded shortcut that another command uses: the command, the
    /// shortcut, and the other command.
    conflict: Option<(Command, String, Command)>,
}

impl<B: Hooks> ShortcutsView<B> {
    pub fn new(workbench: WeakEntity<Workbench<B>>, keymap: Keymap, _: &mut Context<Self>) -> Self {
        Self {
            workbench,
            keymap,
            recording: None,
            message: None,
            conflict: None,
        }
    }

    pub fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub fn message(&self) -> Option<&SharedString> {
        self.message.as_ref()
    }

    /// Waits for the next keystroke to become a command's shortcut.
    pub fn start_recording(&mut self, command: Command, cx: &mut Context<Self>) {
        self.recording = Some(command);
        self.conflict = None;
        self.message = None;
        cx.notify();
    }

    /// Takes a keystroke while recording.
    pub fn record(&mut self, shortcut: &str, _: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = self.recording.take() else {
            return;
        };
        if shortcut == "escape" {
            self.message = None;
            cx.notify();
            return;
        }
        if let Err(refusal) = assignable(shortcut) {
            self.recording = Some(command);
            self.message = Some(refusal.message().into());
        } else if let Some(other) = self.keymap.conflict(command, shortcut) {
            self.message = Some(tr_with(
                "shortcuts.conflict",
                &[("shortcut", &show(shortcut)), ("command", &other.title())],
            ));
            self.conflict = Some((command, shortcut.to_owned(), other));
        } else {
            self.keymap.assign(command, Some(shortcut.to_owned()));
            self.message = None;
            self.apply(cx);
        }
        cx.notify();
    }

    /// Moves a conflicting shortcut to the command it was recorded for.
    pub fn replace(&mut self, cx: &mut Context<Self>) {
        if let Some((command, shortcut, _)) = self.conflict.take() {
            self.keymap.assign(command, Some(shortcut));
            self.message = None;
            self.apply(cx);
        }
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.conflict = None;
        self.recording = None;
        self.message = None;
        cx.notify();
    }

    pub fn remove(&mut self, command: Command, cx: &mut Context<Self>) {
        self.keymap.assign(command, None);
        self.apply(cx);
    }

    pub fn reset(&mut self, command: Command, cx: &mut Context<Self>) {
        match self.keymap.reset(command) {
            Ok(()) => {
                self.message = None;
                self.apply(cx);
            }
            Err(other) => {
                self.message = Some(tr_with(
                    "shortcuts.default_conflict",
                    &[("command", &command.title()), ("other", &other.title())],
                ));
                cx.notify();
            }
        }
    }

    pub fn reset_all(&mut self, cx: &mut Context<Self>) {
        self.keymap.reset_all();
        self.message = None;
        self.conflict = None;
        self.apply(cx);
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let keymap = self.keymap.clone();
        self.workbench
            .update(cx, |workbench, cx| workbench.set_keymap(keymap, cx))
            .ok();
        cx.notify();
    }
}

/// A shortcut as the platform writes it.
fn show(shortcut: &str) -> String {
    commands::keystroke(shortcut)
        .map(|keystroke| Kbd::format(&keystroke))
        .unwrap_or_else(|| shortcut.to_owned())
}

impl<B: Hooks> Render for ShortcutsView<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = Command::ALL
            .into_iter()
            .enumerate()
            .map(|(index, command)| {
                let shortcut = self.keymap.shortcut(command);
                let recording = self.recording == Some(command);
                let changed = self.keymap.is_changed(command);
                let id = |name: &str| ElementId::NamedInteger(name.to_owned().into(), index as u64);
                // The same lanes on every row: the keys, Change, and a menu
                // of removing the shortcut and restoring the default, each
                // disabled where it does nothing, so that no row's buttons
                // move for another's.
                let this = cx.entity().downgrade();
                let has_shortcut = shortcut.is_some();
                h_flex()
                    .id(id("shortcut-row"))
                    .w_full()
                    .gap_2()
                    .py_1()
                    .items_center()
                    .child(Label::new(command.title()).text_sm().flex_1().min_w_0())
                    .child(match (&shortcut, recording) {
                        (_, true) => Label::new(tr("shortcuts.press"))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .into_any_element(),
                        (Some(shortcut), false) => match commands::keystroke(shortcut) {
                            Some(keystroke) => Kbd::new(keystroke).into_any_element(),
                            None => Label::new(shortcut.clone()).into_any_element(),
                        },
                        (None, false) => Label::new(tr("shortcuts.none"))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .into_any_element(),
                    })
                    .child(
                        Button::new(id("change-shortcut"))
                            .ghost()
                            .small()
                            .label(tr("shortcuts.change"))
                            .accessibility_label(tr_with(
                                "shortcuts.change_named",
                                &[("command", &command.title())],
                            ))
                            .on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.start_recording(command, cx)
                                }),
                            ),
                    )
                    .child(
                        Button::new(id("shortcut-actions"))
                            .ghost()
                            .small()
                            .icon(IconName::Ellipsis)
                            .tooltip(tr("shortcuts.more"))
                            .accessibility_label(tr_with(
                                "shortcuts.more_named",
                                &[("command", &command.title())],
                            ))
                            .dropdown_menu(move |menu, _, _| {
                                let (remove, reset) = (this.clone(), this.clone());
                                menu.item(
                                    PopupMenuItem::new(tr("common.remove"))
                                        .disabled(!has_shortcut)
                                        .on_click(move |_, _, cx| {
                                            remove
                                                .update(cx, |this, cx| this.remove(command, cx))
                                                .ok();
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(tr("shortcuts.reset"))
                                        .disabled(!changed)
                                        .on_click(move |_, _, cx| {
                                            reset
                                                .update(cx, |this, cx| this.reset(command, cx))
                                                .ok();
                                        }),
                                )
                            }),
                    )
            });
        v_flex()
            .id("keyboard-shortcuts")
            .gap_3()
            .when_some(self.message.clone(), |this, message| {
                this.child(
                    h_flex()
                        .id("shortcut-message")
                        .gap_2()
                        .p_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().muted)
                        .role(Role::Status)
                        .child(Label::new(message).text_sm().flex_1())
                        .when(self.conflict.is_some(), |this| {
                            this.child(
                                Button::new("replace-shortcut")
                                    .primary()
                                    .small()
                                    .label(tr("plugins.replace"))
                                    .on_click(cx.listener(|this, _, _, cx| this.replace(cx))),
                            )
                            .child(
                                Button::new("keep-shortcut")
                                    .small()
                                    .label(tr("common.cancel"))
                                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                            )
                        }),
                )
            })
            // The keys of the document's text, which cannot be changed.
            .child(
                v_flex()
                    .id("text-keys")
                    .gap_1()
                    .child(crate::shared::workbench::section_heading(
                        "heading-text-keys",
                        tr("shortcuts.text_keys"),
                    ))
                    .child(
                        Label::new(tr("shortcuts.text_keys_hint"))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground),
                    ),
            )
            .child(
                div()
                    .id("shortcut-list")
                    .max_h_96()
                    .overflow_y_scroll()
                    .child(v_flex().children(rows)),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("reset-all-shortcuts")
                        .ghost()
                        .small()
                        .label(tr("shortcuts.reset_all"))
                        .on_click(cx.listener(|this, _, _, cx| this.reset_all(cx))),
                ),
            )
    }
}
