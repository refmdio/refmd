//! The arrangement of open documents: panes side by side or stacked, each
//! with its tabs, the active tab of each pane, and how each tab shows its
//! document. The layout is a device setting of the account and is restored
//! when the application starts again.

use serde_json::{Value, json};

use crate::shared::model::ItemId;

/// The name of the device setting that holds the layout.
pub const SETTING: &str = "layout";

/// The name of the device setting that holds per-workspace layouts.
pub const WORKSPACE_LAYOUTS_SETTING: &str = "workspace_layouts";

/// The version of the stored layout; a layout of another version is not
/// read, and the window starts with an empty pane.
const VERSION: u64 = 2;

/// The version of the stored per-workspace layout map.
const WORKSPACE_LAYOUTS_VERSION: u64 = 1;

/// How a tab shows its document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Plain Markdown: the text, edited as it is.
    #[default]
    Source,
    /// Rendered editing: the rendered document, with the text of the block
    /// under the caret.
    Rendered,
    /// The view: the rendered document, read-only.
    Preview,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Mode::Source => "source",
            Mode::Rendered => "rendered",
            Mode::Preview => "preview",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "source" => Some(Mode::Source),
            "rendered" => Some(Mode::Rendered),
            "preview" => Some(Mode::Preview),
            _ => None,
        }
    }
}

/// A document a tab showed, to go back or forward to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub workspace: ItemId,
    pub resource: ItemId,
    pub title: String,
}

/// A tab of a pane: a document, or nothing yet in a new tab, which offers
/// to create a document or go to one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    /// The document shown, with the title shown until its current title is
    /// known; `None` in a new tab.
    pub page: Option<Visit>,
    /// Or a view of a plugin's own, not of a document (docs/plugins.md,
    /// section 5.8).
    pub plugin_view: Option<PluginTab>,
    pub mode: Mode,
    /// The documents the tab showed before, the latest last, and those it
    /// went back from, while the application runs.
    pub back: Vec<Visit>,
    pub forward: Vec<Visit>,
}

/// A plugin's view in a tab: the plugin, the view, its title, and optionally
/// an attachment `(document_id, attachment_id)` for an attachment viewer (6.19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginTab {
    pub plugin: String,
    pub view: String,
    pub title: String,
    /// Dynamic title returned by the plugin's latest view answer (not persisted).
    pub dynamic_title: Option<String>,
    pub attachment: Option<(String, String)>,
}

impl Tab {
    pub fn new(workspace: ItemId, resource: ItemId, title: impl Into<String>) -> Self {
        Self {
            page: Some(Visit {
                workspace,
                resource,
                title: title.into(),
            }),
            plugin_view: None,
            mode: Mode::default(),
            back: Vec::new(),
            forward: Vec::new(),
        }
    }

    /// A new tab, showing no document yet.
    pub fn blank() -> Self {
        Self {
            page: None,
            plugin_view: None,
            mode: Mode::default(),
            back: Vec::new(),
            forward: Vec::new(),
        }
    }

    /// A plugin's view.
    pub fn plugin(view: PluginTab) -> Self {
        Self {
            plugin_view: Some(view),
            ..Self::blank()
        }
    }

    /// Whether the tab shows nothing yet.
    pub fn is_blank(&self) -> bool {
        self.page.is_none() && self.plugin_view.is_none()
    }

    /// Shows another document in the tab, as following a link does; the
    /// document shown before, if any, is the one to go back to.
    fn show(&mut self, visit: Visit) {
        self.plugin_view = None;
        if let Some(current) = self.page.replace(visit) {
            self.back.push(current);
        }
    }

    /// The workspace and resource of the document shown, if any.
    pub fn document(&self) -> Option<(ItemId, ItemId)> {
        self.page
            .as_ref()
            .map(|page| (page.workspace, page.resource))
    }

    /// Whether this tab holds a device-local temporary note.
    pub fn is_scratch(&self) -> bool {
        self.document()
            .is_some_and(|(workspace, _)| crate::shared::scratch::is_scratch_workspace(workspace))
    }
}

/// Identifies a pane while the application runs.
/// How a document opens: as plain Markdown, as the view, as both side by
/// side in two panes, or for rendered editing. The user chooses it in the
/// settings, for this device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenMode {
    #[default]
    Plain,
    View,
    /// Plain Markdown in the pane, and the view in a pane to its right that
    /// follows it.
    Split,
    Rendered,
}

/// The device setting that keeps the open mode.
pub const OPEN_MODE_SETTING: &str = "open_mode";
/// Federated handle localpart chosen during onboarding and pending server claim.
pub const PENDING_HANDLE_SETTING: &str = "pending_federated_handle";

impl OpenMode {
    pub const ALL: [OpenMode; 4] = [
        OpenMode::Plain,
        OpenMode::View,
        OpenMode::Split,
        OpenMode::Rendered,
    ];

    pub fn tag(self) -> &'static str {
        match self {
            OpenMode::Plain => "plain",
            OpenMode::View => "view",
            OpenMode::Split => "split",
            OpenMode::Rendered => "rendered",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.tag() == tag)
    }

    /// The mode of the pane a document opens in.
    pub fn mode(self) -> Mode {
        match self {
            OpenMode::Plain | OpenMode::Split => Mode::Source,
            OpenMode::View => Mode::Preview,
            OpenMode::Rendered => Mode::Rendered,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PaneId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pane {
    pub id: PaneId,
    pub tabs: Vec<Tab>,
    /// The index of the shown tab; zero when the pane is empty.
    pub active: usize,
    /// The pane whose document this one shows as the view, in a split view.
    pub follows: Option<PaneId>,
}

impl Pane {
    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn position(&self, document: (ItemId, ItemId)) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.document() == Some(document))
    }
}

