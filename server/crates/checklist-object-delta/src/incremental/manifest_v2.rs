use super::{is_sealed_object_key, reconcile::manifest_live_page, types::InventoryDigest};
use crate::{Res, unproved};
use checklist_object_operations::{
    StorageError as Error,
    backend::Locator,
    backups::{FileProof, StoredObject},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, types::Json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufWriter};
use uuid::Uuid;

pub const MANIFEST_BUFFER_BYTES: usize = 64 * 1024;
const MAX_MANIFEST_LINE: u64 = 16 * 1024;
const VERIFY_PAGE: i64 = 2048;
const LEGACY_PAGE: i64 = 256;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotManifestHeader {
    pub format: String,
    pub version: u32,
    pub generation: Uuid,
    pub incarnation: Uuid,
    pub event_head: i64,
    pub objects: i64,
    pub logical_bytes: i64,
    pub database: StoredObject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_generation: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_backup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_lsn: Option<String>,
}

impl SnapshotManifestHeader {
    pub fn from_metadata(operation: Uuid, metadata: &super::CaptureMetadata) -> Self {
        let parent_generation = metadata.parent_backup_id.as_deref().and_then(|s| Uuid::parse_str(s).ok());
        Self {
            format: "checklist-store-snapshot".into(),
            version: if metadata.is_incremental() { 2 } else { 1 },
            generation: operation,
            incarnation: metadata.incarnation,
            event_head: metadata.event_head,
            objects: metadata.objects,
            logical_bytes: metadata.logical_bytes,
            database: metadata.database.clone(),
            parent_generation,
            database_kind: metadata.database_kind.clone(),
            base_backup: metadata.base_backup_name.clone(),
            end_lsn: metadata.end_lsn.clone(),
        }
    }

