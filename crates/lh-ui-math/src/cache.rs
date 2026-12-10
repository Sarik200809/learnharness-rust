//! Bounded LRU cache over [`RenderOutcome`]s, keyed `(tex, display_mode)`.
//!
//! parity: spec 06 §3.3 item 1.3 specifies an LRU keyed
//! `(tex_hash, display_mode, font_size_tenths, fg_color, scale_factor)`.
//! This wrapper is renderer-agnostic — it emits em metrics and a
//! `DisplayList` with no font size, foreground color, or scale baked in —
//! so the last three key parts are downstream GPUI concerns and are excluded
//! here; the GPUI layer can key its pixmap/glyph cache on the full tuple
//! over these outcomes. Keying on the exact TeX string (not a hash) makes
//! collisions impossible.
//!
//! Both rendered and literal outcomes are cached: a parse failure is
//! deterministic per source, and re-parsing adversarial input is the
//! expensive path worth skipping.
//!
//! Synchronization: a plain `std::Mutex` (background-executor friendly,
//! poison-tolerant) — no async runtime dependency in this crate.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use crate::outcome::{DisplayMode, RenderOutcome};
use crate::render::render as render_uncached;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub len: usize,
    pub capacity: usize,
}

struct Inner {
    capacity: usize,
    /// Insertion/access order; front = least recently used.
    order: VecDeque<(String, DisplayMode)>,
    entries: HashMap<(String, DisplayMode), Arc<RenderOutcome>>,
    stats: CacheStats,
}

impl Inner {
    fn touch(&mut self, key: &(String, DisplayMode)) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            let entry = self
                .order
                .remove(pos)
                .unwrap_or_else(|| (String::new(), DisplayMode::Inline));
            self.order.push_back(entry);
        }
    }

    fn get(&mut self, key: &(String, DisplayMode)) -> Option<Arc<RenderOutcome>> {
        match self.entries.get(key) {
            Some(outcome) => {
                self.stats.hits += 1;
                let outcome = Arc::clone(outcome);
                self.touch(key);
                Some(outcome)
            }
            None => {
                self.stats.misses += 1;
                None
            }
        }
    }

    fn insert(&mut self, key: (String, DisplayMode), outcome: Arc<RenderOutcome>) {
        if self.capacity == 0 {
            return;
        }
        if self.entries.contains_key(&key) {
            self.entries.insert(key.clone(), outcome);
            self.touch(&key);
            return;
        }
        while self.entries.len() >= self.capacity {
            match self.order.pop_front() {
                Some(oldest) => {
                    self.entries.remove(&oldest);
                    self.stats.evictions += 1;
                }
                None => break,
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, outcome);
    }
}

/// Thread-safe bounded LRU over render outcomes.
pub struct MathCache {
    inner: Mutex<Inner>,
}

impl MathCache {
    /// Default capacity when the caller does not pick one.
    pub const DEFAULT_CAPACITY: usize = 256;

    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                capacity,
                order: VecDeque::new(),
                entries: HashMap::new(),
                stats: CacheStats {
                    capacity,
                    ..Default::default()
                },
            }),
        }
    }

    pub fn with_default_capacity() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // Poisoning only means a thread panicked while holding the lock;
        // the maps are plain data, so recovering is safe and keeps one bad
        // render from wedging every later formula.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Cached outcome for `(tex, mode)`, if any. Counts a hit/miss.
    pub fn get(&self, tex: &str, mode: DisplayMode) -> Option<Arc<RenderOutcome>> {
        self.lock().get(&(tex.to_string(), mode))
    }

    /// Store an outcome under `(tex, mode)`, evicting least-recently-used
    /// entries past capacity. Capacity 0 stores nothing.
    pub fn insert(&self, tex: &str, mode: DisplayMode, outcome: Arc<RenderOutcome>) {
        self.lock().insert((tex.to_string(), mode), outcome);
    }

    /// Render through the cache: hit returns the stored outcome; miss
    /// renders, stores, and returns it.
    pub fn render(&self, tex: &str, mode: DisplayMode) -> Arc<RenderOutcome> {
        if let Some(hit) = self.get(tex, mode) {
            return hit;
        }
        let outcome = Arc::new(render_uncached(tex, mode));
        self.insert(tex, mode, Arc::clone(&outcome));
        outcome
    }

    pub fn stats(&self) -> CacheStats {
        let mut guard = self.lock();
        guard.stats.len = guard.entries.len();
        guard.stats.capacity = guard.capacity;
        guard.stats
    }

    pub fn clear(&self) {
        let mut guard = self.lock();
        guard.order.clear();
        guard.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn capacity(&self) -> usize {
        self.lock().capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outcome::DisplayMode::*;

    fn outcome(tex: &str) -> Arc<RenderOutcome> {
        Arc::new(render_uncached(tex, Inline))
    }

    #[test]
    fn hit_miss_and_eviction() {
        let cache = MathCache::new(2);
        assert!(cache.is_empty());
        let a = cache.render("a", Inline);
        let b = cache.render("b", Inline);
        assert_eq!(cache.len(), 2);
        // Hits return the identical Arc and refresh recency.
        assert!(Arc::ptr_eq(&cache.render("a", Inline), &a));
        assert!(Arc::ptr_eq(&cache.render("b", Inline), &b));
        // Touch order now [a, b]; touching a makes b the LRU, so inserting
        // c evicts b.
        cache.render("a", Inline);
        cache.render("c", Inline);
        let stats = cache.stats();
        assert_eq!(stats.len, 2);
        assert_eq!(stats.evictions, 1);
        assert!(cache.get("a", Inline).is_some());
        assert!(cache.get("b", Inline).is_none());
        let _ = b;
    }

    #[test]
    fn display_mode_is_part_of_the_key() {
        let cache = MathCache::new(8);
        let inline = cache.render("\\frac{a}{b}", Inline);
        let display = cache.render("\\frac{a}{b}", Display);
        assert!(!Arc::ptr_eq(&inline, &display));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn literal_outcomes_are_cached() {
        let cache = MathCache::new(8);
        let first = cache.render("\\includegraphics{x.png}", Inline);
        assert!(!first.is_rendered());
        assert!(Arc::ptr_eq(
            &cache.render("\\includegraphics{x.png}", Inline),
            &first
        ));
    }

    #[test]
    fn zero_capacity_never_stores() {
        let cache = MathCache::new(0);
        cache.insert("a", Inline, outcome("a"));
        assert!(cache.is_empty());
        assert!(cache.get("a", Inline).is_none());
    }

    #[test]
    fn stats_count_hits_and_misses() {
        let cache = MathCache::new(4);
        cache.render("x", Inline);
        cache.render("x", Inline);
        cache.render("y", Inline);
        let stats = cache.stats();
        assert_eq!(stats.misses, 2);
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.capacity, 4);
        cache.clear();
        assert!(cache.is_empty());
    }
}
