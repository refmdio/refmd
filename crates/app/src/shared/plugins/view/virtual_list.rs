//! Isolated state container for `<refmd-list>` virtualized list widgets inside
//! a [`super::PluginView`].
//!
//! Keeps all virtual-list caches, row-owned control trackers, parent-context
//! memoization, and structural overlays encapsulated in a single module instead
//! of scattering fields across [`super::PluginView`].

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use gpui_kit::ListState;
use serde_json::Value;

use super::super::markup::Node;
use super::helpers;
use super::MAX_LIST_ROW_CACHE;

/// Cached parsed nodes for a single `<refmd-list>` row.
pub(super) struct CachedListRow {
    pub(super) fingerprint: u64,
    pub(super) nodes: Rc<Vec<Node>>,
}

/// First-class virtualized store for a `<refmd-list>` element: owns the
/// shared `Rc<Vec<Value>>` slice (no per-frame cloning), stable keys, item
/// content hashes for minimal `ListState::splice` updates, and LRU key-scoped
/// row fragment caches.
pub(super) struct ListStore {
    pub(super) items: Rc<Vec<Value>>,
    pub(super) keys: Vec<String>,
    pub(super) item_hashes: Vec<u64>,
    pub(super) key_to_index: HashMap<String, usize>,
    pub(super) state: ListState,
    pub(super) row_cache: HashMap<String, CachedListRow>,
    pub(super) row_lru: VecDeque<String>,
}

impl ListStore {
    pub(super) fn touch_lru(&mut self, key: &str) {
        if let Some(pos) = self.row_lru.iter().position(|k| k == key) {
            self.row_lru.remove(pos);
        }
        self.row_lru.push_back(key.to_owned());
    }

    pub(super) fn insert_row_cache(&mut self, key: String, row: CachedListRow) -> Vec<String> {
        let mut evicted = Vec::new();
        if self.row_cache.contains_key(&key) {
            if let Some(pos) = self.row_lru.iter().position(|k| k == &key) {
                self.row_lru.remove(pos);
            }
        } else {
            while self.row_cache.len() >= MAX_LIST_ROW_CACHE {
                let Some(oldest) = self.row_lru.pop_front() else {
                    break;
                };
                if self.row_cache.remove(&oldest).is_some() {
                    evicted.push(oldest);
                }
            }
        }
        self.row_cache.insert(key.clone(), row);
        self.row_lru.push_back(key);
        evicted
    }

    pub(super) fn remove_row_cache(&mut self, key: &str) {
        if self.row_cache.remove(key).is_some()
            && let Some(pos) = self.row_lru.iter().position(|k| k == key)
        {
            self.row_lru.remove(pos);
        }
    }
}

/// Overlay of structural metadata discovered inside cached `<refmd-list>`
/// rows, keyed by `(list_id, item_key)` so cache hits never clone and row
/// eviction/removal cleans up immediately.
#[derive(Default)]
pub(super) struct RowIndexOverlay {
    pub(super) by_row: HashMap<(String, String), Rc<helpers::StructuralIndex>>,
}

impl RowIndexOverlay {
    pub(super) fn clear(&mut self) {
        self.by_row.clear();
    }

    pub(super) fn insert(
        &mut self,
        list_id: &str,
        item_key: &str,
        index: Rc<helpers::StructuralIndex>,
    ) {
        self.by_row
            .insert((list_id.to_owned(), item_key.to_owned()), index);
    }

    pub(super) fn remove(&mut self, row_key: &(String, String)) {
        self.by_row.remove(row_key);
    }

    pub(super) fn retain_live(&mut self, stores: &HashMap<String, ListStore>) {
        self.by_row.retain(|(list_id, item_key), _| {
            stores
                .get(list_id)
                .is_some_and(|store| store.key_to_index.contains_key(item_key))
        });
    }
}

/// Cached pre-serialized parent context for `<refmd-list>` row templates:
/// `(data_revision, markup_revision, minijinja_value, hash)`.
pub(super) type ParentListContext = (u64, u64, minijinja::Value, u64);

/// Encapsulated `<refmd-list>` state owned by a [`super::PluginView`].
pub(super) struct VirtualLists {
    pub(super) stores: RefCell<HashMap<String, ListStore>>,
    pub(super) row_overlay: RowIndexOverlay,
    pub(super) parent_ctx: RefCell<ParentListContext>,
    pub(super) row_owned_fields: HashMap<(String, String), HashSet<String>>,
    pub(super) row_owned_markdowns: HashMap<(String, String), HashSet<String>>,
    pub(super) row_owned_details: HashMap<(String, String), HashSet<String>>,
    /// Guard forbidding recursive nested `<refmd-list>` inside list rows.
    pub(super) in_row: Cell<bool>,
}

impl Default for VirtualLists {
    fn default() -> Self {
        Self {
            stores: RefCell::default(),
            row_overlay: RowIndexOverlay::default(),
            parent_ctx: RefCell::new((u64::MAX, u64::MAX, minijinja::Value::UNDEFINED, 0)),
            row_owned_fields: HashMap::new(),
            row_owned_markdowns: HashMap::new(),
            row_owned_details: HashMap::new(),
            in_row: Cell::new(false),
        }
    }
}
