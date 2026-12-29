//! Declared tool listings per live container channel, persisted in `<dir>/declared.json` (CL-701).
use crate::catalog::{read_private, write_private};
use checklist_client::commands::mcp::listing::{DeclaredSnapshot, Listing};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};
use uuid::Uuid;

const FILE: &str = "declared.json";
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CHANNELS: usize = 512;
const MAX_CONVERSATIONS: usize = 64;
type Entries = BTreeMap<String, DeclaredSnapshot>;

pub fn channel_key(container: &str, shim: (i32, u64), parent: (i32, u64)) -> String {
    format!(
        "{container}:{}:{}:{}:{}",
        shim.0, shim.1, parent.0, parent.1
    )
}
#[derive(Default, Serialize, Deserialize)]
struct StoredFile {
    #[serde(default)]
    listings: Vec<Listing>,
    #[serde(default)]
    channels: BTreeMap<String, StoredChannel>,
}
#[derive(Default, Serialize, Deserialize)]
struct StoredChannel {
    #[serde(default)]
    channel: Option<usize>,
    #[serde(default)]
    conversations: BTreeMap<String, usize>,
}
#[derive(Clone)]
pub(crate) struct VersionedStore<T> {
    dir: Arc<PathBuf>,
    pub(crate) entries: Arc<Mutex<T>>,
    generation: Arc<AtomicU64>,
    saved_gen: Arc<Mutex<u64>>,
}
impl<T> VersionedStore<T> {
    pub(crate) fn new(dir: &Path, entries: T) -> Self {
        Self {
            dir: Arc::new(dir.to_owned()),
            entries: Arc::new(Mutex::new(entries)),
            generation: Arc::new(AtomicU64::new(0)),
            saved_gen: Arc::new(Mutex::new(0)),
        }
    }
    pub(crate) fn next_version(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }
    pub(crate) fn persist_sync(
        &self,
        file: &str,
        label: &str,
        version: u64,
        encode: impl FnOnce() -> serde_json::Result<Vec<u8>>,
    ) {
        persist_versioned(&self.dir, &self.saved_gen, file, label, version, encode);
    }
    pub(crate) fn persist_bg(
        &self,
        file: &'static str,
        label: &'static str,
        version: u64,
        encode: impl FnOnce() -> serde_json::Result<Vec<u8>> + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let (dir, saved) = (Arc::clone(&self.dir), Arc::clone(&self.saved_gen));
        tokio::task::spawn_blocking(move || {
            persist_versioned(&dir, &saved, file, label, version, encode)
        })
    }
}
fn persist_versioned(
    dir: &Path,
    saved_gen: &Mutex<u64>,
    file: &str,
    label: &str,
    version: u64,
    encode: impl FnOnce() -> serde_json::Result<Vec<u8>>,
) {
    let raw = match encode() {
        Ok(b) => b,
        Err(e) => return eprintln!("checklist-container-host: {label} not saved: {e}"),
    };
    let mut saved = saved_gen.lock().unwrap_or_else(PoisonError::into_inner);
    if version <= *saved {
        return;
    }
    match write_private(dir, file, &raw) {
        Ok(()) => *saved = version,
        Err(e) => eprintln!("checklist-container-host: {label} not saved: {e}"),
    }
}
#[derive(Clone)]
pub struct DeclaredCatalogs {
    store: VersionedStore<Entries>,
}
impl DeclaredCatalogs {
    pub fn open(dir: &Path, owner_uid: u32) -> Self {
        let entries = match read(&dir.join(FILE), owner_uid) {
            Ok(e) => e,
            Err(e) if e.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                eprintln!("checklist-container-host: declared catalog not read: {e}");
                BTreeMap::new()
            }
        };
        Self {
            store: VersionedStore::new(dir, entries),
        }
    }
    pub fn get(&self, channel: &str) -> DeclaredSnapshot {
        self.store
            .entries
            .lock()
            .ok()
            .and_then(|e| e.get(channel).cloned())
            .unwrap_or_default()
    }
    pub fn remember(&self, channel: &str, snapshot: DeclaredSnapshot) {
        if let Some((v, s)) = self.stage_remember(channel, snapshot) {
            self.store
                .persist_sync(FILE, "declared catalog", v, || encode_json(&s));
        }
    }
    pub fn remember_background(&self, channel: &str, snapshot: DeclaredSnapshot) {
        if let Some((v, s)) = self.stage_remember(channel, snapshot) {
            drop(
                self.store
                    .persist_bg(FILE, "declared catalog", v, move || encode_json(&s)),
            );
        }
    }
    pub fn remove(&self, channel: &str) {
        if let Some((v, s)) = self.stage_remove(channel) {
            self.store
                .persist_sync(FILE, "declared catalog", v, || encode_json(&s));
        }
    }
    pub async fn remove_async(&self, channel: &str) {
        if let Some((v, s)) = self.stage_remove(channel) {
            let _ = self
                .store
                .persist_bg(FILE, "declared catalog", v, move || encode_json(&s))
                .await;
        }
    }
    fn stage_remember(&self, ch: &str, mut snap: DeclaredSnapshot) -> Option<(u64, Entries)> {
        while snap.conversations.len() > MAX_CONVERSATIONS {
            snap.conversations.pop_first();
        }
        if snap.channel.is_none() && snap.conversations.is_empty() {
            return self.stage_remove(ch);
        }
        let mut entries = self.store.entries.lock().ok()?;
        if entries.get(ch) == Some(&snap) {
            return None;
        }
        while entries.len() >= MAX_CHANNELS && !entries.contains_key(ch) {
            entries.pop_first();
        }
        entries.insert(ch.to_owned(), snap);
        Some((self.store.next_version(), entries.clone()))
    }
    fn stage_remove(&self, ch: &str) -> Option<(u64, Entries)> {
        let mut entries = self.store.entries.lock().ok()?;
        entries.remove(ch)?;
        Some((self.store.next_version(), entries.clone()))
    }
}
fn encode_json(entries: &Entries) -> serde_json::Result<Vec<u8>> {
    let (mut listings, mut channels) = (Vec::new(), BTreeMap::new());
    for (key, snap) in entries {
        let channel = snap
            .channel
            .as_ref()
            .map(|l| intern_listing(&mut listings, l));
        let mut conversations = BTreeMap::new();
        for (id, l) in &snap.conversations {
            conversations.insert(id.to_string(), intern_listing(&mut listings, l));
        }
        channels.insert(
            key.clone(),
            StoredChannel {
                channel,
                conversations,
            },
        );
    }
    serde_json::to_vec(&StoredFile { listings, channels })
}
fn intern_listing(listings: &mut Vec<Listing>, listing: &Listing) -> usize {
    if let Some(i) = listings.iter().position(|known| known == listing) {
        return i;
    }
    listings.push(listing.clone());
    listings.len() - 1
}
fn read(path: &Path, owner_uid: u32) -> io::Result<Entries> {
    let bytes = read_private(path, owner_uid, MAX_BYTES)?;
    let stored: StoredFile = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let mut entries = BTreeMap::new();
    for (key, rec) in stored.channels.into_iter().take(MAX_CHANNELS) {
        let channel = rec
            .channel
            .map(|i| listing_at(&stored.listings, i))
            .transpose()?;
        let mut conversations = BTreeMap::new();
        for (id, i) in rec.conversations.into_iter().take(MAX_CONVERSATIONS) {
            let uuid = Uuid::parse_str(&id).map_err(io::Error::other)?;
            conversations.insert(uuid, listing_at(&stored.listings, i)?);
        }
        entries.insert(
            key,
            DeclaredSnapshot {
                channel,
                conversations,
            },
        );
    }
    Ok(entries)
}
fn listing_at(listings: &[Listing], index: usize) -> io::Result<Listing> {
    let bad = || io::Error::new(ErrorKind::InvalidData, "invalid declared listing index");
    listings.get(index).cloned().ok_or_else(bad)
}
#[cfg(test)]
mod tests;
