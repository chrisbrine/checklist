//! Declared tool listings per live container channel, persisted across host restarts (CL-701).
//!
//! Each issuer keeps `<dir>/declared.json` (mode 0600) mapping live shim channels to
//! the tool fingerprints that the channel and its conversations listed. Unique listings
//! are deduplicated into a small table so pooled channels stay compact.

use crate::catalog::{read_private, write_private};
use checklist_client::commands::mcp::listing::{DeclaredSnapshot, Listing};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

const FILE: &str = "declared.json";
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CHANNELS: usize = 512;
const MAX_CONVERSATIONS: usize = 64;

type Entries = BTreeMap<String, DeclaredSnapshot>;

/// Stable channel identity across container host restarts (same container, shim and provider).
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

/// Persisted declared tool listings for one issuer, shared by all channels of that issuer.
pub struct DeclaredCatalogs {
    dir: PathBuf,
    entries: Mutex<Entries>,
}

impl DeclaredCatalogs {
    /// Read `<dir>/declared.json`. A missing, non-private or malformed file starts empty.
    pub fn open(dir: &Path, owner_uid: u32) -> Self {
        let entries = match read(&dir.join(FILE), owner_uid) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => {
                eprintln!("checklist-container-host: declared catalog not read: {error}");
                BTreeMap::new()
            }
        };
        Self {
            dir: dir.to_owned(),
            entries: Mutex::new(entries),
        }
    }

    /// Previously declared tool listings for `channel`, or an empty snapshot.
    pub fn get(&self, channel: &str) -> DeclaredSnapshot {
        self.entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(channel).cloned())
            .unwrap_or_default()
    }

    /// Persist `snapshot` for `channel` when it changed; an empty snapshot removes it.
    pub fn remember(&self, channel: &str, mut snapshot: DeclaredSnapshot) {
        trim_conversations(&mut snapshot.conversations);
        if snapshot.channel.is_none() && snapshot.conversations.is_empty() {
            self.remove(channel);
            return;
        }
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if entries.get(channel) == Some(&snapshot) {
            return;
        }
        while entries.len() >= MAX_CHANNELS && !entries.contains_key(channel) {
            entries.pop_first();
        }
        entries.insert(channel.to_owned(), snapshot);
        save_entries(&self.dir, &entries);
    }

    /// Remove `channel` once its shim closes normally and cannot reconnect.
    pub fn remove(&self, channel: &str) {
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if entries.remove(channel).is_some() {
            save_entries(&self.dir, &entries);
        }
    }
}

fn trim_conversations(conversations: &mut BTreeMap<Uuid, Listing>) {
    while conversations.len() > MAX_CONVERSATIONS {
        conversations.pop_first();
    }
}

fn save_entries(dir: &Path, entries: &Entries) {
    let stored = encode(entries);
    let saved = serde_json::to_vec(&stored)
        .map_err(io::Error::other)
        .and_then(|bytes| write_private(dir, FILE, &bytes));
    if let Err(error) = saved {
        eprintln!("checklist-container-host: declared catalog not saved: {error}");
    }
}

fn encode(entries: &Entries) -> StoredFile {
    let mut listings = Vec::new();
    let mut channels = BTreeMap::new();
    for (key, snapshot) in entries {
        let channel = snapshot
            .channel
            .as_ref()
            .map(|listing| intern_listing(&mut listings, listing));
        let conversations = snapshot
            .conversations
            .iter()
            .map(|(id, listing)| (id.to_string(), intern_listing(&mut listings, listing)))
            .collect();
        channels.insert(
            key.clone(),
            StoredChannel {
                channel,
                conversations,
            },
        );
    }
    StoredFile { listings, channels }
}

fn intern_listing(listings: &mut Vec<Listing>, listing: &Listing) -> usize {
    if let Some(index) = listings.iter().position(|known| known == listing) {
        return index;
    }
    listings.push(listing.clone());
    listings.len() - 1
}

fn read(path: &Path, owner_uid: u32) -> io::Result<Entries> {
    let bytes = read_private(path, owner_uid, MAX_BYTES)?;
    let stored: StoredFile = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    decode(stored)
}

fn decode(stored: StoredFile) -> io::Result<Entries> {
    let mut entries = BTreeMap::new();
    for (key, record) in stored.channels.into_iter().take(MAX_CHANNELS) {
        let channel = record
            .channel
            .map(|index| listing_at(&stored.listings, index))
            .transpose()?;
        let mut conversations = BTreeMap::new();
        for (id, index) in record.conversations.into_iter().take(MAX_CONVERSATIONS) {
            let uuid = Uuid::parse_str(&id).map_err(io::Error::other)?;
            conversations.insert(uuid, listing_at(&stored.listings, index)?);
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
    listings
        .get(index)
        .cloned()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "invalid declared listing index"))
}

#[cfg(test)]
mod tests;
