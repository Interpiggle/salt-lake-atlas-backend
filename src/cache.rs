//! Immutable snapshots allow a small, byte-bounded cache per output family.
//! Keep in-flight work separate: inserting other keys can never evict a render
//! still being shared by several HTTP workers.
use lru::LruCache;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

pub type Bytes = Arc<Vec<u8>>;
type Computation = Arc<OnceLock<Result<Bytes, String>>>;

struct State {
    responses: LruCache<String, Bytes>,
    pending: HashMap<String, Computation>,
    bytes: usize,
}

pub struct RenderCache {
    state: Mutex<State>,
    max_entries: usize,
    budget: usize,
}

impl RenderCache {
    pub fn new(max_entries: usize, budget: usize) -> Self {
        Self {
            state: Mutex::new(State {
                responses: LruCache::unbounded(),
                pending: HashMap::new(),
                bytes: 0,
            }),
            max_entries,
            budget,
        }
    }

    pub fn get_or_render(
        &self,
        key: String,
        render: impl FnOnce() -> Result<Vec<u8>, String>,
    ) -> Result<Bytes, String> {
        let cell = {
            let mut state = self.state.lock().unwrap();
            if let Some(bytes) = state.responses.get(&key) {
                return Ok(Arc::clone(bytes));
            }
            state.pending.entry(key.clone()).or_default().clone()
        };
        let result = cell.get_or_init(|| render().map(Arc::new));
        let mut state = self.state.lock().unwrap();
        if state
            .pending
            .get(&key)
            .is_some_and(|c| Arc::ptr_eq(c, &cell))
        {
            state.pending.remove(&key);
            if let Ok(data) = result {
                let cost = key.capacity() + data.capacity();
                if cost <= self.budget && self.max_entries > 0 {
                    while state.responses.len() >= self.max_entries
                        || state.bytes + cost > self.budget
                    {
                        let (old_key, old_data) = state.responses.pop_lru().unwrap();
                        state.bytes -= old_key.capacity() + old_data.capacity();
                    }
                    state.bytes += cost;
                    state.responses.put(key, Arc::clone(data));
                }
            }
        }
        result.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn respects_bytes_recency_and_does_not_retain_errors() {
        let cache = RenderCache::new(3, 24);
        let store = |name: &str, size| {
            cache
                .get_or_render(name.into(), || Ok(vec![0; size]))
                .unwrap()
        };
        store("a", 7);
        store("b", 7);
        store("c", 7);
        assert_eq!(store("a", 1).len(), 7);
        store("d", 11);
        let state = cache.state.lock().unwrap();
        assert_eq!(state.bytes, 20);
        assert!(state.responses.contains("a") && state.responses.contains("d"));
        assert!(!state.responses.contains("b") && !state.responses.contains("c"));
        drop(state);
        assert!(cache
            .get_or_render("e".into(), || Err("bad input".into()))
            .is_err());
        store("e", 30);
        assert_eq!(store("e", 1).len(), 1);
        assert!(cache.state.lock().unwrap().pending.is_empty());
    }

    #[test]
    fn concurrent_waiters_share_one_buffer() {
        use std::sync::Barrier;
        let cache = RenderCache::new(3, 1024);
        let ready = Barrier::new(8);
        std::thread::scope(|s| {
            let jobs: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        ready.wait();
                        cache
                            .get_or_render("same".into(), || Ok(vec![42; 128]))
                            .unwrap()
                    })
                })
                .collect();
            let results: Vec<_> = jobs.into_iter().map(|h| h.join().unwrap()).collect();
            assert!(results.iter().all(|r| Arc::ptr_eq(r, &results[0])));
        });
    }
}
