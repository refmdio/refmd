//! `fzf --preview`-style Quick Open modal and shared match-highlighting helpers.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use gpui_kit::component::command::{Command as Palette, CommandItem, CommandState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_model::fuzzy::{Query as FuzzyQuery, highlight_ranges};

use crate::i18n::tr;
use crate::shared::backend::settle_in;
use crate::shared::model::{ItemId, SearchItem, WorkspaceItem};
use crate::shared::text::display_title;
use crate::shared::theme_parts::{Themed as _, chain};
use crate::shared::workbench::{Hooks, Workbench, workspace_display_name};
use gpui_kit::assets::IconName as Lucide;

/// Viewport width below which the side preview pane collapses so small windows
/// stay legible.
const PREVIEW_MIN_WIDTH: f32 = 720.;
/// Maximum number of preview lines rendered in the preview pane.
const MAX_PREVIEW_LINES: usize = 120;
/// Maximum number of folder children shown when previewing a folder.
const MAX_FOLDER_CHILDREN: usize = 60;

/// Computes viewport- and iPad/mobile software-keyboard-aware geometry for
/// floating command palettes and the Quick Open modal using
/// `window.fully_visible_bounds()`.
pub(crate) struct ModalGeometry {
    pub(crate) width: Pixels,
    pub(crate) margin_top: Pixels,
    pub(crate) panel_height: Pixels,
    pub(crate) list_max_h: Pixels,
    pub(crate) show_preview: bool,
}

pub(crate) fn modal_geometry(
    window: &Window,
    max_width: Pixels,
    allow_preview: bool,
) -> ModalGeometry {
    let viewport = window.viewport_size();
    let visible = window.fully_visible_bounds();
    let avail_w = if visible.size.width > px(0.) {
        visible.size.width
    } else {
        viewport.width
    };
    let avail_h = if visible.size.height > px(0.) {
        visible.size.height
    } else {
        viewport.height
    };
    let inset_top = visible.origin.y.max(px(0.));
    let inset_bottom = (viewport.height - visible.bottom()).max(px(0.));
    let keyboard_open = inset_bottom > px(120.);

    let show_preview = allow_preview && avail_w >= px(PREVIEW_MIN_WIDTH) && !keyboard_open;
    let target_w = if show_preview {
        max_width
    } else {
        max_width.min(px(560.))
    };
    let width = (avail_w - px(32.)).max(px(280.)).min(target_w);

    let top_gap = if keyboard_open || avail_h < px(540.) {
        px(16.)
    } else if show_preview {
        px(72.)
    } else {
        px(108.)
    };
    let margin_top = inset_top + top_gap;
    let usable_h = (avail_h - top_gap - px(24.)).max(px(180.));
    let panel_height = usable_h.min(px(440.));
    let list_max_h = (panel_height - px(80.)).max(px(110.));

    ModalGeometry {
        width,
        margin_top,
        panel_height,
        list_max_h,
        show_preview,
    }
}

/// Renders `text` with `fzf`-matched characters highlighted in the theme's
/// primary accent color while inheriting the surrounding row's foreground color
/// (including `accent_foreground` on the active/selected row).
pub(crate) fn highlighted_text(
    text: impl Into<SharedString>,
    positions: &[usize],
    cx: &App,
) -> AnyElement {
    let text: SharedString = text.into();
    let ranges = highlight_ranges(&text, positions);
    if ranges.is_empty() {
        return StyledText::new(text).into_any_element();
    }
    let style = HighlightStyle {
        color: Some(cx.theme().primary),
        font_weight: Some(FontWeight::SEMIBOLD),
        ..Default::default()
    };
    let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> =
        ranges.into_iter().map(|range| (range, style)).collect();
    StyledText::new(text)
        .with_highlights(highlights)
        .into_any_element()
}