/// Which way the panes of a split are arranged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Side by side.
    Row,
    /// One above the other.
    Column,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Pane(Pane),
    Split { axis: Axis, children: Vec<Node> },
}

/// A side of a pane, where a tab or document dropped near it opens in a new
/// pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    fn axis(self) -> Axis {
        match self {
            Side::Left | Side::Right => Axis::Row,
            Side::Top | Side::Bottom => Axis::Column,
        }
    }

    fn before(self) -> bool {
        matches!(self, Side::Left | Side::Top)
    }
}

/// The panes of the window and the one that has focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub root: Node,
    pub focused: PaneId,
    next: u32,
}

impl Default for Layout {
    /// One pane with a new tab.
    fn default() -> Self {
        Self {
            root: Node::Pane(Pane {
                id: PaneId(1),
                tabs: vec![Tab::blank()],
                active: 0,
                follows: None,
            }),
            focused: PaneId(1),
            next: 2,
        }
    }
}

impl Layout {
    /// The panes in reading order: left to right, top to bottom.
    pub fn panes(&self) -> Vec<&Pane> {
        fn collect<'a>(node: &'a Node, panes: &mut Vec<&'a Pane>) {
            match node {
                Node::Pane(pane) => panes.push(pane),
                Node::Split { children, .. } => {
                    for child in children {
                        collect(child, panes);
                    }
                }
            }
        }
        let mut panes = Vec::new();
        collect(&self.root, &mut panes);
        panes
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes().into_iter().find(|pane| pane.id == id)
    }

    pub(crate) fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        fn find(node: &mut Node, id: PaneId) -> Option<&mut Pane> {
            match node {
                Node::Pane(pane) if pane.id == id => Some(pane),
                Node::Pane(_) => None,
                Node::Split { children, .. } => children.iter_mut().find_map(|c| find(c, id)),
            }
        }
        find(&mut self.root, id)
    }

    pub fn focused_pane(&self) -> &Pane {
        self.pane(self.focused)
            .or_else(|| self.panes().into_iter().next())
            .expect("a layout has a pane")
    }

    /// The tab shown in the focused pane.
    pub fn active_tab(&self) -> Option<&Tab> {
        self.focused_pane().active_tab()
    }

    /// Every open tab with its pane.
    pub fn tabs(&self) -> Vec<(PaneId, usize, &Tab)> {
        self.panes()
            .into_iter()
            .flat_map(|pane| {
                pane.tabs
                    .iter()
                    .enumerate()
                    .map(move |(index, tab)| (pane.id, index, tab))
            })
            .collect()
    }

    /// Opens a document in a new tab of the focused pane, or in the shown
    /// tab if it is a new one, or shows the document's tab if it is open
    /// there already; a tab without a document opens a new tab.
    pub fn open(&mut self, tab: Tab) {
        let focused = self.focused;
        let pane = self.pane_mut(focused).expect("the focused pane exists");
        let shown = match (&tab.page, &tab.plugin_view) {
            (Some(_), _) => tab.document().and_then(|document| pane.position(document)),
            (None, Some(view)) => pane.tabs.iter().position(|current| {
                current
                    .plugin_view
                    .as_ref()
                    .is_some_and(|open| open.plugin == view.plugin && open.view == view.view)
            }),
            (None, None) => None,
        };
        if let Some(index) = shown {
            pane.active = index;
            return;
        }
        if !tab.is_blank()
            && let Some(blank) = pane
                .tabs
                .get_mut(pane.active)
                .filter(|current| current.is_blank())
        {
            *blank = tab;
            return;
        }
        let index = if pane.tabs.is_empty() {
            0
        } else {
            pane.active + 1
        };
        pane.tabs.insert(index, tab);
        pane.active = index;
    }

    /// Shows a document in the focused pane's tab in place of the one it
    /// shows, which the tab can go back to; or shows the document's tab, if
    /// the pane has one, or a new tab in an empty pane.
    pub fn navigate(&mut self, tab: Tab) {
        let focused = self.focused;
        let pane = self.pane_mut(focused).expect("the focused pane exists");
        let Some(visit) = tab.page.clone() else {
            return;
        };
        if let Some(index) = pane.position((visit.workspace, visit.resource)) {
            pane.active = index;
            return;
        }
        let Some(current) = pane.tabs.get_mut(pane.active) else {
            pane.tabs.push(tab);
            pane.active = 0;
            return;
        };
        current.forward.clear();
        current.mode = tab.mode;
        current.show(visit);
    }

    /// Shows a document in a pane as [`Layout::navigate`] does in the focused
    /// one, leaving focus where it is.
    pub fn navigate_in(&mut self, pane: PaneId, tab: Tab) {
        if self.pane(pane).is_none() {
            return;
        }
        let focused = self.focused;
        self.focused = pane;
        self.navigate(tab);
        self.focused = focused;
    }

    /// The pane that shows `leader`'s document as the view, in a split view.
    pub fn follower_of(&self, leader: PaneId) -> Option<PaneId> {
        self.panes()
            .into_iter()
            .find(|pane| pane.follows == Some(leader))
            .map(|pane| pane.id)
    }

    /// The pane whose document `pane` shows as the view, if it does.
    pub fn leader_of(&self, pane: PaneId) -> Option<PaneId> {
        self.pane(pane).and_then(|found| found.follows)
    }

    /// Makes `pane` show `leader`'s document as the view, or stop with none.
    pub fn set_follows(&mut self, pane: PaneId, leader: Option<PaneId>) {
        if let Some(found) = self.pane_mut(pane) {
            found.follows = leader.filter(|leader| *leader != pane);
        }
    }

    /// Each view that follows a pane, with the pane.
    pub fn pairs(&self) -> Vec<(PaneId, PaneId)> {
        self.panes()
            .into_iter()
            .filter_map(|pane| Some((pane.id, pane.follows?)))
            .collect()
    }

    /// Stops views following panes that are gone, or that follow views.
    pub fn unlink_missing(&mut self) {
        let ids: Vec<PaneId> = self.panes().iter().map(|pane| pane.id).collect();
        let leaders: Vec<(PaneId, PaneId)> = self.pairs();
        for (pane, leader) in leaders {
            let leader_follows = self.leader_of(leader).is_some();
            if !ids.contains(&leader) || leader_follows {
                self.set_follows(pane, None);
            }
        }
    }

    /// Shows the document the focused tab showed before; whether it had one.
    pub fn go_back(&mut self) -> bool {
        self.step(true)
    }

    /// Shows the document the focused tab went back from; whether it had one.
    pub fn go_forward(&mut self) -> bool {
        self.step(false)
    }

    fn step(&mut self, back: bool) -> bool {
        let focused = self.focused;
        let Some(pane) = self.pane_mut(focused) else {
            return false;
        };
        let active = pane.active;
        let Some(tab) = pane.tabs.get(active) else {
            return false;
        };
        let target = if back {
            tab.back.last()
        } else {
            tab.forward.last()
        }
        .cloned();
        // A document open in another tab of the pane is not shown twice.
        let Some(target) = target.filter(|target| {
            pane.position((target.workspace, target.resource))
                .is_none_or(|index| index == active)
        }) else {
            return false;
        };
        let tab = &mut pane.tabs[active];
        let Some(current) = tab.page.replace(target) else {
            return false;
        };
        if back {
            tab.back.pop();
            tab.forward.push(current);
        } else {
            tab.forward.pop();
            tab.back.push(current);
        }
        true
    }

    /// Shows a tab and gives its pane focus.
    pub fn activate(&mut self, pane: PaneId, index: usize) {
        if let Some(found) = self.pane_mut(pane)
            && index < found.tabs.len()
        {
            found.active = index;
            self.focused = pane;
        }
    }

    pub fn focus(&mut self, pane: PaneId) {
        if self.pane(pane).is_some() {
            self.focused = pane;
        }
    }

    /// Shows the next or previous tab of the focused pane.
    pub fn cycle_tab(&mut self, forward: bool) {
        let focused = self.focused;
        if let Some(pane) = self.pane_mut(focused)
            && !pane.tabs.is_empty()
        {
            let count = pane.tabs.len();
            pane.active = if forward {
                (pane.active + 1) % count
            } else {
                (pane.active + count - 1) % count
            };
        }
    }

    /// Gives focus to the next or previous pane.
    pub fn cycle_pane(&mut self, forward: bool) {
        let ids: Vec<PaneId> = self.panes().iter().map(|pane| pane.id).collect();
        if let Some(index) = ids.iter().position(|id| *id == self.focused) {
            let count = ids.len();
            self.focused = ids[if forward {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            }];
        }
    }

    /// Closes a tab; a pane left empty closes too unless it is the last.
    pub fn close(&mut self, pane: PaneId, index: usize) -> Option<Tab> {
        let found = self.pane_mut(pane)?;
        if index >= found.tabs.len() {
            return None;
        }
        let tab = found.tabs.remove(index);
        if found.active > index || found.active >= found.tabs.len() {
            found.active = found.active.saturating_sub(1);
        }
        if found.tabs.is_empty() {
            self.close_pane(pane);
        }
        // The last pane keeps a tab: a new one, once its last closes.
        if let Some(found) = self.pane_mut(pane)
            && found.tabs.is_empty()
        {
            found.tabs.push(Tab::blank());
            found.active = 0;
        }
        Some(tab)
    }

    /// Closes a pane and its tabs, unless it is the last pane.
    pub fn close_pane(&mut self, pane: PaneId) -> Vec<Tab> {
        let ids: Vec<PaneId> = self.panes().iter().map(|p| p.id).collect();
        if ids.len() < 2 {
            return Vec::new();
        }
        let position = ids.iter().position(|id| *id == pane);
        let tabs = take_pane(&mut self.root, pane).unwrap_or_default();
        normalize(&mut self.root);
        if self.focused == pane
            && let Some(position) = position
        {
            let remaining: Vec<PaneId> = self.panes().iter().map(|p| p.id).collect();
            self.focused = remaining[position.saturating_sub(1).min(remaining.len() - 1)];
        }
        tabs
    }

    /// Splits the focused pane: a new pane beside it, or below it, shows the
    /// same document, and takes focus.
    pub fn split(&mut self, axis: Axis) -> PaneId {
        let id = PaneId(self.next);
        self.next += 1;
        let focused = self.focused;
        let tabs: Vec<Tab> = self
            .focused_pane()
            .active_tab()
            .cloned()
            .into_iter()
            .collect();
        let new = Node::Pane(Pane {
            id,
            tabs,
            active: 0,
            follows: None,
        });
        insert_beside(&mut self.root, focused, axis, false, new);
        normalize(&mut self.root);
        self.focused = id;
        id
    }

    /// Moves a tab of `from` to `position` among the tabs of `to`, counted
    /// before the move, and shows it there with focus; in another pane that
    /// has the document open already, its tab there is shown instead.
    pub fn place_tab(&mut self, from: PaneId, index: usize, to: PaneId, position: usize) {
        let Some(tab) = self
            .pane(from)
            .and_then(|pane| pane.tabs.get(index).cloned())
        else {
            return;
        };
        if from == to {
            let pane = self.pane_mut(to).expect("the pane exists");
            let tab = pane.tabs.remove(index);
            let position = if position > index {
                position - 1
            } else {
                position
            };
            let position = position.min(pane.tabs.len());
            pane.tabs.insert(position, tab);
            pane.active = position;
            self.focused = to;
            return;
        }
        let Some(target) = self.pane_mut(to) else {
            return;
        };
        match tab
            .document()
            .and_then(|document| target.position(document))
        {
            Some(existing) => target.active = existing,
            None => {
                let position = position.min(target.tabs.len());
                target.tabs.insert(position, tab);
                target.active = position;
            }
        }
        self.close(from, index);
        self.focused = to;
    }

    /// Opens `tab` in a new pane on `side` of `target`, which takes focus.
    pub fn split_with(&mut self, target: PaneId, side: Side, tab: Tab) -> PaneId {
        let id = PaneId(self.next);
        self.next += 1;
        let new = Node::Pane(Pane {
            id,
            tabs: vec![tab],
            active: 0,
            follows: None,
        });
        insert_beside(&mut self.root, target, side.axis(), side.before(), new);
        normalize(&mut self.root);
        self.focused = id;
        id
    }

    /// Moves a tab of `from` into a new pane on `side` of `target`; a pane's
    /// only tab stays where it is when split against its own pane.
    pub fn split_tab(&mut self, from: PaneId, index: usize, target: PaneId, side: Side) {
        let Some(pane) = self.pane(from) else {
            return;
        };
        let Some(tab) = pane.tabs.get(index).cloned() else {
            return;
        };
        if from == target && pane.tabs.len() == 1 {
            return;
        }
        let new = self.split_with(target, side, tab);
        self.close(from, index);
        self.focused = new;
    }

    /// Moves a tab to another pane, after its active tab, or shows the
    /// document's tab there if it is open already.
    pub fn move_tab(&mut self, from: PaneId, index: usize, to: PaneId) {
        if from == to {
            return;
        }
        let Some(tab) = self
            .pane(from)
            .and_then(|pane| pane.tabs.get(index).cloned())
        else {
            return;
        };
        if self.pane(to).is_none() {
            return;
        }
        self.focused = to;
        self.open(tab);
        self.close(from, index);
        self.focused = to;
    }

    /// Moves the focused pane's active tab to the next pane, splitting the
    /// window when there is only one.
    pub fn move_to_next_pane(&mut self) {
        let from = self.focused;
        let Some(index) = self
            .focused_pane()
            .active_tab()
            .map(|_| self.focused_pane().active)
        else {
            return;
        };
        let ids: Vec<PaneId> = self.panes().iter().map(|pane| pane.id).collect();
        if ids.len() == 1 {
            if self.focused_pane().tabs.len() > 1 {
                self.split(Axis::Row);
                self.close(from, index);
            }
            return;
        }
        let position = ids.iter().position(|id| *id == from).unwrap_or(0);
        let to = ids[(position + 1) % ids.len()];
        self.move_tab(from, index, to);
    }

    pub fn set_mode(&mut self, pane: PaneId, index: usize, mode: Mode) {
        if let Some(tab) = self.pane_mut(pane).and_then(|p| p.tabs.get_mut(index)) {
            tab.mode = mode;
        }
    }

    /// Updates the title remembered for a document's tabs.
    pub fn set_title(&mut self, document: (ItemId, ItemId), title: &str) {
        fn visit(node: &mut Node, document: (ItemId, ItemId), title: &str) {
            match node {
                Node::Pane(pane) => {
                    for page in pane.tabs.iter_mut().filter_map(|tab| tab.page.as_mut()) {
                        if (page.workspace, page.resource) == document && page.title != title {
                            title.clone_into(&mut page.title);
                        }
                    }
                }
                Node::Split { children, .. } => {
                    for child in children {
                        visit(child, document, title);
                    }
                }
            }
        }
        visit(&mut self.root, document, title);
    }

    /// Collects unique temporary note tabs open anywhere in this layout, in
    /// reading order.
    pub fn scratch_tabs(&self) -> Vec<Tab> {
        let mut seen = std::collections::BTreeSet::new();
        let mut result = Vec::new();
        for (_, _, tab) in self.tabs() {
            if tab.is_scratch()
                && let Some((_, resource)) = tab.document()
                && seen.insert(resource)
            {
                result.push(tab.clone());
            }
        }
        result
    }

    /// Replaces the tab at `(pane, index)` in place.
    pub fn replace_tab(&mut self, pane: PaneId, index: usize, tab: Tab) -> bool {
        let Some(target) = self.pane_mut(pane) else {
            return false;
        };
        if index >= target.tabs.len() {
            return false;
        }
        target.tabs[index] = tab;
        true
    }

    /// Whether this layout has only a single pane with blank tabs.
    pub fn is_empty(&self) -> bool {
        self.panes().len() == 1 && self.tabs().iter().all(|(_, _, tab)| tab.is_blank())
    }

    /// Closes tabs that do not satisfy `keep`.
    pub fn retain(&mut self, keep: impl Fn(&Tab) -> bool) {
        let closing: Vec<(PaneId, usize)> = self
            .tabs()
            .into_iter()
            .filter(|(_, _, tab)| !keep(tab))
            .map(|(pane, index, _)| (pane, index))
            .collect();
        for (pane, index) in closing.into_iter().rev() {
            self.close(pane, index);
        }
    }

    /// Keeps only tabs belonging to `workspace` (plus blank tabs and
    /// workspace-scoped plugin tabs that are not bound to another workspace's
    /// attachment), and strips cross-workspace back/forward history.
    pub fn retain_workspace(&mut self, workspace: ItemId) {
        self.retain(|tab| {
            if let Some((ws, _)) = tab.document() {
                return ws == workspace;
            }
            if let Some(plugin) = &tab.plugin_view
                && let Some((doc_id, _)) = &plugin.attachment
            {
                return crate::shared::plugins::parse_document_id(doc_id)
                    .is_some_and(|(ws, _)| ws == workspace);
            }
            true
        });
        fn strip_history(node: &mut Node, workspace: ItemId) {
            match node {
                Node::Pane(pane) => {
                    for tab in &mut pane.tabs {
                        tab.back.retain(|visit| visit.workspace == workspace);
                        tab.forward.retain(|visit| visit.workspace == workspace);
                    }
                }
                Node::Split { children, .. } => {
                    for child in children {
                        strip_history(child, workspace);
                    }
                }
            }
        }
        strip_history(&mut self.root, workspace);
        self.unlink_missing();
    }

    /// The layout as a JSON value for device storage.
    pub fn to_value(&self) -> Value {
        let focused = self
            .panes()
            .iter()
            .position(|pane| pane.id == self.focused)
            .unwrap_or(0);
        let ids: Vec<PaneId> = self.panes().iter().map(|pane| pane.id).collect();
        json!({ "version": VERSION, "focused": focused, "root": node_json(&self.root, &ids) })
    }

    /// A layout parsed from a stored JSON value, or `None` if invalid.
    pub fn from_value(value: &Value) -> Option<Self> {
        if value["version"].as_u64() != Some(VERSION) {
            return None;
        }
        let mut next = 1;
        let mut root = node_from_json(&value["root"], &mut next, 0)?;
        normalize(&mut root);
        if let Node::Pane(pane) = &mut root
            && pane.tabs.is_empty()
        {
            pane.tabs.push(Tab::blank());
            pane.active = 0;
        }
        let mut layout = Self {
            root,
            focused: PaneId(1),
            next,
        };
        layout.unlink_missing();
        let ids: Vec<PaneId> = layout.panes().iter().map(|pane| pane.id).collect();
        let focused = value["focused"].as_u64().unwrap_or(0) as usize;
        layout.focused = ids.get(focused).copied().unwrap_or(ids[0]);
        Some(layout)
    }

    /// The layout as stored in the device setting.
    pub fn to_json(&self) -> String {
        self.to_value().to_string()
    }

    /// A stored layout, or `None` if it cannot be read.
    pub fn from_json(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        Self::from_value(&value)
    }
}

