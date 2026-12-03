//! Generic LRU cache with bounded capacity.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// A bounded Least-Recently-Used cache.
///
/// Evicts the least-recently-used entry when capacity is exceeded on insert.
/// The "most recently used" end is the back of the internal queue; the
/// "least recently used" end is the front.
///
/// A cache made with [`LruCache::with_budget`] is bounded by the weight of its
/// values as well, for values whose size varies too much for a count to bound.
#[derive(Debug)]
pub struct LruCache<K, V> {
    /// Each value with its weight.
    map: HashMap<K, (V, usize)>,
    order: VecDeque<K>,
    cap: usize,
    /// The most the values may weigh together.
    budget: usize,
    /// What the values weigh together now.
    total: usize,
    weigh: fn(&V) -> usize,
}

impl<K, V> LruCache<K, V>
where
    K: Hash + Eq + Clone,
{
    /// Create a new cache with the given capacity.
    ///
    /// Capacity must be > 0.  Panics otherwise.
    pub fn new(cap: usize) -> Self {
        Self::with_budget(cap, usize::MAX, |_| 0)
    }

    /// A cache of at most `cap` entries whose values, weighed by `weigh`,
    /// come to at most `budget`. A single value heavier than the budget is
    /// not kept.
    ///
    /// Capacity must be > 0.  Panics otherwise.
    pub fn with_budget(cap: usize, budget: usize, weigh: fn(&V) -> usize) -> Self {
        assert!(cap > 0, "LruCache capacity must be > 0");
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            cap,
            budget,
            total: 0,
            weigh,
        }
    }

    /// Look up a key and mark it as most-recently-used.
    ///
    /// Returns the value if present, otherwise `None`.
    pub fn get(&mut self, key: &K) -> Option<V>
    where
        V: Clone,
    {
        if self.map.contains_key(key) {
            log::debug!("LruCache::get hit: len={}/{}", self.map.len(), self.cap);
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
                self.order.push_back(key.clone());
            }
            self.map.get(key).map(|(value, _)| value.clone())
        } else {
            log::debug!("LruCache::get miss: len={}/{}", self.map.len(), self.cap);
            None
        }
    }

    /// Check whether the cache contains a key without updating LRU order.
    pub fn contains(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    /// Number of entries currently held, for the performance census.
    ///
    /// The cache is bounded by this count, so a report that gives bytes without
    /// it cannot show whether the bound or the entry size is what made the
    /// cache expensive.
    #[cfg(feature = "perf")]
    pub(crate) fn census_len(&self) -> usize {
        self.map.len()
    }

    /// Inspect a cached value without changing its recency.
    pub fn peek(&self, key: &K) -> Option<&V> {
        self.map.get(key).map(|(value, _)| value)
    }

    /// Insert a key-value pair.
    ///
    /// If the key was already present, its value is updated and the entry
    /// is re-marked as most-recently-used (moved to back of LRU order).
    /// If the key is new and the cache is at capacity, or the value would take
    /// the cache past its budget, the least-recently-used entries are evicted
    /// first.
    pub fn insert(&mut self, key: K, value: V) {
        let weight = (self.weigh)(&value);
        // An existing key gives up its old value and its place in the order.
        if let Some((_, old_weight)) = self.map.remove(&key) {
            self.total -= old_weight;
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        if weight > self.budget {
            log::debug!("LruCache::insert: value of {weight} is over the whole budget");
            return;
        }

        while self.map.len() >= self.cap || self.total.saturating_add(weight) > self.budget {
            let Some(evicted) = self.order.pop_front() else {
                break;
            };
            log::debug!(
                "LruCache::insert eviction: len={}/{} weight={}/{}",
                self.map.len(),
                self.cap,
                self.total,
                self.budget
            );
            if let Some((_, evicted_weight)) = self.map.remove(&evicted) {
                self.total -= evicted_weight;
            }
        }

        self.total += weight;
        self.order.push_back(key.clone());
        self.map.insert(key, (value, weight));
    }
}

/// Measuring a cache needs more of its keys and values than using one does, so
/// the census lives in its own impl block rather than adding `HeapSize` to the
/// bounds every caller has to satisfy.
#[cfg(feature = "perf")]
impl<K, V> LruCache<K, V>
where
    K: Hash + Eq + Clone + rgitui_perf::HeapSize,
    V: rgitui_perf::HeapSize,
{
    /// Heap bytes held by the entries.
    ///
    /// A capacity bound counted in entries says nothing about bytes, and these
    /// caches hold values whose size varies by orders of magnitude — a
    /// `CommitDiff` for a typo and one for a vendored dependency bump are both
    /// "one entry". This is what turns that bound into a number.
    ///
    /// The recency queue is charged too. It holds a second copy of every key,
    /// which for a `ViewCacheKey` means a second repository path and file path
    /// per entry — small individually, and not nothing across 200 of them.
    pub(crate) fn census_entries(&self, census: &mut rgitui_perf::Census) -> usize {
        use rgitui_perf::HeapSize as _;

        let mut total = self.map.heap_size(census);
        total += self.order.capacity() * std::mem::size_of::<K>();
        total += self
            .order
            .iter()
            .map(|key| key.heap_size(census))
            .sum::<usize>();
        total
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn cache_with_cap<K, V>(cap: usize) -> LruCache<K, V>
    where
        K: Hash + Eq + Clone,
    {
        LruCache::new(cap)
    }

    // ── Basic ops ────────────────────────────────────────────────────────────

    #[test]
    fn insert_and_get() {
        let mut c = cache_with_cap(3);
        c.insert(1, "a");
        assert_eq!(c.get(&1), Some("a"));
        assert!(c.contains(&1));
        assert!(!c.contains(&2));
    }

    #[test]
    fn get_updates_lru_order() {
        let mut c = cache_with_cap(3);
        c.insert(1, "a");
        c.insert(2, "b");
        c.insert(3, "c");

        // Access 1, making it most-recently-used.
        assert_eq!(c.get(&1), Some("a"));

        // Insert 4 — should evict 2 (LRU after 1 was touched).
        c.insert(4, "d");

        assert!(!c.contains(&2), "2 should be evicted");
        assert!(c.contains(&1), "1 should NOT be evicted");
        assert!(c.contains(&3), "3 should NOT be evicted");
        assert!(c.contains(&4), "4 should be present");
    }

    #[test]
    fn update_existing_key_does_not_evict() {
        let mut c = cache_with_cap(2);
        c.insert(1, "a");
        c.insert(2, "b");

        // Update key that is already in cache — should not affect LRU list
        // and should not cause eviction of other entries.
        c.insert(1, "a-updated");

        assert_eq!(c.get(&1), Some("a-updated"));
        assert_eq!(c.get(&2), Some("b"));
    }

    #[test]
    fn lru_eviction_order() {
        let mut c = cache_with_cap(3);
        c.insert(1, "a");
        c.insert(2, "b");
        c.insert(3, "c");

        // Evict LRU: 1 is oldest.
        c.insert(4, "d");

        assert!(!c.contains(&1));
        assert!(c.contains(&2));
        assert!(c.contains(&3));
        assert!(c.contains(&4));

        // Evict next: 2 is now oldest.
        c.insert(5, "e");

        assert!(!c.contains(&2));
        assert!(c.contains(&3));
        assert!(c.contains(&4));
        assert!(c.contains(&5));
    }

    #[test]
    fn reinsert_evicted_key_at_end() {
        let mut c = cache_with_cap(2);
        c.insert(1, "a");
        c.insert(2, "b");

        // 1 is evicted when 3 is inserted.
        c.insert(3, "c");
        assert!(!c.contains(&1));
        assert!(c.contains(&2));
        assert!(c.contains(&3));

        // Re-insert 1 — it becomes MRU (back of order).
        c.insert(1, "a-again");
        assert!(c.contains(&1));
        // 3 is now LRU (it was inserted before 1).
        assert!(c.contains(&3));

        // 4 is new and cache is full → 3 (LRU) is evicted.
        c.insert(4, "d");
        assert!(c.contains(&1), "1 should be back in cache");
        assert!(!c.contains(&2), "2 was already evicted earlier");
        assert!(
            !c.contains(&3),
            "3 should be evicted (it became LRU after 1 was reinserted)"
        );
        assert!(c.contains(&4));
    }

    #[test]
    fn full_cache_at_capacity() {
        let mut c = cache_with_cap(3);
        c.insert(1, "a");
        c.insert(2, "b");
        c.insert(3, "c");
        assert!(c.contains(&1));
        assert!(c.contains(&2));
        assert!(c.contains(&3));

        // Adding one more evicts the LRU entry (1, the oldest).
        c.insert(4, "d");
        assert!(!c.contains(&1));
        assert!(c.contains(&2));
        assert!(c.contains(&3));
        assert!(c.contains(&4));
    }

    #[test]
    fn single_insert_then_evict() {
        let mut c: LruCache<i32, &str> = LruCache::new(2);
        c.insert(1, "one");
        c.insert(2, "two");
        c.insert(3, "three");
        // 1 should be evicted (oldest).
        assert!(!c.contains(&1));
        assert!(c.contains(&2));
        assert!(c.contains(&3));
    }

    #[test]
    fn contains_after_get() {
        let mut c = cache_with_cap(3);
        c.insert(1, "a");
        c.insert(2, "b");

        c.get(&1);

        c.insert(3, "c");
        c.insert(4, "d");

        // 1 was touched and is therefore NOT LRU — 2 should be evicted.
        assert!(!c.contains(&2));
        assert!(c.contains(&1));
    }

    #[test]
    fn peek_returns_value_without_refreshing_lru_order() {
        let mut c = cache_with_cap(2);
        c.insert(1, "one");
        c.insert(2, "two");

        assert_eq!(c.peek(&1), Some(&"one"));
        c.insert(3, "three");

        assert!(!c.contains(&1), "peek must not make an entry most-recent");
        assert!(c.contains(&2));
        assert!(c.contains(&3));
    }

    #[test]
    fn a_budgeted_cache_evicts_by_weight() {
        let mut c: LruCache<i32, String> = LruCache::with_budget(100, 10, |value| value.len());
        c.insert(1, "aaaa".into());
        c.insert(2, "bbbb".into());
        // 8 of 10 used; 4 more needs the oldest out.
        c.insert(3, "cccc".into());
        assert!(!c.contains(&1));
        assert!(c.contains(&2) && c.contains(&3));

        // Replacing a value gives back its old weight first.
        c.insert(3, "cccccc".into());
        assert!(c.contains(&2) && c.contains(&3));

        // A value over the whole budget is not kept, and evicts nothing.
        c.insert(4, "x".repeat(11));
        assert!(!c.contains(&4));
        assert!(c.contains(&2) && c.contains(&3));
    }

    #[test]
    #[should_panic(expected = "capacity must be > 0")]
    fn new_with_zero_capacity_panics() {
        let _: LruCache<i32, &str> = LruCache::new(0);
    }
}