/// Renders muted secondary text (such as a folder path or cross-language
/// command alias) with matched characters highlighted in the theme's primary
/// color.
pub(crate) fn highlighted_detail(
    text: impl Into<SharedString>,
    positions: &[usize],
    cx: &App,
) -> AnyElement {
    let text: SharedString = text.into();
    let muted = cx.theme().muted_foreground;
    let ranges = highlight_ranges(&text, positions);
    let content: AnyElement = if ranges.is_empty() {
        StyledText::new(text).into_any_element()
    } else {
        let style = HighlightStyle {
            color: Some(cx.theme().primary),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> =
            ranges.into_iter().map(|range| (range, style)).collect();
        StyledText::new(text)
            .with_highlights(highlights)
            .into_any_element()
    };
    div()
        .text_xs()
        .text_color(muted)
        .child(content)
        .into_any_element()
}

/// Quiet `fzf`-style footer showing `matched / total` count and key hints.
pub(crate) fn match_count_footer(
    matched: usize,
    total: usize,
    hint: Option<SharedString>,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .flex_none()
        .w_full()
        .px_3()
        .py_1p5()
        .border_t_1()
        .border_color(cx.theme().border)
        .justify_between()
        .items_center()
        .gap_3()
        .text_xs()
        .text_color(muted)
        .child(
            div()
                .flex_none()
                .child(SharedString::from(format!("{matched} / {total}"))),
        )
        .when_some(hint, |row, hint| {
            row.child(div().min_w_0().truncate().child(hint))
        })
        .into_any_element()
}

/// Collects match byte positions for every individual positive term in `query`
/// against a single line of preview text, so multi-term queries (e.g. a folder
/// term plus a body term) still highlight the body term in the preview pane.
fn line_match_positions(query: &FuzzyQuery, line: &str) -> Vec<usize> {
    if query.is_empty() || line.is_empty() {
        return Vec::new();
    }
    let mut positions = Vec::new();
    for clause in &query.clauses {
        for term in &clause.alternatives {
            if term.negated {
                continue;
            }
            let single = FuzzyQuery {
                clauses: vec![refmd_model::fuzzy::Clause {
                    alternatives: vec![term.clone()],
                }],
            };
            if let Some(m) = single.match_text(line) {
                positions.extend(m.positions);
            }
        }
    }
    positions.sort_unstable();
    positions.dedup();
    positions
}

#[derive(Clone)]
struct LocalEntry {
    workspace: ItemId,
    resource: ItemId,
    title: SharedString,
    path: SharedString,
    is_folder: bool,
    children: Vec<SharedString>,
}

#[derive(Clone)]
struct RemoteEntry {
    workspace: ItemId,
    resource: ItemId,
    title: SharedString,
    detail: SharedString,
    is_folder: bool,
    children: Vec<SharedString>,
}

#[derive(Clone)]
struct DisplayedEntry {
    workspace: ItemId,
    resource: ItemId,
    title: SharedString,
    detail: SharedString,
    title_positions: Vec<usize>,
    detail_positions: Vec<usize>,
    is_folder: bool,
    body_hit: bool,
    children: Vec<SharedString>,
}

#[derive(Clone)]
enum PreviewState {
    Loading,
    Ready(SharedString),
    Failed(SharedString),
}

/// `fzf --preview`-style Quick Open modal combining instant fuzzy title/path
/// filtering, engine body/`#tag` search, per-character match highlights, and a
/// live right-hand document preview pane.
pub(crate) struct QuickOpenView<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    backend: Rc<B>,
    workspace: Option<ItemId>,
    workspaces: Vec<WorkspaceItem>,
    local_docs: Vec<LocalEntry>,
    remote_hits: Vec<RemoteEntry>,
    displayed: Vec<DisplayedEntry>,
    command: Entity<CommandState>,
    query: String,
    search_gen: u64,
    selected_row: usize,
    previews: HashMap<(ItemId, ItemId), PreviewState>,
    previous_focus: Option<FocusHandle>,
}

