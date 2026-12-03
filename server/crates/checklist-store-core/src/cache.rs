//! Bounded, revision-keyed decoded ticket records on the verified primary.

use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

const BYTES: usize = 24 * 1024 * 1024;
const RECORD_BYTES: usize = 128 * 1024;
const RECORDS: usize = 2048;
const TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct Key(pub Uuid, pub String, pub String, pub i64, pub Option<i64>);

pub struct Record {
    pub value: Value,
    _charge: OwnedSemaphorePermit,
}

struct Entry {
    record: Arc<Record>,
    inserted: Instant,
    order: u64,
}

#[derive(Default)]
struct Entries {
    by_key: HashMap<Key, Entry>,
    by_use: BTreeMap<u64, Key>,
    next_use: u64,
}

impl Entries {
    fn remove(&mut self, key: &Key) {
        if let Some(entry) = self.by_key.remove(key) {
            self.by_use.remove(&entry.order);
        }
    }

    fn evict(&mut self) -> bool {
        let Some((_, key)) = self.by_use.pop_first() else {
            return false;
        };
        self.by_key.remove(&key);
        true
    }

    fn touch(&mut self, key: Key, mut entry: Entry) {
        self.by_use.remove(&entry.order);
        self.next_use += 1;
        entry.order = self.next_use;
        self.by_use.insert(entry.order, key.clone());
        self.by_key.insert(key, entry);
    }
}

pub struct Cache {
    entries: Mutex<Entries>,
    bytes: Arc<Semaphore>,
    hits: AtomicU64,
    misses: AtomicU64,
}

#[derive(Clone, Copy)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub retained_bytes: usize,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            bytes: Arc::new(Semaphore::new(BYTES)),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }
}

impl Cache {
    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits.load(Relaxed),
            misses: self.misses.load(Relaxed),
            retained_bytes: BYTES - self.bytes.available_permits(),
        }
    }

    pub fn flush(&self) {
        if let Ok(mut entries) = self.entries.lock() {
            *entries = Entries::default();
        }
    }

    pub fn get(&self, key: &Key) -> Option<Arc<Record>> {
        let mut entries = self.entries.lock().ok()?;
        if let Some(entry) = entries.by_key.remove(key) {
            if entry.inserted.elapsed() < TTL {
                let record = entry.record.clone();
                entries.touch(key.clone(), entry);
                self.hits.fetch_add(1, Relaxed);
                return Some(record);
            }
            entries.by_use.remove(&entry.order);
        }
        self.misses.fetch_add(1, Relaxed);
        None
    }

    pub fn insert(&self, key: Key, value: &Value) {
        let charge = allocation(value) + 512 + 4 * (key.1.len() + key.2.len());
        if charge > RECORD_BYTES {
            return;
        }
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if entries.by_key.contains_key(&key) {
            return;
        }
        if entries.by_key.len() == RECORDS {
            entries.evict();
        }
        let charge = loop {
            match self.bytes.clone().try_acquire_many_owned(charge as u32) {
                Ok(permit) => break permit,
                Err(_) if entries.evict() => (),
                Err(_) => return,
            }
        };
        let record = Arc::new(Record {
            value: value.clone(),
            _charge: charge,
        });
        entries.touch(
            key,
            Entry {
                record,
                inserted: Instant::now(),
                order: 0,
            },
        );
    }

    pub fn invalidate(&self, changed: &[(i64, Option<String>, Option<String>)]) {
        if let Ok(mut entries) = self.entries.lock() {
            let identities: std::collections::HashSet<_> = changed
                .iter()
                .filter_map(|(_, project, id)| Some((project.as_deref()?, id.as_deref()?)))
                .collect();
            let retired: Vec<_> = entries
                .by_key
                .keys()
                .filter(|key| identities.contains(&(key.1.as_str(), key.2.as_str())))
                .cloned()
                .collect();
            for key in retired {
                entries.remove(&key);
            }
        }
    }
}

// Include tree nodes, container/allocator allowance and reserved string capacity.
fn allocation(value: &Value) -> usize {
    64 + match value {
        Value::String(text) => text.capacity() + 16,
        Value::Array(values) => {
            values.capacity() * 32 + values.iter().map(allocation).sum::<usize>()
        }
        Value::Object(fields) => fields
            .iter()
            .map(|(name, value)| 112 + name.capacity() + allocation(value))
            .sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invalidated_record_keeps_its_byte_charge_while_a_reader_holds_it() {
        let cache = Cache::default();
        let key = Key(Uuid::new_v4(), "project".into(), "ticket".into(), 1, None);
        let value = Value::String("record".repeat(4096));
        cache.insert(key.clone(), &value);
        let reader = cache.get(&key).expect("cached decoded record");
        let reserved = cache.bytes.available_permits();
        assert!(reserved < BYTES);

        cache.invalidate(&[(1, Some("project".into()), Some("ticket".into()))]);
        assert!(cache.get(&key).is_none());
        assert_eq!(reader.value, value);
        assert_eq!(cache.bytes.available_permits(), reserved);

        drop(reader);
        assert_eq!(cache.bytes.available_permits(), BYTES);
    }
}