/// Serializes per-workspace layouts for device storage.
pub fn workspace_layouts_to_json(layouts: &std::collections::BTreeMap<ItemId, Layout>) -> String {
    let mut map = serde_json::Map::new();
    for (workspace, layout) in layouts {
        if !layout.is_empty() {
            map.insert(workspace.encode(), layout.to_value());
        }
    }
    json!({
        "version": WORKSPACE_LAYOUTS_VERSION,
        "workspaces": map,
    })
    .to_string()
}

/// Parses per-workspace layouts from device storage.
pub fn workspace_layouts_from_json(text: &str) -> std::collections::BTreeMap<ItemId, Layout> {
    let mut result = std::collections::BTreeMap::new();
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return result;
    };
    if value["version"].as_u64() != Some(WORKSPACE_LAYOUTS_VERSION) {
        return result;
    }
    let Some(workspaces) = value["workspaces"].as_object() else {
        return result;
    };
    for (key, layout_value) in workspaces {
        if let Some(workspace) = ItemId::decode(key)
            && let Some(mut layout) = Layout::from_value(layout_value)
        {
            layout.retain_workspace(workspace);
            if !layout.is_empty() {
                result.insert(workspace, layout);
            }
        }
    }
    result
}

fn take_pane(node: &mut Node, id: PaneId) -> Option<Vec<Tab>> {
    let Node::Split { children, .. } = node else {
        return None;
    };
    if let Some(index) = children
        .iter()
        .position(|child| matches!(child, Node::Pane(pane) if pane.id == id))
    {
        let Node::Pane(pane) = children.remove(index) else {
            unreachable!()
        };
        return Some(pane.tabs);
    }
    children.iter_mut().find_map(|child| take_pane(child, id))
}

