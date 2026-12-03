use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, types::Json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

use super::super::FileProof;
use super::{Error, Locator, PAGE, StoredObject};

const MAX_MANIFEST_LINE: u64 = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManifestHeader {
    pub(super) format: String,
    pub(super) version: u32,
    pub(super) generation: Uuid,
    pub(super) incarnation: Uuid,
    pub(super) event_head: i64,
    pub(super) objects: i64,
    pub(super) logical_bytes: i64,
    pub(super) database: StoredObject,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManifestObject {
    pub(super) id: Uuid,
    pub(super) source: Locator,
    pub(super) backup: StoredObject,
}

#[derive(sqlx::FromRow)]
struct ManifestProofRow {
    object_id: Uuid,
    source: Json<Locator>,
    locator: String,
    size: i64,
    sha256: Vec<u8>,
}

pub(super) async fn verify_manifest_file(
    db: &mut PgConnection,
    mut file: impl AsyncBufReadExt + Unpin,
    expected: &ManifestHeader,
) -> Result<FileProof, Error> {
    let first = read_line(&mut file).await?.ok_or(Error::Unproved)?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut bytes = (first.len() + 1) as u64;
    hash.update(&first);
    hash.update(b"\n");
    let header: ManifestHeader = serde_json::from_slice(&first).map_err(|_| Error::Unproved)?;
    if serde_json::to_vec(&header).map_err(|_| Error::Unproved)?
        != serde_json::to_vec(expected).map_err(|_| Error::Unproved)?
    {
        return Err(Error::Unproved);
    }
    let id = header.generation.to_string();
    let mut ordinal = 0i64;
    let mut after = None;
    loop {
        let batch: Vec<ManifestProofRow> = sqlx::query_as(
            "SELECT c.object_id,c.locator::jsonb AS source,b.locator,b.size::bigint,b.sha256::bytea
             FROM checklist.backup_capture_locators c JOIN checklist.backup_objects b
                 ON (c.backup_id,c.object_id)=(b.backup_id,b.object_id)
             WHERE c.backup_id=$1 AND ($2::uuid IS NULL OR c.object_id>$2)
             ORDER BY c.object_id LIMIT $3",
        )
        .bind(&id)
        .bind(after)
        .bind(PAGE)
        .fetch_all(&mut *db)
        .await?;
        if batch.is_empty() {
            break;
        }
        for proof in batch {
            let line = read_line(&mut file).await?.ok_or(Error::Unproved)?;
            hash.update(&line);
            hash.update(b"\n");
            bytes += (line.len() + 1) as u64;
            proof.verify(&line, header.database.locator.bucket())?;
            ordinal += 1;
            after = Some(proof.object_id);
        }
    }
    if ordinal != header.objects || read_line(&mut file).await?.is_some() {
        return Err(Error::Unproved);
    }
    Ok(FileProof {
        bytes,
        sha256: hash
            .finish()
            .as_ref()
            .try_into()
            .map_err(|_| Error::Unproved)?,
    })
}

impl ManifestProofRow {
    fn verify(&self, line: &[u8], bucket: &str) -> Result<(), Error> {
        let row: ManifestObject = serde_json::from_slice(line).map_err(|_| Error::Unproved)?;
        if row.id != self.object_id
            || row.source != self.source.0
            || row.backup.locator.key() != self.locator
            || row.backup.locator.bucket() != bucket
            || i64::try_from(row.backup.proof.bytes).ok() != Some(self.size)
            || row.backup.proof.sha256.as_slice() != self.sha256
        {
            return Err(Error::Unproved);
        }
        Ok(())
    }
}

pub(super) async fn write_line(
    file: &mut (impl AsyncWrite + Unpin),
    value: &impl Serialize,
) -> Result<(), Error> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| Error::Unproved)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_MANIFEST_LINE {
        return Err(Error::Unproved);
    }
    file.write_all(&bytes).await.map_err(|_| Error::Unproved)
}

pub(super) async fn read_line(
    file: &mut (impl AsyncBufReadExt + Unpin),
) -> Result<Option<Vec<u8>>, Error> {
    let mut line = Vec::new();
    let count = file
        .take(MAX_MANIFEST_LINE)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| Error::Unproved)?;
    if count == 0 {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        return Err(Error::Unproved);
    }
    Ok(Some(line))
}
