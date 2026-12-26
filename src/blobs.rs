use axum::body::Bytes;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use uuid::Uuid;

pub const MAX_BLOB_BYTES: usize = 128 * 1024 * 1024; // 128 MB per blob
pub const MAX_TOTAL_BLOB_BYTES: usize = 512 * 1024 * 1024; // 512 MB total LRU budget
pub const MAX_BLOB_COUNT: usize = 64;
const BLOB_TTL: Duration = Duration::from_secs(10 * 60);

struct BlobItem {
    bytes: Bytes,
    content_type: String,
    last_accessed: Instant,
}

#[derive(Default)]
struct BlobStoreInner {
    map: HashMap<String, BlobItem>,
    total_bytes: usize,
}

#[derive(Clone, Default)]
pub struct BlobStore {
    inner: Arc<RwLock<BlobStoreInner>>,
    max_total_bytes: usize,
    max_count: usize,
}

impl BlobStore {
    pub fn new() -> Self {
        Self::with_limits(MAX_TOTAL_BLOB_BYTES, MAX_BLOB_COUNT)
    }

    pub fn with_limits(max_total_bytes: usize, max_count: usize) -> Self {
        Self {
            inner: Arc::new(RwLock::new(BlobStoreInner::default())),
            max_total_bytes,
            max_count,
        }
    }

    pub async fn put(&self, bytes: impl Into<Bytes>, content_type: String) -> (String, usize) {
        let bytes: Bytes = bytes.into();
        let size = bytes.len();
        let id = format!("blob_{}", Uuid::new_v4().simple());
        let now = Instant::now();
        let mut store = self.inner.write().await;

        // First evict expired blobs
        Self::evict_expired_locked(&mut store, now);

        // Enforce total byte budget and count cap via LRU (oldest last_accessed first)
        while !store.map.is_empty()
            && (store.total_bytes.saturating_add(size) > self.max_total_bytes
                || store.map.len() >= self.max_count)
        {
            let oldest_key = store
                .map
                .iter()
                .min_by_key(|(_, item)| item.last_accessed)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest_key {
                if let Some(removed) = store.map.remove(&k) {
                    store.total_bytes = store.total_bytes.saturating_sub(removed.bytes.len());
                }
            } else {
                break;
            }
        }

        store.total_bytes = store.total_bytes.saturating_add(size);
        store.map.insert(
            id.clone(),
            BlobItem {
                bytes,
                content_type,
                last_accessed: now,
            },
        );
        (id, size)
    }

    pub async fn get(&self, id: &str) -> Option<(Bytes, String)> {
        let mut store = self.inner.write().await;
        if let Some(item) = store.map.get_mut(id) {
            item.last_accessed = Instant::now();
            // Bytes::clone is O(1) Arc refcount increment (zero-copy)
            return Some((item.bytes.clone(), item.content_type.clone()));
        }
        None
    }

    pub async fn delete(&self, id: &str) -> bool {
        let mut store = self.inner.write().await;
        if let Some(removed) = store.map.remove(id) {
            store.total_bytes = store.total_bytes.saturating_sub(removed.bytes.len());
            return true;
        }
        false
    }

    pub async fn gc_expired(&self) -> usize {
        let now = Instant::now();
        let mut store = self.inner.write().await;
        Self::evict_expired_locked(&mut store, now)
    }

    fn evict_expired_locked(store: &mut BlobStoreInner, now: Instant) -> usize {
        let before = store.map.len();
        store.map.retain(|_, v| {
            let keep = now.duration_since(v.last_accessed) < BLOB_TTL;
            if !keep {
                store.total_bytes = store.total_bytes.saturating_sub(v.bytes.len());
            }
            keep
        });
        before.saturating_sub(store.map.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lru_evicts_oldest_when_byte_cap_exceeded() {
        let store = BlobStore::with_limits(100, 10);
        let (id1, _) = store.put(vec![1u8; 40], "image/png".into()).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let (id2, _) = store.put(vec![2u8; 40], "image/png".into()).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        // Touch id1 so id2 becomes the oldest accessed
        assert!(store.get(&id1).await.is_some());
        tokio::time::sleep(Duration::from_millis(5)).await;
        let (id3, _) = store.put(vec![3u8; 40], "image/png".into()).await;

        assert!(store.get(&id2).await.is_none(), "LRU oldest id2 must be evicted");
        assert!(store.get(&id1).await.is_some(), "Recently touched id1 must stay");
        assert!(store.get(&id3).await.is_some(), "Newest id3 must stay");
    }

    #[tokio::test]
    async fn count_cap_evicts_oldest() {
        let store = BlobStore::with_limits(1024 * 1024, 2);
        let (id1, _) = store.put(vec![1u8; 8], "image/png".into()).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let (id2, _) = store.put(vec![2u8; 8], "image/png".into()).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let (id3, _) = store.put(vec![3u8; 8], "image/png".into()).await;

        assert!(store.get(&id1).await.is_none());
        assert!(store.get(&id2).await.is_some());
        assert!(store.get(&id3).await.is_some());
    }
}