/// Puts `new` beside the pane `id` along `axis`, before or after it;
/// `new` comes back if the pane is not under `node`.
fn insert_beside(node: &mut Node, id: PaneId, axis: Axis, before: bool, new: Node) -> Option<Node> {
    match node {
        Node::Pane(pane) if pane.id == id => {
            let old = std::mem::replace(
                node,
                Node::Split {
                    axis,
                    children: Vec::new(),
                },
            );
            if let Node::Split { children, .. } = node {
                if before {
                    children.extend([new, old]);
                } else {
                    children.extend([old, new]);
                }
            }
            None
        }
        Node::Pane(_) => Some(new),
        Node::Split {
            axis: own,
            children,
        } => {
            let own = *own;
            let mut new = Some(new);
            for index in 0..children.len() {
                let Some(item) = new.take() else { break };
                let direct = matches!(&children[index], Node::Pane(pane) if pane.id == id);
                if direct && own == axis {
                    children.insert(if before { index } else { index + 1 }, item);
                    return None;
                }
                new = insert_beside(&mut children[index], id, axis, before, item);
            }
            new
        }
    }
}

/// Removes empty splits, replaces a split of one by its child, and merges a
/// split into its parent when both go the same way.
fn normalize(node: &mut Node) {
    if let Node::Split { axis, children } = node {
        for child in children.iter_mut() {
            normalize(child);
        }
        children
            .retain(|child| !matches!(child, Node::Split { children, .. } if children.is_empty()));
        let axis = *axis;
        let mut flattened = Vec::with_capacity(children.len());
        for child in children.drain(..) {
            match child {
                Node::Split {
                    axis: inner,
                    children: grandchildren,
                } if inner == axis => flattened.extend(grandchildren),
                other => flattened.push(other),
            }
        }
        *children = flattened;
        if children.len() == 1 {
            let only = children.pop().expect("one child");
            *node = only;
        }
    }
}

