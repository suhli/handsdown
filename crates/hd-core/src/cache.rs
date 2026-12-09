use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Cooperative cancellation token for search, file enumeration, Git, and background tasks.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CacheStats {
    pub entries: usize,
    pub approx_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

/// Bounded LRU cache enforcing both entry count and approximate memory byte limits.
#[derive(Debug)]
pub struct BoundedLruCache<K, V> {
    max_entries: usize,
    max_bytes: usize,
    approx_bytes: usize,
    map: HashMap<K, (V, usize)>,
    order: VecDeque<K>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl<K: Eq + Hash + Clone, V> BoundedLruCache<K, V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1024),
            approx_bytes: 0,
            map: HashMap::new(),
            order: VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            self.hits += 1;
            self.touch(key);
            self.map.get(key).map(|(v, _)| v)
        } else {
            self.misses += 1;
            None
        }
    }

    pub fn insert(&mut self, key: K, value: V, weight_bytes: usize) {
        if let Some((_, old_bytes)) = self.map.remove(&key) {
            self.approx_bytes = self.approx_bytes.saturating_sub(old_bytes);
            self.order.retain(|k| k != &key);
        }

        while (self.map.len() >= self.max_entries
            || self.approx_bytes.saturating_add(weight_bytes) > self.max_bytes)
            && !self.order.is_empty()
        {
            if let Some(oldest) = self.order.pop_front() {
                if let Some((_, removed_bytes)) = self.map.remove(&oldest) {
                    self.approx_bytes = self.approx_bytes.saturating_sub(removed_bytes);
                    self.evictions += 1;
                }
            }
        }

        self.approx_bytes = self.approx_bytes.saturating_add(weight_bytes);
        self.map.insert(key.clone(), (value, weight_bytes));
        self.order.push_back(key);
    }

    pub fn invalidate(&mut self, key: &K) -> bool {
        if let Some((_, removed_bytes)) = self.map.remove(key) {
            self.approx_bytes = self.approx_bytes.saturating_sub(removed_bytes);
            self.order.retain(|k| k != key);
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.approx_bytes = 0;
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            entries: self.map.len(),
            approx_bytes: self.approx_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }

    fn touch(&mut self, key: &K) {
        self.order.retain(|k| k != key);
        self.order.push_back(key.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_by_entry_and_byte_budget() {
        let mut cache = BoundedLruCache::new(2, 2048);
        cache.insert("a", vec![1u8; 900], 900);
        cache.insert("b", vec![2u8; 900], 900);
        assert!(cache.get(&"a").is_some());
        cache.insert("c", vec![3u8; 900], 900);
        // "b" was least recently used and should be evicted
        assert!(cache.get(&"b").is_none());
        assert!(cache.get(&"a").is_some());
        assert!(cache.get(&"c").is_some());
        assert_eq!(cache.stats().evictions, 1);
    }
}
