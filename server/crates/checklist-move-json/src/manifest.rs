//! Manifest envelope and the exact bytes committed to by its snapshot seal.

pub mod stream;

use super::{
    Result,
    inventory::{Blob, Family, Managed, digest_text},
};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    collections::BTreeMap,
    fmt::Display,
    io::{self, Read},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest<T> {
    format: String,
    version: u32,
    schema_version: i64,
    pub source_fingerprint: String,
    source_snapshot_id: String,
    pub source_fence_id: T,
    pub source_incarnation: T,
    pub captured_at: String,
    exporter_build: String,
    event_head: String,
    sqlite_event_high_water: String,
    families: Box<RawValue>,
    files: Box<RawValue>,
    managed_inventory: Box<RawValue>,
}

pub const FILES_PATH: &str = "inventory/files.ndjson";
pub const MANAGED_PATH: &str = "inventory/managed.ndjson";

pub fn approved_bytes(
    input: impl Read,
    expected: [u8; 32],
    digest: impl FnOnce(&[u8]) -> [u8; 32],
) -> io::Result<Option<Vec<u8>>> {
    let limit = super::limits::get("manifest_bytes") as u64;
    let mut bytes = Vec::new();
    input.take(limit + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit && digest(&bytes) == expected).then_some(bytes))
}

impl<T: Display> Manifest<T> {
    fn valid_header(&self) -> bool {
        self.format == "checklist-move"
            && matches!(self.version, 1 | 2)
            && self.schema_version == 6
            && !self.exporter_build.is_empty()
            && self.exporter_build.len() <= 128
            && self
                .exporter_build
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    }

    pub fn verify_snapshot(
        &self,
        is_nil: impl Fn(&T) -> bool,
        digest: impl FnOnce(&Self) -> [u8; 32],
    ) -> Result<[u8; 32]> {
        let expected = digest_text(&self.source_snapshot_id)?;
        if !self.valid_header()
            || is_nil(&self.source_fence_id)
            || is_nil(&self.source_incarnation)
            || expected != digest(self)
        {
            return Err("manifest envelope or source snapshot seal");
        }
        Ok(expected)
    }

    pub fn event_counts(&self) -> Result<(i64, i64)> {
        let count = |text| {
            super::frame::decimal(text)
                .and_then(|value| (value >= 0).then_some(value).ok_or("negative count"))
        };
        Ok((
            count(&self.event_head)?,
            count(&self.sqlite_event_high_water)?,
        ))
    }

    fn files(&self) -> Result<BTreeMap<String, Blob>> {
        let mut files = BTreeMap::new();
        for blob in super::parse::<Vec<Blob>>(self.files.get())? {
            blob.validate()?;
            files
                .insert(blob.path.clone(), blob)
                .is_none()
                .then_some(())
                .ok_or("duplicate file descriptor")?;
        }
        Ok(files)
    }

    fn streams(&self) -> Result<Option<(Blob, Blob)>> {
        if self.version == 1 {
            return Ok(None);
        }
        let files: Blob = super::parse(self.files.get())?;
        let managed: Blob = super::parse(self.managed_inventory.get())?;
        files.check_stream(FILES_PATH)?;
        managed.check_stream(MANAGED_PATH)?;
        Ok(Some((files, managed)))
    }

    pub fn families(&self) -> Result<Vec<Family>> {
        super::parse(self.families.get())
    }

    fn managed(&self) -> Result<Vec<Managed>> {
        super::parse(self.managed_inventory.get())
    }

    pub fn catalogs<E: From<&'static str>>(
        &self,
        read: impl FnOnce(&Blob) -> std::result::Result<BTreeMap<String, Blob>, E>,
        snapshot: impl FnOnce(&Blob) -> std::result::Result<stream::Snapshot, E>,
    ) -> std::result::Result<(BTreeMap<String, Blob>, stream::ManagedInventory), E> {
        use stream::ManagedInventory::{Inline, Sealed};
        match self.streams()? {
            Some((files, managed)) => {
                let source = snapshot(&managed)?;
                Ok((read(&files)?, Sealed(managed, source)))
            }
            None => Ok((self.files()?, Inline(self.managed()?))),
        }
    }

    pub fn seal(&self, mut update: impl FnMut(&[u8])) {
        // The exporter emits these six keys in this order with no whitespace.
        // Embed their exact sealed JSON instead of reserializing large inventories.
        update(b"{\"families\":");
        update(self.families.get().as_bytes());
        update(b",\"files\":");
        update(self.files.get().as_bytes());
        update(b",\"managed_inventory\":");
        update(self.managed_inventory.get().as_bytes());
        update(format!(
            ",\"source_fence_id\":\"{}\",\"source_fingerprint\":\"{}\",\"source_incarnation\":\"{}\"}}",
            self.source_fence_id, self.source_fingerprint, self.source_incarnation,
        ).as_bytes());
    }
}
