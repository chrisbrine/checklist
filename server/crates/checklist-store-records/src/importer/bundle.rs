use super::{Digest, Error, Result, digest, digest_text, files::Root, hex};
use checklist_move_json as wire;
use ring::digest::{Context, SHA256};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;
pub(super) use wire::manifest::stream::ManagedInventory;
use wire::manifest::stream::{Snapshot, Stream, matches_bytes, read_files};

pub(super) mod event;

pub(super) use wire::inventory::{Blob, Family, Inventory, Managed};

pub(super) struct Bundle {
    pub root: Root,
    pub manifest: Digest,
    pub snapshot: Digest,
    pub fingerprint: Digest,
    pub fence: Uuid,
    pub incarnation: Uuid,
    pub captured_at: OffsetDateTime,
    pub event_head: i64,
    pub high_water: i64,
    pub families: Vec<Family>,
    pub files: BTreeMap<String, Blob>,
    pub managed: ManagedInventory,
    pub managed_charge: wire::budget::ManagedCharge,
    pub manifest_bytes: i64,
}

impl Bundle {
    pub(super) fn open(path: &Path, expected: Digest) -> Result<Self> {
        let root = Root::open(path)?;
        let bytes = wire::manifest::approved_bytes(root.file("manifest.json")?, expected, digest)?
            .ok_or(Error::Conflict("manifest digest"))?;
        let raw: wire::manifest::Manifest<Uuid> = super::parse(&bytes)?;
        let captured_at = timestamp(&raw.captured_at)?;
        let (event_head, high_water) = raw.event_counts()?;
        let fingerprint = digest_text(&raw.source_fingerprint)?;
        let snapshot = raw.verify_snapshot(Uuid::is_nil, |manifest| {
            let mut hash = Context::new(&SHA256);
            manifest.seal(|part| hash.update(part));
            super::finish(hash)
        })?;
        let (files, managed) = raw.catalogs(
            |file| {
                Ok::<_, Error>(read_files(stream(
                    BufReader::new(root.file(&file.path)?),
                    file,
                )?)?)
            },
            |file| copy_inventory(&root, path, file),
        )?;
        let mut bundle = Self {
            root,
            manifest: expected,
            snapshot,
            fingerprint,
            fence: raw.source_fence_id,
            incarnation: raw.source_incarnation,
            captured_at,
            event_head,
            high_water,
            families: raw.families()?,
            files,
            managed,
            managed_charge: wire::budget::ManagedCharge::default(),
            manifest_bytes: bytes.len() as i64,
        };
        let rows = bundle.managed()?;
        let charge = bundle
            .inventory()
            .validate(rows, matches!(bundle.managed, ManagedInventory::Sealed(..)))?;
        bundle.managed_charge = charge;
        Ok(bundle)
    }

    pub(in crate::importer) fn managed(&self) -> Result<impl Iterator<Item = Result<Managed>>> {
        self.managed
            .rows(|file, input| Ok(stream(input, file)?.map(|row| row.map_err(Into::into))))
    }

    pub(super) fn inventory(&self) -> Inventory<'_> {
        Inventory {
            families: &self.families,
            files: &self.files,
            event_head: self.event_head,
            high_water: self.high_water,
        }
    }

    pub(in crate::importer) fn metadata_path(&self, label: &str) -> Cow<'_, str> {
        wire::inventory::metadata_path(&self.families, label)
    }
}

pub(super) use wire::frame::{Line, Order};

pub(super) fn next(input: &mut impl BufRead, line: &mut Vec<u8>) -> Result<bool> {
    wire::frame::read_frame(input, line).map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidData {
            Error::Invalid("family line exceeds the import limit")
        } else {
            error.into()
        }
    })
}

pub(super) fn read_line(family: &Family, raw: &[u8]) -> Result<Line> {
    let line = Line::read(family, raw)?;
    match family.table.as_str() {
        "commands" if Uuid::parse_str(text_key(&line.key[1])?).is_err() => {
            return Err(Error::Invalid("legacy command envelope"));
        }
        "events" => {
            let time = timestamp(text_key(&line.body["occurred_at"])?)?;
            if !time.offset().is_utc() {
                return Err(Error::Invalid("event sequence or UTC time"));
            }
            event::known_event(&line)?;
        }
        _ => {}
    }
    Ok(line)
}

pub(super) fn identity(line: &Line, family: &Family) -> Result<Vec<u8>> {
    Ok(wire::frame::sealed_identity(super::canonical(&(
        &family.table,
        &line.key,
    ))?)?)
}

fn copy_inventory(root: &Root, bundle: &Path, file: &Blob) -> Result<Snapshot> {
    Ok(Snapshot::copy(
        root.file(&file.path)?,
        bundle,
        Uuid::new_v4(),
        file.bytes()? as u64,
    )?)
}

fn stream<R: BufRead, T: serde::de::DeserializeOwned>(
    input: R,
    file: &Blob,
) -> Result<Stream<R, Context, T>> {
    Ok(Stream::new(
        input,
        file,
        Context::new(&SHA256),
        Context::update,
        super::finish,
    )?)
}

pub(super) fn verify_file(file: &mut File, blob: &Blob) -> Result<()> {
    matches_bytes(
        file,
        blob.bytes()? as u64,
        blob.digest()?,
        Context::new(&SHA256),
        Context::update,
        super::finish,
    )?
    .then_some(())
    .ok_or(Error::Conflict("managed source bytes"))
}

pub(super) fn text_key(value: &Value) -> Result<&str> {
    wire::frame::text_key(value).map_err(Error::Invalid)
}

pub(super) fn decimal(text: &str) -> Result<i64> {
    wire::frame::decimal(text).map_err(Error::Invalid)
}

pub(super) fn integer(value: &Value) -> Result<i64> {
    wire::frame::integer(value).map_err(Error::Invalid)
}

pub(super) fn timestamp(text: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).map_err(|_| Error::Invalid("invalid timestamp"))
}

/// Identity of a verified staged managed blob, separate from its source path.
pub(super) fn blob_key(target: Uuid, manifest: Digest, object: Digest) -> String {
    format!(
        "system/imports/{target}/{}/{}",
        hex(&manifest),
        hex(&object)
    )
}

#[cfg(test)]
mod tests;