/// A node as stored; `ids` are the panes in reading order, by which a pane
/// names the one it follows.
fn node_json(node: &Node, ids: &[PaneId]) -> Value {
    match node {
        Node::Pane(pane) => json!({
            "pane": {
                "active": pane.active,
                "follows": pane.follows.and_then(|leader| ids.iter().position(|id| *id == leader)),
                // A new tab is kept with its mode alone.
                "tabs": pane.tabs.iter().map(|tab| match (&tab.page, &tab.plugin_view) {
                    (Some(page), _) => json!({
                        "workspace": page.workspace.encode(),
                        "resource": page.resource.encode(),
                        "title": page.title,
                        "mode": tab.mode.name(),
                    }),
                    (None, Some(view)) => json!({
                        "plugin": view.plugin,
                        "view": view.view,
                        "title": view.title,
                    }),
                    (None, None) => json!({ "mode": tab.mode.name() }),
                }).collect::<Vec<_>>(),
            }
        }),
        Node::Split { axis, children } => json!({
            "split": {
                "axis": match axis { Axis::Row => "row", Axis::Column => "column" },
                "children": children.iter().map(|child| node_json(child, ids)).collect::<Vec<_>>(),
            }
        }),
    }
}

fn node_from_json(value: &Value, next: &mut u32, depth: usize) -> Option<Node> {
    if depth > 16 {
        return None;
    }
    if let Some(pane) = value.get("pane") {
        let tabs: Vec<Tab> = pane["tabs"]
            .as_array()?
            .iter()
            .filter_map(|tab| {
                let page = match (tab.get("workspace"), tab.get("resource")) {
                    (None, None) => None,
                    (workspace, resource) => Some(Visit {
                        workspace: ItemId::decode(workspace?.as_str()?)?,
                        resource: ItemId::decode(resource?.as_str()?)?,
                        title: tab["title"].as_str().unwrap_or_default().to_owned(),
                    }),
                };
                let plugin_view = match (tab["plugin"].as_str(), tab["view"].as_str()) {
                    (Some(plugin), Some(view)) if page.is_none() => Some(PluginTab {
                        plugin: plugin.to_owned(),
                        view: view.to_owned(),
                        title: tab["title"].as_str().unwrap_or_default().to_owned(),
                        dynamic_title: None,
                        attachment: None,
                    }),
                    _ => None,
                };
                Some(Tab {
                    page,
                    plugin_view,
                    mode: tab["mode"]
                        .as_str()
                        .and_then(Mode::from_name)
                        .unwrap_or_default(),
                    back: Vec::new(),
                    forward: Vec::new(),
                })
            })
            .collect();
        let active =
            (pane["active"].as_u64().unwrap_or(0) as usize).min(tabs.len().saturating_sub(1));
        let id = PaneId(*next);
        *next += 1;
        // The pane it follows, by its place among the panes, which their
        // ids follow as they are read.
        let follows = pane["follows"]
            .as_u64()
            .and_then(|index| u32::try_from(index + 1).ok())
            .map(PaneId);
        return Some(Node::Pane(Pane {
            id,
            tabs,
            active,
            follows,
        }));
    }
    let split = value.get("split")?;
    let axis = match split["axis"].as_str()? {
        "row" => Axis::Row,
        "column" => Axis::Column,
        _ => return None,
    };
    let children: Vec<Node> = split["children"]
        .as_array()?
        .iter()
        .filter_map(|child| node_from_json(child, next, depth + 1))
        .collect();
    if children.is_empty() {
        return None;
    }
    Some(Node::Split { axis, children })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(byte: u8) -> Tab {
        Tab::new(ItemId([1; 16]), ItemId([byte; 16]), format!("Doc {byte}"))
    }

    /// Opening a document shows it in the tab, which goes back and forward
    /// through what it showed; a document open in another tab is shown
    /// there rather than twice.
    #[test]
    fn a_tab_goes_back_and_forward_through_what_it_showed() {
        let mut layout = Layout::default();
        let resource = |layout: &Layout| {
            layout
                .active_tab()
                .and_then(Tab::document)
                .map(|(_, resource)| resource.0[0])
        };
        assert!(!layout.go_back());
        layout.navigate(tab(2));
        layout.navigate(tab(3));
        layout.navigate(tab(4));
        assert_eq!(layout.focused_pane().tabs.len(), 1);
        assert_eq!(resource(&layout), Some(4));
        assert!(layout.go_back());
        assert!(layout.go_back());
        assert_eq!(resource(&layout), Some(2));
        assert_eq!(
            layout.active_tab().unwrap().page.as_ref().unwrap().title,
            "Doc 2"
        );
        assert!(!layout.go_back());
        assert!(layout.go_forward());
        assert_eq!(resource(&layout), Some(3));
        // Going somewhere new forgets where it went back from.
        layout.navigate(tab(5));
        assert!(!layout.go_forward());
        assert!(layout.go_back());
        assert_eq!(resource(&layout), Some(3));
        // A document with a tab of its own is shown in that tab.
        layout.open(tab(6));
        layout.navigate(tab(3));
        assert_eq!(layout.focused_pane().tabs.len(), 2);
        assert_eq!(resource(&layout), Some(3));
    }

    /// The titles of each pane's tabs, and the focused pane's place.
    fn arrangement(layout: &Layout) -> (Vec<Vec<String>>, usize) {
        let panes = layout.panes();
        let titles = panes
            .iter()
            .map(|pane| {
                pane.tabs
                    .iter()
                    .map(|tab| {
                        tab.page
                            .as_ref()
                            .map(|page| page.title.clone())
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .collect();
        let focused = panes
            .iter()
            .position(|pane| pane.id == layout.focused)
            .unwrap();
        (titles, focused)
    }

    /// Dragging a tab puts it where it is dropped: among its pane's tabs,
    /// among another pane's, which shows the document's tab if it has one
    /// already, or in a new pane on a side of a pane.
    #[test]
    fn tabs_are_placed_and_split_where_they_are_dropped() {
        let mut layout = Layout::default();
        layout.open(tab(2));
        layout.open(tab(3));
        layout.open(tab(4));
        let first = layout.focused;
        layout.place_tab(first, 2, first, 0);
        assert_eq!(
            arrangement(&layout),
            (
                vec![vec!["Doc 4".into(), "Doc 2".into(), "Doc 3".into()]],
                0
            )
        );
        assert_eq!(layout.focused_pane().active, 0);
        layout.place_tab(first, 0, first, 3);
        assert_eq!(
            arrangement(&layout).0,
            [vec!["Doc 2".to_owned(), "Doc 3".into(), "Doc 4".into()]]
        );

        // On the left of its own pane, in a new pane, which takes focus.
        layout.split_tab(first, 2, first, Side::Left);
        assert_eq!(
            arrangement(&layout),
            (
                vec![vec!["Doc 4".into()], vec!["Doc 2".into(), "Doc 3".into()]],
                0
            )
        );
        let left = layout.focused;
        // A pane's only tab stays where it is against its own pane.
        layout.split_tab(left, 0, left, Side::Bottom);
        assert_eq!(layout.panes().len(), 2);

        // Into the other pane, before its second tab; the pane it left
        // closes.
        layout.place_tab(left, 0, first, 1);
        assert_eq!(
            arrangement(&layout),
            (
                vec![vec!["Doc 2".into(), "Doc 4".into(), "Doc 3".into()]],
                0
            )
        );

        // Below, then a document the other pane has open shows its tab.
        layout.split_tab(first, 0, first, Side::Bottom);
        let below = layout.focused;
        assert_eq!(
            arrangement(&layout),
            (
                vec![vec!["Doc 4".into(), "Doc 3".into()], vec!["Doc 2".into()]],
                1
            )
        );
        layout.open(tab(3));
        layout.place_tab(below, 1, first, 0);
        assert_eq!(
            arrangement(&layout),
            (
                vec![vec!["Doc 4".into(), "Doc 3".into()], vec!["Doc 2".into()]],
                0
            )
        );
        assert_eq!(layout.focused_pane().active, 1);
    }

    /// A new tab shows no document until one is opened, which shows in it,
    /// whether it is opened in place or in a new tab; the layout keeps it.
    #[test]
    fn a_new_tab_takes_the_next_document() {
        let mut layout = Layout::default();
        layout.open(tab(2));
        layout.open(Tab::blank());
        assert_eq!(layout.focused_pane().tabs.len(), 2);
        assert_eq!(layout.active_tab().unwrap().document(), None);
        let restored = Layout::from_json(&layout.to_json()).unwrap();
        assert_eq!(restored.focused_pane().tabs[1].page, None);
        layout.navigate(tab(3));
        assert_eq!(layout.focused_pane().tabs.len(), 2);
        assert_eq!(
            layout.active_tab().unwrap().document(),
            Some((ItemId([1; 16]), ItemId([3; 16])))
        );
        assert!(!layout.go_back(), "nothing before the new tab's document");
        layout.open(Tab::blank());
        layout.open(tab(4));
        assert_eq!(layout.focused_pane().tabs.len(), 3);
    }

    #[test]
    fn opening_a_document_again_shows_its_tab() {
        let mut layout = Layout::default();
        layout.open(tab(2));
        layout.open(tab(3));
        layout.open(tab(2));
        let pane = layout.focused_pane();
        assert_eq!(pane.tabs.len(), 2);
        assert_eq!(pane.active_tab(), Some(&tab(2)));
        // A new tab opens after the active one.
        layout.open(tab(4));
        let titles: Vec<&str> = layout
            .focused_pane()
            .tabs
            .iter()
            .map(|t| t.page.as_ref().unwrap().title.as_str())
            .collect();
        assert_eq!(titles, ["Doc 2", "Doc 4", "Doc 3"]);
    }

    #[test]
    fn splits_move_tabs_and_close_empty_panes() {
        let mut layout = Layout::default();
        layout.open(tab(2));
        layout.open(tab(3));
        let first = layout.focused;
        let second = layout.split(Axis::Row);
        assert_eq!(layout.panes().len(), 2);
        assert_eq!(layout.focused, second);
        assert_eq!(layout.active_tab(), Some(&tab(3)));

        // Splitting again the same way adds a third pane to the same row.
        let third = layout.split(Axis::Row);
        assert!(
            matches!(&layout.root, Node::Split { axis: Axis::Row, children } if children.len() == 3)
        );
        // Splitting the other way nests a column.
        layout.split(Axis::Column);
        assert_eq!(layout.panes().len(), 4);

        layout.move_tab(first, 0, third);
        assert_eq!(layout.pane(first).unwrap().tabs, [tab(3)]);
        assert_eq!(layout.focused, third);

        // Closing the last tab of a pane closes the pane.
        layout.close(second, 0);
        assert!(layout.pane(second).is_none());
        layout.close_pane(third);
        assert_eq!(layout.panes().len(), 2);
        // The last pane is never closed.
        let ids: Vec<PaneId> = layout.panes().iter().map(|pane| pane.id).collect();
        for id in ids {
            layout.close_pane(id);
        }
        assert_eq!(layout.panes().len(), 1);
    }

    #[test]
    fn moving_the_only_pane_s_tab_splits_the_window() {
        let mut layout = Layout::default();
        layout.open(tab(2));
        layout.open(tab(3));
        layout.move_to_next_pane();
        let panes = layout.panes();
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].tabs, [tab(2)]);
        assert_eq!(panes[1].tabs, [tab(3)]);
    }

    #[test]
    fn layouts_round_trip_through_json() {
        let mut layout = Layout::default();
        layout.open(tab(2));
        layout.open(tab(3));
        layout.split(Axis::Column);
        layout.set_mode(layout.focused, 0, Mode::Rendered);
        layout.split(Axis::Row);
        layout.cycle_pane(false);
        let restored = Layout::from_json(&layout.to_json()).unwrap();
        assert_eq!(restored.to_json(), layout.to_json());
        assert_eq!(restored.panes().len(), 3);
        assert_eq!(restored.active_tab(), layout.active_tab());
        assert_eq!(restored.active_tab().unwrap().mode, Mode::Rendered);
        assert!(Layout::from_json("{}").is_none());
        assert!(Layout::from_json("not json").is_none());
    }

    #[test]
    fn tabs_of_deleted_documents_close() {
        let mut layout = Layout::default();
        layout.open(tab(2));
        layout.split(Axis::Row);
        layout.open(tab(3));
        layout.retain(|tab| tab.document().map(|(_, resource)| resource) != Some(ItemId([2; 16])));
        assert_eq!(layout.panes().len(), 1);
        assert_eq!(layout.focused_pane().tabs, [tab(3)]);
    }

    #[test]
    fn retain_workspace_strips_foreign_tabs_history_and_attachments() {
        let ws_a = ItemId([1; 16]);
        let ws_b = ItemId([2; 16]);
        let mut layout = Layout::default();
        layout.open(Tab::new(ws_a, ItemId([10; 16]), "A1"));
        layout.navigate(Tab::new(ws_b, ItemId([20; 16]), "B1"));
        layout.navigate(Tab::new(ws_a, ItemId([11; 16]), "A2"));
        layout.open(Tab::new(ws_b, ItemId([21; 16]), "B2"));
        layout.open(Tab::plugin(PluginTab {
            plugin: "org.example.viewer".into(),
            view: "pdf".into(),
            title: "Foreign PDF".into(),
            dynamic_title: None,
            attachment: Some((
                crate::shared::plugins::document_id(ws_b, ItemId([20; 16])),
                "att-1".into(),
            )),
        }));
        layout.retain_workspace(ws_a);
        let tabs = layout.tabs();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].2.document(), Some((ws_a, ItemId([11; 16]))));
        assert!(tabs[0].2.back.iter().all(|v| v.workspace == ws_a));
        assert_eq!(tabs[0].2.back.len(), 1);
    }

    #[test]
    fn workspace_layouts_round_trip_through_json() {
        let ws_a = ItemId([1; 16]);
        let ws_b = ItemId([2; 16]);
        let mut layout_a = Layout::default();
        layout_a.open(Tab::new(ws_a, ItemId([10; 16]), "Alpha"));
        let mut layout_b = Layout::default();
        layout_b.open(Tab::new(ws_b, ItemId([20; 16]), "Beta"));
        let empty = Layout::default();
        let map = std::collections::BTreeMap::from([
            (ws_a, layout_a.clone()),
            (ws_b, layout_b.clone()),
            (ItemId([3; 16]), empty),
        ]);
        let json = workspace_layouts_to_json(&map);
        let restored = workspace_layouts_from_json(&json);
        assert_eq!(restored.len(), 2);
        assert_eq!(
            restored[&ws_a].active_tab().unwrap().document(),
            Some((ws_a, ItemId([10; 16])))
        );
        assert_eq!(
            restored[&ws_b].active_tab().unwrap().document(),
            Some((ws_b, ItemId([20; 16])))
        );
    }
}
