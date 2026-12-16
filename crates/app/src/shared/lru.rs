//! Small bounded LRU / FIFO caches shared across preview, links, and plugins.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// Bounded cache capped by both entry count and optional total byte budget
/// (`usize::MAX` disables the byte budget).
pub struct BoundedLru<K, V> {
    entries: HashMap<K, (V, usize)>,
    order: VecDeque<K>,
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
}

impl<K: Eq + Hash + Clone, V> BoundedLru<K, V> {
    /// Creates an empty cache with at most `max_entries` entries and at most
    /// `max_bytes` total bytes (`usize::MAX` for an entry-count cap only).
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_entries: max_entries.max(1),
            max_bytes,
            total_bytes: 0,
        }
    }

    /// Reads an entry without modifying eviction order (useful behind a read lock).
    pub fn get_ref<Q>(&self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries.get(key).map(|(value, _)| value)
    }

    /// Reads an entry and moves it to the most-recently-used position.
    pub fn get(&mut self, key: &K) -> Option<V>
    where
        V: Clone,
    {
        let value = self.entries.get(key)?.0.clone();
        if let Some(pos) = self.order.iter().position(|existing| existing == key) {
            self.order.remove(pos);
            self.order.push_back(key.clone());
        }
        Some(value)
    }

    /// Inserts or updates `key` with byte weight `bytes`, evicting oldest
    /// entries while over capacity.
    pub fn insert(&mut self, key: K, value: V, bytes: usize) {
        if self.max_bytes != usize::MAX && bytes > self.max_bytes {
            return;
        }
        if let Some((_, old_bytes)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            if let Some(pos) = self.order.iter().position(|existing| existing == &key) {
                self.order.remove(pos);
            }
        }
        while (self.entries.len() >= self.max_entries
            || (self.max_bytes != usize::MAX
                && self.total_bytes.saturating_add(bytes) > self.max_bytes))
            && let Some(oldest) = self.order.pop_front()
        {
            if let Some((_, evicted_bytes)) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted_bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(key.clone(), (value, bytes));
        self.order.push_back(key);
    }

    /// Inserts `key` only if it is not already cached.
    pub fn insert_if_absent(&mut self, key: K, value: V, bytes: usize) {
        if self.entries.contains_key(&key) {
            return;
        }
        self.insert(key, value, bytes);
    }

    /// Clears all entries and resets total bytes to zero.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }

    /// Iterates over cached values in arbitrary order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.values().map(|(value, _)| value)
    }

    #[cfg(test)]
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(key, (value, _))| (key, value))
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries.contains_key(key)
    }

    #[cfg(test)]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}