impl<B: Hooks> QuickOpenView<B> {
    pub(crate) fn new(
        workbench: &Workbench<B>,
        workbench_entity: WeakEntity<Workbench<B>>,
        previous_focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let command = cx.new(|cx| CommandState::new(window, cx));

        let active_workspace = workbench.workspace;
        let titles: HashMap<ItemId, (String, Option<ItemId>)> = workbench
            .documents
            .iter()
            .map(|doc| (doc.resource, (doc.title.clone(), doc.parent)))
            .collect();

        let mut children_by_parent: HashMap<ItemId, Vec<SharedString>> = HashMap::new();
        for doc in &workbench.documents {
            if let Some(parent) = doc.parent {
                children_by_parent
                    .entry(parent)
                    .or_default()
                    .push(SharedString::from(display_title(&doc.title)));
            }
        }
        for list in children_by_parent.values_mut() {
            list.sort();
        }

        let build_path = |mut parent: Option<ItemId>| -> SharedString {
            let mut parts = Vec::new();
            while let Some((title, next)) = parent.and_then(|id| titles.get(&id)) {
                parts.push(display_title(title));
                parent = *next;
                if parts.len() > 32 {
                    break;
                }
            }
            parts.reverse();
            SharedString::from(parts.join(" / "))
        };

        let local_docs: Vec<LocalEntry> = active_workspace
            .map(|workspace| {
                workbench
                    .documents
                    .iter()
                    .map(|doc| LocalEntry {
                        workspace,
                        resource: doc.resource,
                        title: SharedString::from(display_title(&doc.title)),
                        path: build_path(doc.parent),
                        is_folder: doc.is_folder(),
                        children: children_by_parent.remove(&doc.resource).unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut view = Self {
            workbench: workbench_entity,
            backend: workbench.backend.clone(),
            workspace: active_workspace,
            workspaces: workbench.workspaces.clone(),
            local_docs,
            remote_hits: Vec::new(),
            displayed: Vec::new(),
            command,
            query: String::new(),
            search_gen: 0,
            selected_row: 0,
            previews: HashMap::new(),
            previous_focus,
        };
        view.recompute_displayed();
        view.ensure_selected_preview(window, cx);
        view
    }

    /// Moves keyboard focus into the finder's search field.
    pub(crate) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.command.update(cx, |state, cx| state.focus(window, cx));
    }

    fn strip_tags_for_highlight(raw: &str) -> FuzzyQuery {
        let non_tag: Vec<&str> = raw
            .split_whitespace()
            .filter(|t| !t.starts_with('#') && !t.starts_with("!#"))
            .collect();
        FuzzyQuery::parse_case_insensitive(&non_tag.join(" "))
    }

    fn recompute_displayed(&mut self) {
        let trimmed = self.query.trim();
        let has_tag_filter = trimmed
            .split_whitespace()
            .any(|t| t.starts_with('#') || t.starts_with("!#"));
        let parsed = Self::strip_tags_for_highlight(trimmed);

        let mut out: Vec<DisplayedEntry> = Vec::new();
        let mut seen: BTreeSet<(ItemId, ItemId)> = BTreeSet::new();

        // When the query contains `#tag` / `!#tag`, defer filtering to the
        // engine's tag-aware search results (`remote_hits`), because tag
        // metadata lives in the engine index.
        if !has_tag_filter {
            let mut local_scored: Vec<(i32, usize, DisplayedEntry)> = self
                .local_docs
                .iter()
                .enumerate()
                .filter_map(|(order, doc)| {
                    let matched =
                        parsed.match_fields(&[(doc.title.as_ref(), 32), (doc.path.as_ref(), 8)])?;
                    Some((
                        matched.score,
                        order,
                        DisplayedEntry {
                            workspace: doc.workspace,
                            resource: doc.resource,
                            title: doc.title.clone(),
                            detail: doc.path.clone(),
                            title_positions: matched.field_positions[0].clone(),
                            detail_positions: matched.field_positions[1].clone(),
                            is_folder: doc.is_folder,
                            body_hit: false,
                            children: doc.children.clone(),
                        },
                    ))
                })
                .collect();
            local_scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            for (_, _, entry) in local_scored {
                seen.insert((entry.workspace, entry.resource));
                out.push(entry);
            }
        }

        // Append engine hits (body matches, `#tag` matches, and cross-workspace
        // hits) not already listed from local title/path matches.
        if !trimmed.is_empty() {
            for hit in &self.remote_hits {
                if !seen.insert((hit.workspace, hit.resource)) {
                    continue;
                }
                let title_positions = parsed
                    .match_text(&hit.title)
                    .map(|m| m.positions)
                    .unwrap_or_default();
                let detail_positions = parsed
                    .match_text(&hit.detail)
                    .map(|m| m.positions)
                    .unwrap_or_default();
                let body_hit = title_positions.is_empty() && detail_positions.is_empty();
                out.push(DisplayedEntry {
                    workspace: hit.workspace,
                    resource: hit.resource,
                    title: hit.title.clone(),
                    detail: hit.detail.clone(),
                    title_positions,
                    detail_positions,
                    is_folder: hit.is_folder,
                    body_hit,
                    children: hit.children.clone(),
                });
            }
        }

        self.displayed = out;
        if self.selected_row >= self.displayed.len() {
            self.selected_row = 0;
        }
    }

    fn on_query_changed(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.query == query {
            return;
        }
        self.query = query.clone();
        self.selected_row = 0;
        self.search_gen = self.search_gen.wrapping_add(1);
        let generation = self.search_gen;

        if query.trim().is_empty() {
            self.remote_hits.clear();
            self.recompute_displayed();
            self.ensure_selected_preview(window, cx);
            cx.notify();
            return;
        }

        self.recompute_displayed();
        self.ensure_selected_preview(window, cx);
        cx.notify();

        let reply = self.backend.search(query);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if this.search_gen != generation {
                return;
            }
            let Ok(hits) = result else {
                return;
            };
            let local_map: HashMap<(ItemId, ItemId), &LocalEntry> = this
                .local_docs
                .iter()
                .map(|doc| ((doc.workspace, doc.resource), doc))
                .collect();
            this.remote_hits = hits
                .into_iter()
                .map(|hit| {
                    if let Some(local) = local_map.get(&(hit.workspace, hit.resource)) {
                        RemoteEntry {
                            workspace: local.workspace,
                            resource: local.resource,
                            title: local.title.clone(),
                            detail: local.path.clone(),
                            is_folder: local.is_folder,
                            children: local.children.clone(),
                        }
                    } else {
                        let ws_name = this
                            .workspaces
                            .iter()
                            .find(|w| w.workspace == hit.workspace)
                            .map(|w| workspace_display_name(w, &this.workspaces))
                            .unwrap_or_default();
                        RemoteEntry {
                            workspace: hit.workspace,
                            resource: hit.resource,
                            title: SharedString::from(display_title(&hit.title)),
                            detail: ws_name,
                            is_folder: false,
                            children: Vec::new(),
                        }
                    }
                })
                .collect();
            this.recompute_displayed();
            this.ensure_selected_preview(window, cx);
            cx.notify();
        });
    }

    fn on_select_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if row < self.displayed.len() {
            self.selected_row = row;
            self.ensure_selected_preview(window, cx);
            cx.notify();
        }
    }