    pub fn parse(line: &[u8], generation: Uuid, max_objects: i64) -> Res<Self> {
        let h: Self = serde_json::from_slice(line).map_err(unproved)?;
        let prefix = format!("system/backups/{generation}/database/");
        if h.format != "checklist-store-snapshot"
            || !matches!(h.version, 1 | 2)
            || h.generation != generation
            || !(0..=max_objects).contains(&h.objects)
            || !h.database.locator.key().starts_with(&prefix)
        {
            return Err(Error::Unproved);
        }
        Ok(h)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotManifestObject {
    pub id: Uuid,
    pub source: Locator,
    pub backup: StoredObject,
}

impl SnapshotManifestObject {
    pub fn parse(
        line: &[u8],
        version: u32,
        gen_id: Uuid,
        bucket: &str,
        prior: &mut Option<Uuid>,
    ) -> Res<Self> {
        let item: Self = serde_json::from_slice(line).map_err(unproved)?;
        let valid_key = if version == 2 {
            is_sealed_object_key(item.backup.locator.key(), item.id, &item.backup.proof.sha256)
        } else {
            item.backup.locator.key() == format!("system/backups/{gen_id}/managed/{}", item.id)
        };
        if prior.is_some_and(|id| id >= item.id)
            || item.backup.locator.bucket() != bucket
            || !valid_key
        {
            return Err(Error::Unproved);
        }
        *prior = Some(item.id);
        Ok(item)
    }
}

#[derive(sqlx::FromRow)]
struct ProofRow {
    object_id: Uuid,
    source: Json<Locator>,
    locator: String,
    size: i64,
    sha256: Vec<u8>,
}

impl ProofRow {
    fn verify(&self, line: &[u8], bucket: &str) -> Res<()> {
        let row: SnapshotManifestObject = serde_json::from_slice(line).map_err(unproved)?;
        let ok = row.id == self.object_id
            && row.source == self.source.0
            && row.backup.locator.key() == self.locator
            && row.backup.locator.bucket() == bucket
            && i64::try_from(row.backup.proof.bytes).ok() == Some(self.size)
            && row.backup.proof.sha256.as_slice() == self.sha256;
        ok.then_some(()).ok_or(Error::Unproved)
    }
}

struct VerifyState<'a> {
    line: Vec<u8>,
    hash: ring::digest::Context,
    bucket: &'a str,
    inventory: InventoryDigest,
    ordinal: i64,
    after: Option<Uuid>,
}

pub async fn verify_snapshot_manifest(
    db: &mut PgConnection,
    mut file: impl AsyncBufReadExt + Unpin,
    expected: &SnapshotManifestHeader,
    parent_proof_order: Option<i64>,
) -> Res<(FileProof, [u8; 32])> {
    let mut state = VerifyState {
        line: Vec::with_capacity(512),
        hash: ring::digest::Context::new(&ring::digest::SHA256),
        bucket: expected.database.locator.bucket(),
        inventory: InventoryDigest::new(),
        ordinal: 0,
        after: None,
    };
    let mut bytes = read_and_hash_line(&mut file, &mut state.line, &mut state.hash).await?;
    let header = parse_and_check_header(&state.line, expected)?;
    let id = header.generation.to_string();
    loop {
        let batch =
            next_proof_page(&mut *db, header.version, &id, parent_proof_order, state.after).await?;
        if batch.is_empty() {
            break;
        }
        bytes += verify_proof_batch(&mut file, &batch, &mut state).await?;
    }
    if state.ordinal != header.objects || read_manifest_line(&mut file, &mut state.line).await? {
        return Err(Error::Unproved);
    }
    let sha256 = state.hash.finish().as_ref().try_into().map_err(unproved)?;
    Ok((FileProof { bytes, sha256 }, state.inventory.finish()))
}

async fn read_and_hash_line(
    file: &mut (impl AsyncBufReadExt + Unpin),
    line: &mut Vec<u8>,
    hash: &mut ring::digest::Context,
) -> Res<u64> {
    expect_manifest_line(file, line).await?;
    hash.update(line);
    hash.update(b"\n");
    Ok((line.len() + 1) as u64)
}

fn parse_and_check_header(
    line: &[u8],
    expected: &SnapshotManifestHeader,
) -> Res<SnapshotManifestHeader> {
    let header: SnapshotManifestHeader = serde_json::from_slice(line).map_err(unproved)?;
    let same = serde_json::to_vec(&header).map_err(unproved)?
        == serde_json::to_vec(expected).map_err(unproved)?;
    same.then_some(header).ok_or(Error::Unproved)
}

async fn verify_proof_batch(
    file: &mut (impl AsyncBufReadExt + Unpin),
    batch: &[ProofRow],
    state: &mut VerifyState<'_>,
) -> Res<u64> {
    let mut added = 0u64;
    for proof in batch {
        added += read_and_hash_line(file, &mut state.line, &mut state.hash).await?;
        proof.verify(&state.line, state.bucket)?;
        let sz = u64::try_from(proof.size).map_err(unproved)?;
        state.inventory.update(proof.object_id, &proof.sha256, sz);
        state.ordinal += 1;
        state.after = Some(proof.object_id);
    }
    Ok(added)
}

async fn next_proof_page(
    db: &mut PgConnection,
    version: u32,
    id: &str,
    parent_proof_order: Option<i64>,
    after: Option<Uuid>,
) -> Res<Vec<ProofRow>> {
    if version == 2 {
        let rows = manifest_live_page(db, id, parent_proof_order, after, VERIFY_PAGE).await?;
        return Ok(rows
            .into_iter()
            .map(|r| ProofRow {
                object_id: r.object_id,
                source: r.source_locator,
                locator: r.locator,
                size: r.size,
                sha256: r.sha256,
            })
            .collect());
    }
    let sql = if after.is_some() {
        include_str!("manifest_proof_v1_next.sql")
    } else {
        include_str!("manifest_proof_v1_first.sql")
    };
    let mut query = sqlx::query_as(sql).bind(id);
    if let Some(after) = after {
        query = query.bind(after);
    }
    Ok(query.bind(LEGACY_PAGE).fetch_all(db).await?)
}

pub struct SnapshotManifestWriter<W> {
    writer: BufWriter<W>,
    line: Vec<u8>,
}

impl<W: AsyncWrite + Unpin> SnapshotManifestWriter<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer: BufWriter::with_capacity(MANIFEST_BUFFER_BYTES, writer),
            line: Vec::with_capacity(512),
        }
    }

    pub async fn write_line(&mut self, value: &impl Serialize) -> Res<()> {
        self.line.clear();
        serde_json::to_writer(&mut self.line, value).map_err(unproved)?;
        self.line.push(b'\n');
        if self.line.len() as u64 > MAX_MANIFEST_LINE {
            return Err(Error::Unproved);
        }
        self.writer.write_all(&self.line).await.map_err(unproved)
    }

    pub async fn shutdown(mut self) -> Res<()> {
        self.writer.shutdown().await.map_err(unproved)
    }
}

pub async fn expect_manifest_line(
    file: &mut (impl AsyncBufReadExt + Unpin),
    line: &mut Vec<u8>,
) -> Res<()> {
    read_manifest_line(file, line)
        .await?
        .then_some(())
        .ok_or(Error::Unproved)
}

pub async fn read_manifest_line(
    file: &mut (impl AsyncBufReadExt + Unpin),
    line: &mut Vec<u8>,
) -> Res<bool> {
    line.clear();
    let n = file
        .take(MAX_MANIFEST_LINE)
        .read_until(b'\n', line)
        .await
        .map_err(unproved)?;
    if n == 0 {
        return Ok(false);
    }
    (line.pop() == Some(b'\n'))
        .then_some(true)
        .ok_or(Error::Unproved)
}
