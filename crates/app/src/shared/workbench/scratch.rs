//! Device-local ephemeral notes ("Temporary notes") with configurable
//! auto-expiration timers (TTL).
//!
//! Temporary notes live strictly in device-local storage (`scratch_notes`),
//! never enter CRDT/E2EE sync, workspace document lists, search indices, or
//! trash, and can be promoted into a normal workspace document on demand.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::SharedString;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::i18n::{tr, tr_with};
use crate::shared::model::ItemId;

/// Sentinel workspace ID used for in-memory / device-local temporary notes.
/// Real workspaces use random non-zero 128-bit IDs.
pub const SCRATCH_WORKSPACE: ItemId = ItemId([0; 16]);

/// Device-local setting key storing active temporary notes.
pub const SETTING: &str = "scratch_notes";

const VERSION: u64 = 1;

static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Whether `workspace` is the sentinel workspace for device-local temporary notes.
pub const fn is_scratch_workspace(workspace: ItemId) -> bool {
    matches!(
        workspace.0,
        [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    )
}

/// Auto-expiration policy for a temporary note, counted from its last edit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScratchTtl {
    OneHour,
    #[default]
    OneDay,
    SevenDays,
    UntilClose,
}

impl ScratchTtl {
    pub const ALL: [Self; 4] = [
        Self::OneHour,
        Self::OneDay,
        Self::SevenDays,
        Self::UntilClose,
    ];

    /// Duration in milliseconds before expiration, or `None` when the note
    /// stays until its tab is closed.
    pub const fn duration_ms(self) -> Option<u64> {
        match self {
            Self::OneHour => Some(60 * 60 * 1_000),
            Self::OneDay => Some(24 * 60 * 60 * 1_000),
            Self::SevenDays => Some(7 * 24 * 60 * 60 * 1_000),
            Self::UntilClose => None,
        }
    }

    pub const fn tag(self) -> &'static str {
        match self {
            Self::OneHour => "one_hour",
            Self::OneDay => "one_day",
            Self::SevenDays => "seven_days",
            Self::UntilClose => "until_close",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|ttl| ttl.tag() == tag)
    }

    pub fn label(self) -> SharedString {
        match self {
            Self::OneHour => tr("scratch.ttl_1h"),
            Self::OneDay => tr("scratch.ttl_24h"),
            Self::SevenDays => tr("scratch.ttl_7d"),
            Self::UntilClose => tr("scratch.ttl_until_close"),
        }
    }
}

/// One device-local temporary note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScratchNote {
    pub id: ItemId,
    pub title: String,
    pub body: String,
    pub ttl: ScratchTtl,
    pub updated_at_ms: u64,
}

impl ScratchNote {
    pub fn new(id: ItemId, now_ms: u64) -> Self {
        Self {
            id,
            title: String::new(),
            body: String::new(),
            ttl: ScratchTtl::default(),
            updated_at_ms: now_ms,
        }
    }

    /// Whether both title and body contain no non-whitespace characters.
    pub fn is_empty(&self) -> bool {
        self.title.trim().is_empty() && self.body.trim().is_empty()
    }

    /// Unix epoch timestamp (ms) when this note expires, if timed.
    pub fn expires_at_ms(&self) -> Option<u64> {
        self.ttl
            .duration_ms()
            .map(|dur| self.updated_at_ms.saturating_add(dur))
    }

    /// Whether this note has passed its TTL at `now_ms`.
    pub fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms().is_some_and(|exp| now_ms >= exp)
    }

    /// Short human-readable remaining time label for the pane header.
    pub fn remaining_label(&self, now_ms: u64) -> SharedString {
        let Some(exp) = self.expires_at_ms() else {
            return tr("scratch.until_close_short");
        };
        let remaining_ms = exp.saturating_sub(now_ms);
        let mins = remaining_ms / 60_000;
        let time = if mins >= 24 * 60 {
            let days = mins.div_ceil(24 * 60);
            tr_with("scratch.days", &[("n", &days.to_string())]).to_string()
        } else if mins >= 60 {
            let hours = mins.div_ceil(60);
            tr_with("scratch.hours", &[("n", &hours.to_string())]).to_string()
        } else if mins >= 1 {
            tr_with("scratch.minutes", &[("n", &mins.to_string())]).to_string()
        } else {
            tr("scratch.less_than_minute").to_string()
        };
        tr_with("scratch.expires_in", &[("time", &time)])
    }
}

/// Generates a unique non-zero 16-byte ID for a new device-local temporary note.
pub fn next_scratch_id(now_ms: u64) -> ItemId {
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&now_ms.to_be_bytes());
    bytes[8..].copy_from_slice(&seq.to_be_bytes());
    if bytes == [0; 16] {
        bytes[15] = 1;
    }
    ItemId(bytes)
}

/// In-memory collection of active temporary notes for this device.
#[derive(Clone, Debug, Default)]
pub struct ScratchStore {
    notes: BTreeMap<ItemId, ScratchNote>,
}

impl ScratchStore {
    pub fn get(&self, id: ItemId) -> Option<&ScratchNote> {
        self.notes.get(&id)
    }