    fn ensure_selected_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.displayed.get(self.selected_row) else {
            return;
        };
        if entry.is_folder {
            return;
        }
        let key = (entry.workspace, entry.resource);
        if self.previews.contains_key(&key) {
            return;
        }
        self.previews.insert(key, PreviewState::Loading);
        let reply = self.backend.document_text(key.0, key.1);
        settle_in(self, window, cx, reply, move |this, result, _, cx| {
            let state = match result {
                Ok(text) => PreviewState::Ready(SharedString::from(text)),
                Err(err) => PreviewState::Failed(SharedString::from(err)),
            };
            this.previews.insert(key, state);
            cx.notify();
        });
    }

    fn confirm_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.displayed.get(row).cloned() else {
            return;
        };
        let previous = self.previous_focus.clone();
        let active_workspace = self.workspace;
        let workbench = self.workbench.clone();
        window.close_dialog(cx);
        workbench
            .update(cx, |this, cx| {
                this.return_focus(previous, window, cx);
                if active_workspace == Some(entry.workspace) {
                    this.open_document(entry.resource, window, cx);
                    if let Some(editor) = this.editor().cloned() {
                        editor.update(cx, |editor, cx| {
                            editor.body().update(cx, |body, cx| body.focus(window, cx))
                        });
                    }
                } else {
                    this.open_hit(
                        &SearchItem {
                            workspace: entry.workspace,
                            resource: entry.resource,
                            title: entry.title.to_string(),
                            snippet: None,
                            line: None,
                        },
                        window,
                        cx,
                    );
                }
            })
            .ok();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.previous_focus.clone();
        let workbench = self.workbench.clone();
        window.close_dialog(cx);
        workbench
            .update(cx, |this, cx| this.return_focus(previous, window, cx))
            .ok();
    }

    fn render_preview_pane(&self, panel_height: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;
        let border = cx.theme().border;
        let surface = cx.theme().sidebar;

        let Some(entry) = self.displayed.get(self.selected_row) else {
            return v_flex()
                .id("quick-open-preview")
                .test_support()
                .flex_1()
                .min_w_0()
                .h(panel_height)
                .border_l_1()
                .border_color(border)
                .rounded_r(cx.theme().radius_lg)
                .bg(surface)
                .items_center()
                .justify_center()
                .px_4()
                .child(
                    Label::new(tr("quick_open.select_to_preview"))
                        .text_xs()
                        .text_color(muted),
                )
                .into_any_element();
        };

        let header_icon: AnyElement = if entry.is_folder {
            Icon::new(IconName::Folder)
                .small()
                .text_color(muted)
                .into_any_element()
        } else {
            Icon::new(Lucide::FileText)
                .small()
                .text_color(muted)
                .into_any_element()
        };

        let header = v_flex()
            .flex_none()
            .px_4()
            .py_3()
            .gap_0p5()
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(header_icon)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_semibold()
                            .text_color(foreground)
                            .child(entry.title.clone()),
                    ),
            )
            .when(!entry.detail.is_empty(), |col| {
                col.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(entry.detail.clone()),
                )
            });

        let body: AnyElement = if entry.is_folder {
            if entry.children.is_empty() {
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("quick_open.empty_folder"))
                    .into_any_element()
            } else {
                v_flex()
                    .gap_1()
                    .children(entry.children.iter().take(MAX_FOLDER_CHILDREN).map(|name| {
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .text_color(foreground)
                            .child(Icon::new(Lucide::FileText).xsmall().text_color(muted))
                            .child(div().truncate().child(name.clone()))
                    }))
                    .into_any_element()
            }
        } else {
            let key = (entry.workspace, entry.resource);
            match self.previews.get(&key) {
                None | Some(PreviewState::Loading) => div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("quick_open.loading"))
                    .into_any_element(),
                Some(PreviewState::Failed(err)) => div()
                    .text_xs()
                    .text_color(muted)
                    .child(err.clone())
                    .into_any_element(),
                Some(PreviewState::Ready(text)) => {
                    if text.trim().is_empty() {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr("quick_open.empty_document"))
                            .into_any_element()
                    } else {
                        self.render_preview_lines(text, cx)
                    }
                }
            }
        };

        v_flex()
            .id("quick-open-preview")
            .test_support()
            .flex_1()
            .min_w_0()
            .h(panel_height)
            .border_l_1()
            .border_color(border)
            .rounded_r(cx.theme().radius_lg)
            .bg(surface)
            .child(header)
            .child(
                div()
                    .id("quick-open-preview-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .py_3()
                    .child(body),
            )
            .into_any_element()
    }

    fn render_preview_lines(&self, text: &str, cx: &App) -> AnyElement {
        let parsed = Self::strip_tags_for_highlight(self.query.trim());
        let lines: Vec<&str> = text.lines().collect();

        // Jump the preview window near the first matching line when the query
        // matched far down in a long document.
        let first_hit_line = if !parsed.is_empty() {
            lines
                .iter()
                .position(|line| !line_match_positions(&parsed, line).is_empty())
        } else {
            None
        };
        let start_line = match first_hit_line {
            Some(idx) if idx > 16 => idx.saturating_sub(4),
            _ => 0,
        };
        let end_line = (start_line + MAX_PREVIEW_LINES).min(lines.len());

        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;
        let highlight_style = HighlightStyle {
            color: Some(cx.theme().primary),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };

        v_flex()
            .w_full()
            .gap_0p5()
            .when(start_line > 0, |col| {
                col.child(div().text_xs().text_color(muted).child("…"))
            })
            .children(lines[start_line..end_line].iter().map(|&line| {
                if line.is_empty() {
                    return div().h(rems(0.6)).into_any_element();
                }
                let is_heading = line.trim_start().starts_with('#');
                let positions = line_match_positions(&parsed, line);
                let ranges = highlight_ranges(line, &positions);
                let content: AnyElement = if ranges.is_empty() {
                    SharedString::from(line.to_owned()).into_any_element()
                } else {
                    let spans: Vec<(std::ops::Range<usize>, HighlightStyle)> = ranges
                        .into_iter()
                        .map(|range| (range, highlight_style))
                        .collect();
                    StyledText::new(SharedString::from(line.to_owned()))
                        .with_highlights(spans)
                        .into_any_element()
                };
                div()
                    .w_full()
                    .text_xs()
                    .line_height(rems(1.35))
                    .when(is_heading, |d| d.font_semibold().text_color(foreground))
                    .when(!is_heading, |d| d.text_color(foreground))
                    .child(content)
                    .into_any_element()
            }))
            .when(end_line < lines.len(), |col| {
                col.child(div().text_xs().text_color(muted).child("…"))
            })
            .into_any_element()
    }
}

