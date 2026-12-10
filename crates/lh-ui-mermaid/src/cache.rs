//! Bounded LRU cache over [`RenderOutcome`]s, keyed
//! `(prepared_source, theme_key)`.
//!
//! parity:
//! - Spike duty 4 (`spec/spikes/merman.md:211-212`): "cache key includes
//!   theme" — the prepared source already embeds the synthesized
//!   `themeVariables` frontmatter, and the explicit theme key is kept in
//!   the tuple so the invariant survives preparation changes.
//! - Mirrors `crates/lh-ui-math/src/cache.rs` conventions (plain
//!   `std::Mutex`, poison-tolerant, hit returns the identical `Arc`,
//!   failures cached because a parse verdict is deterministic per
//!   prepared source). Incomplete-fence outcomes are *not* cached: the
//!   same partial text is expected to grow, and the gate is cheap.
//! - Keying on the exact prepared string (not a hash) makes collisions
//!   impossible; the task's `(source_hash/prepared_hash, theme_key)`
//!   shape is subsumed.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use crate::outcome::RenderOutcome;
use crate::prepare::{check_incomplete, prepare};
use crate::render::render_prepared;
use crate::theme::{MermaidTheme, RenderContext};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub len: usize,
    pub capacity: usize,
}

type Key = (String, String);

struct Inner {
    capacity: usize,
    /// Insertion/access order; front = least recently used.
    order: VecDeque<Key>,
    entries: HashMap<Key, Arc<RenderOutcome>>,
    stats: CacheStats,
}

impl Inner {
    fn touch(&mut self, key: &Key) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            if let Some(entry) = self.order.remove(pos) {
                self.order.push_back(entry);
            }
        }
    }

    fn get(&mut self, key: &Key) -> Option<Arc<RenderOutcome>> {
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

    fn insert(&mut self, key: Key, outcome: Arc<RenderOutcome>) {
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
pub struct MermaidCache {
    inner: Mutex<Inner>,
}

impl MermaidCache {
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
        // the maps are plain data, so recovering is safe (lh-ui-math
        // convention).
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Render through the cache. The incomplete-fence gate runs first and
    /// its outcome is never stored.
    pub fn render(
        &self,
        source: &str,
        theme: &MermaidTheme,
        ctx: &RenderContext,
    ) -> Arc<RenderOutcome> {
        if let Some(reason) = check_incomplete(source, ctx) {
            return Arc::new(RenderOutcome::IncompleteFence {
                source: source.to_string(),
                reason,
            });
        }
        let prepared = prepare(source, theme, ctx);
        let key: Key = (prepared.text.clone(), theme.cache_key());
        if let Some(hit) = self.lock().get(&key) {
            return hit;
        }
        let outcome = Arc::new(render_prepared(source, &prepared, ctx));
        self.lock().insert(key, Arc::clone(&outcome));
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
        self.lock().entries.len() == 0
    }

    pub fn capacity(&self) -> usize {
        self.lock().capacity
    }
}

impl Default for MermaidCache {
    fn default() -> Self {
        Self::with_default_capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chart(label: &str) -> String {
        format!("flowchart LR\nA[{label}] --> B")
    }

    #[test]
    fn hit_miss_eviction_and_theme_key() {
        let cache = MermaidCache::new(2);
        let theme = MermaidTheme::default();
        let ctx = RenderContext::default();
        let a = cache.render(&chart("A"), &theme, &ctx);
        assert!(a.is_rendered());
        let b = cache.render(&chart("B"), &theme, &ctx);
        assert!(b.is_rendered());
        assert!(Arc::ptr_eq(&cache.render(&chart("A"), &theme, &ctx), &a));
        // Touch order now [B, A]; inserting C evicts B (LRU).
        cache.render(&chart("C"), &theme, &ctx);
        let stats = cache.stats();
        assert_eq!(stats.len, 2);
        assert_eq!(stats.evictions, 1);
        assert_eq!(stats.hits, 1);
        // Same source under a different theme is a different entry and
        // yields a different payload object.
        let themed = MermaidTheme {
            surface: "#445566".into(),
            ..MermaidTheme::default()
        };
        let a2 = cache.render(&chart("A"), &themed, &ctx);
        assert!(!Arc::ptr_eq(&a2, &a));
        let _ = b;
    }

    #[test]
    fn incomplete_outcomes_are_not_cached() {
        let cache = MermaidCache::new(4);
        let out = cache.render(
            "flowchart LR\n",
            &MermaidTheme::default(),
            &RenderContext::default(),
        );
        assert!(out.is_incomplete());
        assert!(cache.is_empty());
    }

    #[test]
    fn zero_capacity_never_stores() {
        let cache = MermaidCache::new(0);
        let out = cache.render(
            &chart("Z"),
            &MermaidTheme::default(),
            &RenderContext::default(),
        );
        assert!(out.is_rendered());
        assert!(cache.is_empty());
    }
}