    pub fn get_mut(&mut self, id: ItemId) -> Option<&mut ScratchNote> {
        self.notes.get_mut(&id)
    }

    pub fn insert(&mut self, note: ScratchNote) {
        self.notes.insert(note.id, note);
    }

    pub fn remove(&mut self, id: ItemId) -> Option<ScratchNote> {
        self.notes.remove(&id)
    }

    pub fn contains(&self, id: ItemId) -> bool {
        self.notes.contains_key(&id)
    }

    /// Removes and returns IDs of all notes expired at `now_ms`.
    pub fn prune_expired(&mut self, now_ms: u64) -> Vec<ItemId> {
        let expired: Vec<ItemId> = self
            .notes
            .iter()
            .filter(|(_, note)| note.is_expired(now_ms))
            .map(|(&id, _)| id)
            .collect();
        for id in &expired {
            self.notes.remove(id);
        }
        expired
    }

    /// Serializes all notes for device-local storage.
    pub fn to_json(&self) -> String {
        let items: Vec<Value> = self
            .notes
            .values()
            .map(|note| {
                json!({
                    "id": note.id.encode(),
                    "title": note.title,
                    "body": note.body,
                    "ttl": note.ttl.tag(),
                    "updated_at_ms": note.updated_at_ms,
                })
            })
            .collect();
        json!({
            "version": VERSION,
            "notes": items,
        })
        .to_string()
    }

    /// Loads notes from device-local storage, immediately dropping expired entries.
    pub fn from_json(text: &str, now_ms: u64) -> Self {
        let mut store = Self::default();
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return store;
        };
        if value["version"].as_u64() != Some(VERSION) {
            return store;
        }
        let Some(notes) = value["notes"].as_array() else {
            return store;
        };
        for item in notes {
            let Some(id) = item["id"].as_str().and_then(ItemId::decode) else {
                continue;
            };
            let title = item["title"].as_str().unwrap_or_default().to_owned();
            let body = item["body"].as_str().unwrap_or_default().to_owned();
            let ttl = item["ttl"]
                .as_str()
                .and_then(ScratchTtl::from_tag)
                .unwrap_or_default();
            let updated_at_ms = item["updated_at_ms"].as_u64().unwrap_or(now_ms);
            let note = ScratchNote {
                id,
                title,
                body,
                ttl,
                updated_at_ms,
            };
            if !note.is_expired(now_ms) {
                store.insert(note);
            }
        }
        store
    }

    /// Merges stored notes loaded at startup into any notes created before the
    /// setting arrived (keeping newer in-memory entries on conflict).
    pub fn merge_loaded(&mut self, loaded: ScratchStore) {
        for (id, note) in loaded.notes {
            self.notes.entry(id).or_insert(note);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_store_round_trips_and_prunes_expired_notes() {
        let now = 1_700_000_000_000u64;
        let fresh_id = next_scratch_id(now);
        let expired_id = next_scratch_id(now);
        let sticky_id = next_scratch_id(now);
        assert_ne!(fresh_id, expired_id);
        assert!(!is_scratch_workspace(fresh_id));
        assert!(is_scratch_workspace(SCRATCH_WORKSPACE));

        let mut store = ScratchStore::default();
        store.insert(ScratchNote {
            id: fresh_id,
            title: "Draft".into(),
            body: "Hello".into(),
            ttl: ScratchTtl::OneDay,
            updated_at_ms: now,
        });
        store.insert(ScratchNote {
            id: expired_id,
            title: "Old".into(),
            body: "Bye".into(),
            ttl: ScratchTtl::OneHour,
            updated_at_ms: now - 2 * 60 * 60 * 1_000,
        });
        store.insert(ScratchNote {
            id: sticky_id,
            title: "".into(),
            body: "Keep".into(),
            ttl: ScratchTtl::UntilClose,
            updated_at_ms: now - 30 * 24 * 60 * 60 * 1_000,
        });

        let json = store.to_json();
        let loaded = ScratchStore::from_json(&json, now);
        assert!(loaded.contains(fresh_id));
        assert!(!loaded.contains(expired_id));
        assert!(loaded.contains(sticky_id));
        assert_eq!(loaded.get(fresh_id).unwrap().body, "Hello");

        let mut live = store;
        let pruned = live.prune_expired(now);
        assert_eq!(pruned, vec![expired_id]);
        assert!(!live.contains(expired_id));
        assert!(live.contains(fresh_id));
        assert!(live.contains(sticky_id));
    }

    #[test]
    fn scratch_remaining_label_interpolates_placeholders() {
        let now = 1_700_000_000_000u64;
        let id = next_scratch_id(now);
        for (ttl, expected_num) in [
            (ScratchTtl::OneHour, "1"),
            (ScratchTtl::OneDay, "1"),
            (ScratchTtl::SevenDays, "7"),
        ] {
            let note = ScratchNote {
                id,
                title: String::new(),
                body: String::new(),
                ttl,
                updated_at_ms: now,
            };
            let label = note.remaining_label(now);
            assert!(
                !label.contains('{') && !label.contains('}'),
                "uninterpolated placeholder in {label:?}"
            );
            assert!(
                label.contains(expected_num),
                "expected {expected_num} in {label:?}"
            );
        }
    }
}