impl<B: Hooks> Render for QuickOpenView<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live_query = self.command.read(cx).query(cx).to_string();
        if live_query != self.query {
            self.on_query_changed(live_query, window, cx);
        }
        let geom = modal_geometry(window, px(880.), true);
        let show_preview = geom.show_preview;
        let panel_height = geom.panel_height;
        let list_max_h = geom.list_max_h;
        let this = cx.entity().downgrade();
        let muted = cx.theme().muted_foreground;
        let body_tag = tr("quick_open.body_match");

        let items = self.displayed.iter().map(|entry| {
            let title = entry.title.clone();
            let detail = entry.detail.clone();
            let title_pos = entry.title_positions.clone();
            let detail_pos = entry.detail_positions.clone();
            let is_folder = entry.is_folder;
            let body_hit = entry.body_hit;
            let body_tag = body_tag.clone();

            CommandItem::new().label(title.clone()).child(move |_, cx| {
                let icon: AnyElement = if is_folder {
                    Icon::new(IconName::Folder)
                        .xsmall()
                        .text_color(muted)
                        .into_any_element()
                } else if body_hit {
                    Icon::new(IconName::Search)
                        .xsmall()
                        .text_color(muted)
                        .into_any_element()
                } else {
                    Icon::new(Lucide::FileText)
                        .xsmall()
                        .text_color(muted)
                        .into_any_element()
                };
                let secondary = if !detail.is_empty() {
                    Some(highlighted_detail(detail.clone(), &detail_pos, cx))
                } else if body_hit {
                    Some(
                        Label::new(body_tag.clone())
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .into_any_element(),
                    )
                } else {
                    None
                };
                h_flex()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(icon)
                            .child(div().flex_1().min_w_0().truncate().child(highlighted_text(
                                title.clone(),
                                &title_pos,
                                cx,
                            ))),
                    )
                    .when_some(secondary, |row, sec| {
                        row.child(div().flex_none().child(sec))
                    })
            })
        });

        let matched_count = self.displayed.len();
        let total_count = self.local_docs.len().max(matched_count);
        let syntax_hint = tr("quick_open.syntax_hint");

        let query_this = this.clone();
        let select_this = this.clone();
        let confirm_this = this.clone();
        let cancel_this = this;

        let palette = Palette::new(&self.command)
            .themed(&chain(&["window", "dialog", "command-palette"]), cx)
            .bordered(false)
            .bg(cx.theme().transparent)
            .large()
            .h_full()
            .placeholder(tr("tabs.type_document"))
            .aria_label(tr("command.go_to_document"))
            .filterable(false)
            .max_h(list_max_h)
            .items(items)
            .footer(move |_, _, cx| {
                match_count_footer(
                    matched_count,
                    total_count,
                    show_preview.then(|| syntax_hint.clone()),
                    cx,
                )
            })
            .on_query(move |query, window, cx| {
                let query = query.to_owned();
                query_this
                    .update(cx, |view, cx| view.on_query_changed(query, window, cx))
                    .ok();
            })
            .on_select(move |path, window, cx| {
                select_this
                    .update(cx, |view, cx| view.on_select_row(path.row, window, cx))
                    .ok();
            })
            .on_confirm(move |path, window, cx| {
                confirm_this
                    .update(cx, |view, cx| view.confirm_row(path.row, window, cx))
                    .ok();
            })
            .on_cancel(move |window, cx| {
                cancel_this
                    .update(cx, |view, cx| view.cancel(window, cx))
                    .ok();
            });

        h_flex()
            .id("quick-open-modal")
            .test_support()
            .w_full()
            .h(panel_height)
            .items_stretch()
            .overflow_hidden()
            .child(
                v_flex()
                    .h_full()
                    .when(show_preview, |d| d.w(px(380.)).flex_none())
                    .when(!show_preview, |d| d.flex_1().min_w_0())
                    .child(palette),
            )
            .when(show_preview, |row| {
                row.child(self.render_preview_pane(panel_height, cx))
            })
    }
}
