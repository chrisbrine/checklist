//! Bounded, revision-keyed decoded ticket records on the verified primary.

use crate::{Error, Store, base::Lane};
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
const INVALIDATION_ROWS: i64 = 512;

#[derive(Clone, Eq, Hash, PartialEq)]
pub(crate) struct Key(Uuid, String, String, i64, Option<i64>);

pub(crate) struct Record {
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

pub(crate) struct Cache {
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
    fn get(&self, key: &Key) -> Option<Arc<Record>> {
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

    fn insert(&self, key: Key, value: &Value) {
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

    fn invalidate(&self, changed: &[(i64, Option<String>, Option<String>)]) {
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

/// In-memory checkpoint for this cache only. Never exposed as a client cursor.
#[derive(Clone, Copy)]
pub struct CacheCheckpoint {
    epoch: i64,
    head: i64,
}

impl Store {
    pub(crate) async fn cached_ticket(
        &self,
        db: &mut sqlx::PgConnection,
        project: &str,
        reference: &str,
    ) -> Result<Value, Error> {
        if !checklist_domain::identity::identifier_valid(reference) {
            return Err(Error::InvalidInput);
        }
        let rows: Vec<(String, i64, Option<i64>)> = sqlx::query_as(
            "SELECT t.id::text,t.revision::bigint,s.revision::bigint FROM checklist.tickets t
             LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
             WHERE t.project_id=$1 AND (t.id=$2 OR t.key=$2)
             ORDER BY (t.id=$2) DESC LIMIT 2",
        )
        .bind(project)
        .bind(reference)
        .fetch_all(&mut *db)
        .await?;
        let (id, revision, status_revision) = rows.first().ok_or(Error::NotFound)?;
        if rows.len() > 1 && id != reference {
            return Err(Error::Conflict);
        }
        let key = Key(
            self.identity().incarnation,
            project.into(),
            id.clone(),
            *revision,
            *status_revision,
        );
        let cached = self.cache.get(&key);
        let ticket = match cached.as_ref() {
            Some(record) => record.value.clone(),
            None => {
                let value = crate::tickets::raw(db, project, id).await?;
                self.cache.insert(key, &value);
                value
            }
        };
        let projection = crate::tickets::projection(db, project, ticket).await;
        drop(cached);
        projection
    }

    pub fn cache_stats(&self) -> CacheStats {
        CacheStats {
            hits: self.cache.hits.load(Relaxed),
            misses: self.cache.misses.load(Relaxed),
            retained_bytes: BYTES - self.cache.bytes.available_permits(),
        }
    }

    pub fn flush_cache(&self) {
        if let Ok(mut entries) = self.cache.entries.lock() {
            *entries = Entries::default();
        }
    }

    pub async fn advance_cache(
        &self,
        checkpoint: Option<CacheCheckpoint>,
    ) -> Result<CacheCheckpoint, Error> {
        let (mut tx, _) = self.begin(Lane::Snapshot).await?;
        let (epoch, floor, head): (i64, i64, i64) = sqlx::query_as(
            "SELECT event_window_epoch,event_floor,event_head FROM checklist.installation",
        )
        .fetch_one(&mut *tx)
        .await?;
        let valid = checkpoint.filter(|old| {
            old.epoch == epoch
                && (floor..=head).contains(&old.head)
                && head - old.head <= INVALIDATION_ROWS
        });
        if let Some(old) = valid {
            let rows: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT seq,project_id::text,entity_id::text FROM checklist.events
                 WHERE seq>$1 AND seq<=$2 ORDER BY seq LIMIT $3",
            )
            .bind(old.head)
            .bind(head)
            .bind(INVALIDATION_ROWS)
            .fetch_all(&mut *tx)
            .await?;
            if rows.len() as i64 == head - old.head
                && rows
                    .iter()
                    .zip(old.head + 1..)
                    .all(|(row, seq)| row.0 == seq)
            {
                self.cache.invalidate(&rows);
            } else {
                self.flush_cache();
            }
        } else {
            self.flush_cache();
        }
        tx.commit().await?;
        Ok(CacheCheckpoint { epoch, head })
    }
}
