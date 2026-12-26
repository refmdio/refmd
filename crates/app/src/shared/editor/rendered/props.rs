//! Interactive Properties widget for Live Preview (and read-only Properties
//! card for Reading View) inside [`RenderedEditor`].

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ActivePropEdit, RenderedEditor};
use crate::i18n::tr;
use crate::shared::properties::{
    self, FrontMatterBlock, ModelResult, PropertyEntry, PropertyType, PropertyValue, TextEdit,
};
use crate::shared::theme_parts::{PartName, Themed as _, content_chain, within};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    /// Whether the document currently has valid frontmatter rendered as an
    /// interactive Properties widget in Live Preview (never expanded into raw
    /// YAML on click or arrow navigation).
    pub(super) fn is_structured_frontmatter_unit(&self, index: usize, cx: &App) -> bool {
        if self.display_mode.is_source() || !properties::is_enabled(cx) {
            return false;
        }
        let Some(unit) = self.units.get(index) else {
            return false;
        };
        if unit.kind != crate::shared::rendered_markdown::LiveUnitKind::FrontMatter {
            return false;
        }
        matches!(
            properties::parse_model(&self.text, &self.props_types),
            ModelResult::Valid(_)
        )
    }

    /// Applies one surgical byte-range edit produced by `refmd_markdown::front_matter`,
    /// recording undo history and updating `DocumentEditor` cleanly.
    fn apply_prop_edit(
        &mut self,
        edit: TextEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        if edit.is_noop() {
            return true;
        }
        self.record_undo(edit.from);
        let next = properties::apply_edit(&self.text, &edit);
        self.set_text_local(next);
        self.push_text_to_editor(Some((edit.from..edit.to, &edit.insert)), window, cx);
        self.bump_ui_revision();
        cx.notify();
        true
    }

    /// Opens the inline "+ Add property" draft input row (creating frontmatter
    /// on commit if the document does not have one yet).
    pub fn start_add_property(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        if matches!(
            properties::parse_model(&self.text, &self.props_types),
            ModelResult::Invalid(_)
        ) {
            return;
        }
        self.active = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_menu = None;
        self.props_collapsed = false;
        self.props_edit = Some(ActivePropEdit::AddKey);
        self.bump_ui_revision();
        self.props_input.update(cx, |input, cx| {
            input.set_placeholder(tr("properties.property_name"), window, cx);
            input.set_value(String::new(), window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Returns the active expanded frontmatter block when Properties are shown
    /// in Live Preview and contain at least one entry.
    pub(super) fn structured_properties_block(&self, cx: &App) -> Option<FrontMatterBlock> {
        if self.display_mode.is_source()
            || self.read_only
            || self.props_collapsed
            || !properties::is_enabled(cx)
        {
            return None;
        }
        let ModelResult::Valid(block) = properties::parse_model(&self.text, &self.props_types)
        else {
            return None;
        };
        (!block.entries.is_empty()).then_some(block)
    }

    /// Enters the first Properties row when moving down/right from the Title.
    pub(super) fn enter_properties_from_title(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.structured_properties_block(cx).is_none() {
            return false;
        }
        self.focus_property_row(0, true, false, window, cx)
    }

    /// Enters the last Properties row when moving up/left from the first body unit.
    pub(super) fn enter_properties_from_body(
        &mut self,
        key_col: bool,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(block) = self.structured_properties_block(cx) else {
            return false;
        };
        let last = block.entries.len().saturating_sub(1);
        self.focus_property_row(last, key_col, at_end, window, cx)
    }

    /// Focuses a specific Properties row (`key_col = true` for key, `false` for value).
    pub(super) fn focus_property_row(
        &mut self,
        row_idx: usize,
        key_col: bool,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(block) = self.structured_properties_block(cx) else {
            return false;
        };
        let Some(entry) = block.entries.get(row_idx) else {
            return false;
        };
        if key_col || !entry.editable {
            self.start_prop_key_edit_at(entry.key.clone(), at_end, window, cx);
            return true;
        }
        if entry.prop_type == PropertyType::Checkbox {
            self.active = None;
            self.active_table = None;
            self.table_menu = None;
            self.props_menu = None;
            self.props_edit = Some(ActivePropEdit::Checkbox {
                key: entry.key.clone(),
            });
            window.focus(&self.focus, cx);
            cx.notify();
            return true;
        }
        if entry.prop_type.is_list() {
            self.start_prop_list_item_edit(entry.key.clone(), entry.prop_type, window, cx);
            return true;
        }
        let initial = match &entry.value {
            Some(PropertyValue::Text(s)) => s.clone(),
            Some(PropertyValue::Number(n)) => properties::format_number(*n),
            Some(PropertyValue::Bool(b)) => if *b { "true" } else { "false" }.to_owned(),
            _ => String::new(),
        };
        self.start_prop_value_edit_at(
            entry.key.clone(),
            entry.prop_type,
            initial,
            at_end,
            window,
            cx,
        );
        true
    }

    fn start_prop_key_edit(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        self.active = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_menu = None;
        self.props_edit = Some(ActivePropEdit::Key { key: key.clone() });
        self.props_input.update(cx, |input, cx| {
            input.set_placeholder(tr("properties.property_name"), window, cx);
            input.set_value(key.clone(), window, cx);
            input.set_selected_range(0..key.len(), cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn start_prop_key_edit_at(
        &mut self,
        key: String,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        self.active = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_menu = None;
        let caret = if at_end { key.len() } else { 0 };
        self.props_edit = Some(ActivePropEdit::Key { key: key.clone() });
        self.props_input.update(cx, |input, cx| {
            input.set_placeholder(tr("properties.property_name"), window, cx);
            input.set_value(key, window, cx);
            input.set_selected_range(caret..caret, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn start_prop_value_edit(
        &mut self,
        key: String,
        prop_type: PropertyType,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_prop_value_edit_at(key, prop_type, initial, true, window, cx);
    }

    fn start_prop_value_edit_at(
        &mut self,
        key: String,
        prop_type: PropertyType,
        initial: String,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        self.active = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_menu = None;
        let placeholder: SharedString = match prop_type {
            PropertyType::Date => "YYYY-MM-DD".into(),
            PropertyType::DateTime => "YYYY-MM-DDTHH:MM".into(),
            PropertyType::Number => "0".into(),
            _ => tr("properties.empty"),
        };
        let caret = if at_end { initial.len() } else { 0 };
        self.props_edit = Some(ActivePropEdit::Value { key, prop_type });
        self.props_input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
            input.set_value(initial, window, cx);
            input.set_selected_range(caret..caret, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn start_prop_list_item_edit(
        &mut self,
        key: String,
        prop_type: PropertyType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        self.active = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_menu = None;
        self.props_edit = Some(ActivePropEdit::ListItem { key, prop_type });
        self.props_input.update(cx, |input, cx| {
            input.set_placeholder(tr("properties.empty"), window, cx);
            input.set_value(String::new(), window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn toggle_prop_checkbox(
        &mut self,
        key: &str,
        next_checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(edit) = properties::set_value(
            &self.text,
            key,
            PropertyType::Checkbox,
            &PropertyValue::Bool(next_checked),
            &self.props_types,
        ) {
            self.apply_prop_edit(edit, window, cx);
        }
    }

    fn remove_prop_list_item(
        &mut self,
        key: &str,
        prop_type: PropertyType,
        item_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ModelResult::Valid(block) = properties::parse_model(&self.text, &self.props_types)
        else {
            return;
        };
        let Some(entry) = block.entries.iter().find(|e| e.key == key) else {
            return;
        };
        let mut items = match &entry.value {
            Some(PropertyValue::List(xs)) => xs.clone(),
            _ => return,
        };
        if item_index >= items.len() {
            return;
        }
        items.remove(item_index);
        let next_val = if items.is_empty() {
            PropertyValue::Empty
        } else {
            PropertyValue::List(items)
        };
        if let Some(edit) =
            properties::set_value(&self.text, key, prop_type, &next_val, &self.props_types)
        {
            self.apply_prop_edit(edit, window, cx);
        }
    }

    fn append_prop_list_item(
        &mut self,
        key: &str,
        prop_type: PropertyType,
        raw: &str,
        keep_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = raw.trim();
        let cleaned = if prop_type == PropertyType::Tags {
            trimmed.trim_start_matches('#').trim()
        } else {
            trimmed
        };
        if cleaned.is_empty() {
            if !keep_open {
                self.cancel_prop_edit(cx);
            }
            return;
        }
        let ModelResult::Valid(block) = properties::parse_model(&self.text, &self.props_types)
        else {
            return;
        };
        let Some(entry) = block.entries.iter().find(|e| e.key == key) else {
            return;
        };
        let mut items = match &entry.value {
            Some(PropertyValue::List(xs)) => xs.clone(),
            _ => Vec::new(),
        };
        if !items.iter().any(|x| x == cleaned) {
            items.push(cleaned.to_owned());
        }
        if let Some(edit) = properties::set_value(
            &self.text,
            key,
            prop_type,
            &PropertyValue::List(items),
            &self.props_types,
        ) {
            self.apply_prop_edit(edit, window, cx);
        }
        if keep_open {
            self.props_input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
                input.focus(window, cx);
            });
        } else {
            self.props_edit = None;
            cx.notify();
        }
    }

    fn delete_property(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.props_menu = None;
        if self
            .props_edit
            .as_ref()
            .is_some_and(|e| e.key() == Some(key))
        {
            self.props_edit = None;
        }
        if let Some(edit) = properties::remove(&self.text, key) {
            self.apply_prop_edit(edit, window, cx);
        }
    }

    fn retype_property(
        &mut self,
        key: &str,
        target: PropertyType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.props_menu = None;
        let current = match properties::parse_model(&self.text, &self.props_types) {
            ModelResult::Valid(block) => block.entries.into_iter().find(|e| e.key == key),
            _ => None,
        };
        let Some(entry) = current else {
            return;
        };
        let lower = key.to_ascii_lowercase();
        let mut next_types = self.props_types.clone();
        next_types.insert(lower.clone(), target);
        if entry.editable
            && let Some(ref val) = entry.value
            && let Some(converted) = properties::retype_value(val, target)
            && properties::value_fits(target, &converted)
            && let Some(edit) =
                properties::set_value(&self.text, key, target, &converted, &self.props_types)
        {
            self.apply_prop_edit(edit, window, cx);
        }
        self.props_types = next_types;
        self.bump_ui_revision();
        cx.notify();
    }

    pub(super) fn cancel_prop_edit(&mut self, cx: &mut Context<Self>) {
        if self.props_edit.is_some() || self.props_menu.is_some() {
            self.props_edit = None;
            self.props_menu = None;
            self.bump_ui_revision();
            cx.notify();
        }
    }

    /// Commits the active single-line property input (called on Enter or Blur).
    pub(super) fn commit_prop_edit(
        &mut self,
        keep_list_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit_kind) = self.props_edit.clone() else {
            return;
        };
        let raw = self.props_input.read(cx).value().to_string();
        match edit_kind {
            ActivePropEdit::Key { key } => {
                self.props_edit = None;
                let trimmed = raw.trim();
                if !trimmed.is_empty()
                    && trimmed != key
                    && let Some(edit) = properties::rename(&self.text, &key, trimmed)
                {
                    if let Some(prev_ty) = self.props_types.remove(&key.to_ascii_lowercase()) {
                        self.props_types
                            .insert(trimmed.to_ascii_lowercase(), prev_ty);
                    }
                    self.apply_prop_edit(edit, window, cx);
                }
                cx.notify();
            }
            ActivePropEdit::Value { key, prop_type } => {
                self.props_edit = None;
                if let Some(coerced) = properties::coerce(prop_type, &raw)
                    && let Some(edit) = properties::set_value(
                        &self.text,
                        &key,
                        prop_type,
                        &coerced,
                        &self.props_types,
                    )
                {
                    self.apply_prop_edit(edit, window, cx);
                }
                cx.notify();
            }
            ActivePropEdit::ListItem { key, prop_type } => {
                self.append_prop_list_item(&key, prop_type, &raw, keep_list_open, window, cx);
            }
            ActivePropEdit::Checkbox { .. } => {}
            ActivePropEdit::AddKey => {
                let name = raw.trim().to_owned();
                if name.is_empty() {
                    self.props_edit = None;
                    cx.notify();
                    return;
                }
                let prop_type = properties::type_of(&name, None, &self.props_types);
                let initial_val = if prop_type == PropertyType::Checkbox {
                    PropertyValue::Bool(false)
                } else {
                    PropertyValue::Empty
                };
                if let Some(edit) = properties::add(&self.text, &name, prop_type, &initial_val) {
                    self.apply_prop_edit(edit, window, cx);
                    if keep_list_open {
                        if prop_type.is_list() {
                            self.start_prop_list_item_edit(name, prop_type, window, cx);
                        } else if prop_type == PropertyType::Checkbox {
                            self.props_edit = None;
                            cx.notify();
                        } else {
                            self.start_prop_value_edit(name, prop_type, String::new(), window, cx);
                        }
                    } else {
                        self.props_edit = None;
                        cx.notify();
                    }
                } else {
                    self.props_edit = None;
                    cx.notify();
                }
            }
        }
    }

    /// Handles keystrokes while editing a property (`props_input` or focused
    /// checkbox row), providing seamless arrow/Tab navigation across Title,
    /// Properties rows, and the document body.
    pub(super) fn handle_prop_input_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let input_focused = self.props_input.focus_handle(cx).is_focused(window);
        let checkbox_focused = self.focus.is_focused(window)
            && matches!(self.props_edit, Some(ActivePropEdit::Checkbox { .. }));
        if !input_focused && !checkbox_focused {
            return false;
        }
        if input_focused && self.props_input.read(cx).is_composing() {
            return false;
        }
        let plain = keystroke.modifiers == Modifiers::default();
        let shift_only = keystroke.modifiers.shift
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform;

        if plain && keystroke.key == "escape" {
            self.cancel_prop_edit(cx);
            window.focus(&self.focus, cx);
            return true;
        }

        // Focused checkbox row: Space/Enter toggles, arrows/Tab navigate cleanly.
        if let Some(ActivePropEdit::Checkbox { key }) = self.props_edit.clone()
            && checkbox_focused
        {
            if plain && (keystroke.key == "space" || keystroke.key == "enter") {
                if let Some(block) = self.structured_properties_block(cx)
                    && let Some(entry) = block.entries.iter().find(|e| e.key == key)
                {
                    let checked = matches!(entry.value, Some(PropertyValue::Bool(true)));
                    self.toggle_prop_checkbox(&key, !checked, window, cx);
                }
                return true;
            }
            if plain && matches!(keystroke.key.as_str(), "up" | "down" | "left" | "right") {
                return self.navigate_from_prop_edit(
                    ActivePropEdit::Checkbox { key },
                    keystroke.key.as_str(),
                    false,
                    window,
                    cx,
                );
            }
            if (plain || shift_only) && keystroke.key == "tab" {
                return self.navigate_from_prop_edit(
                    ActivePropEdit::Checkbox { key },
                    "tab",
                    shift_only,
                    window,
                    cx,
                );
            }
            return false;
        }

        if plain && keystroke.key == "enter" {
            self.commit_prop_edit(true, window, cx);
            return true;
        }

        if let Some(edit_kind) = self.props_edit.clone() {
            let (val_len, cursor, has_selection) = {
                let input = self.props_input.read(cx);
                let len = input.value().len();
                let sel = input.selected_range();
                (len, input.cursor().min(len), !sel.is_empty())
            };
            if plain && matches!(keystroke.key.as_str(), "up" | "down") {
                self.commit_prop_edit(false, window, cx);
                return self.navigate_from_prop_edit(
                    edit_kind,
                    keystroke.key.as_str(),
                    false,
                    window,
                    cx,
                );
            }
            if (plain || shift_only) && keystroke.key == "tab" {
                if matches!(edit_kind, ActivePropEdit::AddKey) && !shift_only {
                    self.commit_prop_edit(true, window, cx);
                    return true;
                }
                self.commit_prop_edit(false, window, cx);
                return self.navigate_from_prop_edit(edit_kind, "tab", shift_only, window, cx);
            }
            if plain && !has_selection && keystroke.key == "left" && cursor == 0 {
                self.commit_prop_edit(false, window, cx);
                return self.navigate_from_prop_edit(edit_kind, "left", false, window, cx);
            }
            if plain && !has_selection && keystroke.key == "right" && cursor == val_len {
                self.commit_prop_edit(false, window, cx);
                return self.navigate_from_prop_edit(edit_kind, "right", false, window, cx);
            }
        }

        if let Some(ActivePropEdit::ListItem { key, prop_type }) = self.props_edit.clone() {
            if keystroke.key_char.as_deref() == Some(",") {
                let raw = self.props_input.read(cx).value().to_string();
                self.append_prop_list_item(&key, prop_type, &raw, true, window, cx);
                return true;
            }
            if plain
                && keystroke.key == "backspace"
                && self.props_input.read(cx).value().is_empty()
                && let ModelResult::Valid(block) =
                    properties::parse_model(&self.text, &self.props_types)
                && let Some(entry) = block.entries.iter().find(|e| e.key == key)
                && let Some(PropertyValue::List(items)) = &entry.value
                && !items.is_empty()
            {
                let last = items.len() - 1;
                self.remove_prop_list_item(&key, prop_type, last, window, cx);
                return true;
            }
        }
        false
    }

    fn navigate_from_prop_edit(
        &mut self,
        from: ActivePropEdit,
        direction: &str,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let block = self.structured_properties_block(cx);
        let len = block.as_ref().map_or(0, |b| b.entries.len());

        let (row_idx, is_key_col) = match &from {
            ActivePropEdit::AddKey => match direction {
                "up" | "left" => {
                    if len > 0 {
                        return self.focus_property_row(len - 1, false, true, window, cx);
                    }
                    return self.focus_title(None, direction == "left", window, cx);
                }
                "tab" if shift => {
                    if len > 0 {
                        return self.focus_property_row(len - 1, false, true, window, cx);
                    }
                    return self.focus_title(None, true, window, cx);
                }
                "down" | "right" | "tab" => {
                    return self.focus_first_body_unit(Some(0), window, cx);
                }
                _ => return false,
            },
            ActivePropEdit::Key { key } => {
                let idx = block
                    .as_ref()
                    .and_then(|b| b.entries.iter().position(|e| e.key == *key));
                (idx, true)
            }
            ActivePropEdit::Value { key, .. }
            | ActivePropEdit::ListItem { key, .. }
            | ActivePropEdit::Checkbox { key } => {
                let idx = block
                    .as_ref()
                    .and_then(|b| b.entries.iter().position(|e| e.key == *key));
                (idx, false)
            }
        };

        let Some(row) = row_idx else {
            return match direction {
                "up" | "left" => self.focus_title(None, direction == "left", window, cx),
                _ => self.focus_first_body_unit(Some(0), window, cx),
            };
        };

        match (direction, shift, is_key_col) {
            ("up", _, key_col) => {
                if row > 0 {
                    self.focus_property_row(row - 1, key_col, false, window, cx)
                } else {
                    self.focus_title(Some(0), false, window, cx)
                }
            }
            ("down", _, key_col) => {
                if row + 1 < len {
                    self.focus_property_row(row + 1, key_col, false, window, cx)
                } else {
                    self.focus_first_body_unit(Some(0), window, cx)
                }
            }
            ("left", _, true) | ("tab", true, true) => {
                if row > 0 {
                    self.focus_property_row(row - 1, false, true, window, cx)
                } else {
                    self.focus_title(None, true, window, cx)
                }
            }
            ("right", _, true) | ("tab", false, true) => {
                let entry_editable = block
                    .as_ref()
                    .and_then(|b| b.entries.get(row))
                    .is_some_and(|e| e.editable);
                if entry_editable {
                    self.focus_property_row(row, false, false, window, cx)
                } else if row + 1 < len {
                    self.focus_property_row(row + 1, true, false, window, cx)
                } else {
                    self.focus_first_body_unit(Some(0), window, cx)
                }
            }
            ("left", _, false) | ("tab", true, false) => {
                self.focus_property_row(row, true, true, window, cx)
            }
            ("right", _, false) | ("tab", false, false) => {
                if row + 1 < len {
                    self.focus_property_row(row + 1, true, false, window, cx)
                } else {
                    self.focus_first_body_unit(Some(0), window, cx)
                }
            }
            _ => false,
        }
    }

    /// Renders the Properties widget for a valid frontmatter block (interactive
    /// in Live Preview, read-only in Preview), or returns `None` when
    /// frontmatter is invalid (so raw YAML stays shown).
    pub(super) fn render_properties_unit(
        &self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !properties::is_enabled(cx) {
            return None;
        }
        let ModelResult::Valid(block) = properties::parse_model(&self.text, &self.props_types)
        else {
            return None;
        };
        let editable = !self.read_only && self.editor.read(cx).editable();
        if block.entries.is_empty() && !editable && self.props_edit != Some(ActivePropEdit::AddKey)
        {
            return None;
        }
        Some(self.render_properties_card(index, block, editable, cx))
    }

    /// Renders an optional warning banner when frontmatter YAML is invalid in
    /// Live Preview (the raw YAML block itself stays directly editable below).
    pub(super) fn invalid_frontmatter_banner(&self, cx: &App) -> Option<AnyElement> {
        if self.display_mode.is_source() || !properties::is_enabled(cx) {
            return None;
        }
        let ModelResult::Invalid(reason) = properties::parse_model(&self.text, &self.props_types)
        else {
            return None;
        };
        let warning = cx.theme().warning;
        Some(
            h_flex()
                .id("properties-invalid-banner")
                .test_support()
                .w_full()
                .items_center()
                .gap_1p5()
                .px_2()
                .py_1()
                .mb_1()
                .rounded(cx.theme().radius)
                .bg(warning.opacity(0.12))
                .text_xs()
                .text_color(warning)
                .child(Icon::new(IconName::TriangleAlert).size(px(13.)))
                .child(format!("{} ({reason})", tr("properties.invalid_yaml")))
                .into_any_element(),
        )
    }

    fn render_properties_card(
        &self,
        index: usize,
        block: FrontMatterBlock,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (muted, fg, border, radius, badge_bg, hover_bg) = {
            let theme = cx.theme();
            (
                theme.muted_foreground,
                theme.foreground,
                theme.border,
                theme.radius,
                theme.muted.opacity(0.6),
                theme.muted.opacity(0.55),
            )
        };
        let count = block.entries.len();
        let collapsed = self.props_collapsed;
        let show_draft = editable && self.props_edit == Some(ActivePropEdit::AddKey);

        let header = h_flex()
            .id("properties-header")
            .test_support()
            .w_full()
            .items_center()
            .gap_1()
            .py(px(2.))
            .cursor_pointer()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(muted)
            .hover(move |s| s.text_color(fg))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.props_collapsed = !this.props_collapsed;
                this.props_menu = None;
                this.bump_ui_revision();
                cx.notify();
            }))
            .child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(px(13.)),
            )
            .child(tr("properties.title"))
            .when(collapsed && count > 0, |this| {
                this.child(
                    div()
                        .ml_1()
                        .px_1p5()
                        .rounded(px(999.))
                        .bg(badge_bg)
                        .text_xs()
                        .text_color(muted)
                        .child(count.to_string()),
                )
            });

        let mut rows: Vec<AnyElement> = Vec::new();
        if !collapsed {
            for (row_idx, entry) in block.entries.into_iter().enumerate() {
                rows.push(self.render_property_row(index, row_idx, entry, editable, cx));
            }
            if show_draft {
                rows.push(self.render_draft_property_row(cx));
            }
        }

        let part = within(&content_chain("preview"), PartName::new("properties"));
        v_flex()
            .id("properties")
            .test_support()
            .role(Role::Group)
            .aria_label(tr("properties.title"))
            .w_full()
            .gap_1()
            .pb_3()
            .mb_3()
            .border_b_1()
            .border_color(border)
            .rounded(radius)
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                if this.props_menu.is_some() {
                    this.props_menu = None;
                    cx.notify();
                }
            }))
            .child(header)
            .children(rows)
            .when(!collapsed && editable && !show_draft, |this| {
                this.child(
                    h_flex()
                        .id("properties-add-button")
                        .test_support()
                        .items_center()
                        .gap_1()
                        .mt_1()
                        .px_1p5()
                        .py(px(3.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(muted)
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.start_add_property(window, cx);
                        }))
                        .child(Icon::new(IconName::Plus).size(px(12.)))
                        .child(tr("properties.add")),
                )
            })
            .themed(&part, cx)
            .into_any_element()
    }

    pub(super) fn render_draft_property_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .id("properties-draft-row")
            .test_support()
            .w_full()
            .items_center()
            .gap_2()
            .py(px(2.))
            .text_sm()
            .child(
                h_flex()
                    .w(rems(10.))
                    .flex_none()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .size(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(theme.muted_foreground)
                            .child(Icon::new(IconName::FileText).size(px(13.))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_1()
                            .rounded(px(4.))
                            .border_1()
                            .border_color(theme.primary.opacity(0.6))
                            .child(Input::new(&self.props_input).appearance(false)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme.muted_foreground.opacity(0.5))
                    .child(tr("properties.empty")),
            )
            .into_any_element()
    }

    fn render_property_row(
        &self,
        unit_index: usize,
        row_idx: usize,
        entry: PropertyEntry,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let fg = theme.foreground;
        let border = theme.border;
        let popover_bg = theme.popover;
        let popover_fg = theme.popover_foreground;
        let primary = theme.primary;
        let danger = theme.danger;
        let hover_bg = theme.muted.opacity(0.55);
        let radius = theme.radius;

        let key = entry.key.clone();
        let prop_type = entry.prop_type;
        let menu_open = editable && self.props_menu.as_deref() == Some(key.as_str());
        let editing_key = editable
            && matches!(self.props_edit.as_ref(), Some(ActivePropEdit::Key { key: k }) if k == &key);

        let key_for_icon = key.clone();
        let icon_btn = div()
            .id(ElementId::NamedInteger(
                "prop-type-icon".into(),
                ((unit_index as u64) << 16) | (row_idx as u64),
            ))
            .test_support()
            .size(px(20.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_color(if menu_open { primary } else { muted })
            .when(editable, |this| {
                this.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(fg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if this.props_menu.as_deref() == Some(key_for_icon.as_str()) {
                            this.props_menu = None;
                        } else {
                            this.props_menu = Some(key_for_icon.clone());
                        }
                        this.bump_ui_revision();
                        cx.notify();
                    }))
            })
            .child(Icon::new(properties::property_type_icon(prop_type)).size(px(13.)));

        let key_for_edit = key.clone();
        let key_cell: AnyElement = if editing_key {
            div()
                .flex_1()
                .min_w_0()
                .px_1()
                .rounded(px(4.))
                .border_1()
                .border_color(primary.opacity(0.6))
                .child(Input::new(&self.props_input).appearance(false))
                .into_any_element()
        } else {
            div()
                .id(ElementId::NamedInteger(
                    "prop-key".into(),
                    ((unit_index as u64) << 16) | (row_idx as u64),
                ))
                .test_support()
                .flex_1()
                .min_w_0()
                .px_1()
                .py(px(1.))
                .rounded(px(4.))
                .truncate()
                .text_color(muted)
                .when(editable, |this| {
                    this.cursor_text()
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.start_prop_key_edit(key_for_edit.clone(), window, cx);
                        }))
                })
                .child(key.clone())
                .into_any_element()
        };

        let value_cell = self.render_property_value(unit_index, row_idx, &entry, editable, cx);

        let key_menu = menu_open.then(|| {
            let mut menu = v_flex()
                .id(ElementId::NamedInteger("prop-menu".into(), row_idx as u64))
                .test_support()
                .absolute()
                .top(px(26.))
                .left_0()
                .min_w(px(160.))
                .p_1()
                .gap(px(2.))
                .rounded(radius)
                .bg(popover_bg)
                .text_color(popover_fg)
                .border_1()
                .border_color(border)
                .shadow_md()
                .occlude();

            for (ty_idx, &ty) in PropertyType::menu_types_for(&key).iter().enumerate() {
                let is_current = ty == prop_type;
                let k = key.clone();
                menu = menu.child(
                    h_flex()
                        .id(ElementId::NamedInteger(
                            "prop-menu-type".into(),
                            ((row_idx as u64) << 8) | (ty_idx as u64),
                        ))
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(4.))
                        .text_xs()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            if !is_current {
                                this.retype_property(&k, ty, window, cx);
                            } else {
                                this.props_menu = None;
                                cx.notify();
                            }
                        }))
                        .child(Icon::new(properties::property_type_icon(ty)).size(px(12.)))
                        .child(div().flex_1().child(properties::property_type_label(ty)))
                        .when(is_current, |this| {
                            this.child(Icon::new(IconName::Check).size(px(12.)).text_color(primary))
                        }),
                );
            }

            let k_rename = key.clone();
            let k_delete = key.clone();
            menu = menu
                .child(div().h(px(1.)).w_full().my(px(2.)).bg(border))
                .child(
                    h_flex()
                        .id(ElementId::NamedInteger(
                            "prop-menu-rename".into(),
                            row_idx as u64,
                        ))
                        .test_support()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(4.))
                        .text_xs()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.start_prop_key_edit(k_rename.clone(), window, cx);
                        }))
                        .child(Icon::new(IconName::Pencil).size(px(12.)))
                        .child(tr("properties.rename")),
                )
                .child(
                    h_flex()
                        .id(ElementId::NamedInteger(
                            "prop-menu-delete".into(),
                            row_idx as u64,
                        ))
                        .test_support()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(4.))
                        .text_xs()
                        .text_color(danger)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.delete_property(&k_delete, window, cx);
                        }))
                        .child(Icon::new(IconName::Trash).size(px(12.)))
                        .child(tr("properties.delete")),
                );
            super::helpers::masked_deferred(div().relative().size_full().child(menu))
        });

        div()
            .relative()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_2()
                    .py(px(2.))
                    .min_h(px(26.))
                    .text_sm()
                    .child(
                        h_flex()
                            .w(rems(10.))
                            .flex_none()
                            .items_center()
                            .gap_1()
                            .child(icon_btn)
                            .child(key_cell),
                    )
                    .child(div().flex_1().min_w_0().child(value_cell)),
            )
            .children(key_menu)
            .into_any_element()
    }

    fn render_property_value(
        &self,
        unit_index: usize,
        row_idx: usize,
        entry: &PropertyEntry,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let fg = theme.foreground;
        let primary = theme.primary;
        let primary_fg = theme.primary_foreground;
        let link = theme.link;
        let secondary = theme.secondary;
        let secondary_fg = theme.secondary_foreground;
        let hover_bg = theme.muted.opacity(0.55);
        let mono = theme.mono_font_family.clone();

        if !entry.editable {
            let preview = entry.raw_value_preview();
            let text = if preview.is_empty() {
                tr("properties.empty").to_string()
            } else {
                preview.to_owned()
            };
            return h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .px_1p5()
                .py(px(2.))
                .rounded(px(4.))
                .bg(theme.muted.opacity(0.3))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(mono)
                        .text_xs()
                        .text_color(muted)
                        .child(text),
                )
                .into_any_element();
        }

        let key = entry.key.clone();
        let prop_type = entry.prop_type;

        if prop_type.is_list() {
            let is_tags = prop_type == PropertyType::Tags;
            let items: Vec<String> = match &entry.value {
                Some(PropertyValue::List(xs)) => xs.clone(),
                _ => Vec::new(),
            };
            let editing_list = editable
                && matches!(
                    self.props_edit.as_ref(),
                    Some(ActivePropEdit::ListItem { key: k, .. }) if k == &key
                );

            let mut container = h_flex().w_full().flex_wrap().items_center().gap_1();
            for (item_idx, item) in items.iter().enumerate() {
                let clean = if is_tags {
                    item.trim_start_matches('#').to_owned()
                } else {
                    item.clone()
                };
                let label_text = if is_tags {
                    format!("#{clean}")
                } else {
                    clean.clone()
                };
                let tag_url = is_tags.then(|| format!("#tag:{clean}"));
                let pill_bg = if is_tags {
                    primary.opacity(0.14)
                } else {
                    secondary
                };
                let pill_fg = if is_tags { link } else { secondary_fg };
                let k_rm = key.clone();

                let mut pill = h_flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py(px(1.))
                    .rounded(px(999.))
                    .bg(pill_bg)
                    .text_xs()
                    .text_color(pill_fg)
                    .child(
                        div()
                            .id(ElementId::NamedInteger(
                                "prop-pill-label".into(),
                                ((row_idx as u64) << 16) | (item_idx as u64),
                            ))
                            .when(tag_url.is_some(), |this| {
                                let url = tag_url.unwrap();
                                this.cursor_pointer().on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    crate::shared::links::activate(&url, window, cx);
                                })
                            })
                            .child(label_text),
                    );
                if editable {
                    pill = pill.child(
                        div()
                            .id(ElementId::NamedInteger(
                                "prop-pill-remove".into(),
                                ((row_idx as u64) << 16) | (item_idx as u64),
                            ))
                            .test_support()
                            .cursor_pointer()
                            .text_color(muted)
                            .hover(move |s| s.text_color(fg))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.remove_prop_list_item(&k_rm, prop_type, item_idx, window, cx);
                            }))
                            .child(Icon::new(IconName::X).size(px(10.))),
                    );
                }
                container = container.child(pill);
            }

            if editing_list {
                container = container.child(
                    div()
                        .min_w(px(80.))
                        .flex_1()
                        .px_1()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(primary.opacity(0.6))
                        .child(Input::new(&self.props_input).appearance(false)),
                );
            } else if editable {
                let k_add = key.clone();
                container = container.child(
                    div()
                        .id(ElementId::NamedInteger(
                            "prop-list-add".into(),
                            ((unit_index as u64) << 16) | (row_idx as u64),
                        ))
                        .test_support()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(4.))
                        .cursor_text()
                        .text_xs()
                        .text_color(muted.opacity(0.75))
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.start_prop_list_item_edit(k_add.clone(), prop_type, window, cx);
                        }))
                        .child(if items.is_empty() {
                            tr("properties.empty")
                        } else {
                            "+".into()
                        }),
                );
            } else if items.is_empty() {
                container = container.child(
                    div()
                        .text_color(muted.opacity(0.7))
                        .child(tr("properties.empty")),
                );
            }
            return container.into_any_element();
        }

        if prop_type == PropertyType::Checkbox {
            let checked = matches!(entry.value, Some(PropertyValue::Bool(true)));
            let focused = editable
                && matches!(
                    self.props_edit.as_ref(),
                    Some(ActivePropEdit::Checkbox { key: k }) if k == &key
                );
            let k_cb = key.clone();
            return div()
                .id(ElementId::NamedInteger(
                    "prop-checkbox".into(),
                    ((unit_index as u64) << 16) | (row_idx as u64),
                ))
                .test_support()
                .h(px(22.))
                .px(px(2.))
                .rounded(px(4.))
                .when(focused, |this| {
                    this.bg(primary.opacity(0.12))
                        .border_1()
                        .border_color(primary.opacity(0.6))
                })
                .flex()
                .items_center()
                .when(editable, |this| {
                    this.cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.toggle_prop_checkbox(&k_cb, !checked, window, cx);
                        }))
                })
                .child(
                    div()
                        .size(rems(0.9375))
                        .rounded(px(3.5))
                        .border(px(1.5))
                        .border_color(if checked { primary } else { muted })
                        .bg(if checked {
                            primary
                        } else {
                            transparent_black()
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(primary_fg)
                        .when(checked, |this| {
                            this.child(Icon::new(IconName::Check).size(px(11.)))
                        }),
                )
                .into_any_element();
        }

        let editing_val = editable
            && matches!(
                self.props_edit.as_ref(),
                Some(ActivePropEdit::Value { key: k, .. }) if k == &key
            );
        if editing_val {
            return div()
                .w_full()
                .px_1()
                .rounded(px(4.))
                .border_1()
                .border_color(primary.opacity(0.6))
                .child(Input::new(&self.props_input).appearance(false))
                .into_any_element();
        }

        let display = match &entry.value {
            Some(PropertyValue::Number(n)) => properties::format_number(*n),
            Some(PropertyValue::Text(s)) => s.clone(),
            _ => String::new(),
        };
        let is_empty = display.is_empty();
        let initial = display.clone();
        let k_val = key.clone();
        div()
            .id(ElementId::NamedInteger(
                "prop-value".into(),
                ((unit_index as u64) << 16) | (row_idx as u64),
            ))
            .test_support()
            .w_full()
            .px_1p5()
            .py(px(1.))
            .rounded(px(4.))
            .text_color(if is_empty { muted.opacity(0.7) } else { fg })
            .when(editable, |this| {
                this.cursor_text()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.start_prop_value_edit(
                            k_val.clone(),
                            prop_type,
                            initial.clone(),
                            window,
                            cx,
                        );
                    }))
            })
            .child(if is_empty {
                tr("properties.empty").to_string()
            } else {
                display
            })
            .into_any_element()
    }
}
