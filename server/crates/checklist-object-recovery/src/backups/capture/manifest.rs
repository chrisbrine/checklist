use super::super::FileProof;
use super::{
    Error, Locator, MANIFEST_BUFFER_BYTES, MAX_CAPTURE_OBJECTS, PAGE, Res, StoredObject, unproved,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, types::Json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufWriter};
use uuid::Uuid;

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
impl ManifestHeader {
    pub(super) fn parse(line: &[u8], generation: Uuid) -> Res<Self> {
        let h: Self = serde_json::from_slice(line).map_err(unproved)?;
        let prefix = format!("system/backups/{generation}/database/");
        if h.format != "checklist-store-snapshot"
            || h.version != 1
            || h.generation != generation
            || !(0..=MAX_CAPTURE_OBJECTS).contains(&h.objects)
            || !h.database.locator.key().starts_with(&prefix)
        {
            return Err(Error::Unproved);
        }
        Ok(h)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManifestObject {
    pub(super) id: Uuid,
    pub(super) source: Locator,
    pub(super) backup: StoredObject,
}
impl ManifestObject {
    pub(super) fn parse(
        line: &[u8],
        gen_id: Uuid,
        bucket: &str,
        prior: &mut Option<Uuid>,
    ) -> Res<Self> {
        let item: Self = serde_json::from_slice(line).map_err(unproved)?;
        let key = format!("system/backups/{gen_id}/managed/{}", item.id);
        if prior.is_some_and(|id| id >= item.id)
            || item.backup.locator.bucket() != bucket
            || item.backup.locator.key() != key
        {
            return Err(Error::Unproved);
        }
        *prior = Some(item.id);
        Ok(item)
    }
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
) -> Res<FileProof> {
    let mut line = Vec::with_capacity(512);
    expect_line(&mut file, &mut line).await?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut bytes = (line.len() + 1) as u64;
    hash.update(&line);
    hash.update(b"\n");
    let header: ManifestHeader = serde_json::from_slice(&line).map_err(unproved)?;
    if serde_json::to_vec(&header).map_err(unproved)?
        != serde_json::to_vec(expected).map_err(unproved)?
    {
        return Err(Error::Unproved);
    }
    let (id, mut ordinal, mut after) = (header.generation.to_string(), 0i64, None);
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
            expect_line(&mut file, &mut line).await?;
            hash.update(&line);
            hash.update(b"\n");
            bytes += (line.len() + 1) as u64;
            proof.verify(&line, header.database.locator.bucket())?;
            ordinal += 1;
            after = Some(proof.object_id);
        }
    }
    if ordinal != header.objects || read_line(&mut file, &mut line).await? {
        return Err(Error::Unproved);
    }
    let sha256 = hash.finish().as_ref().try_into().map_err(unproved)?;
    Ok(FileProof { bytes, sha256 })
}
impl ManifestProofRow {
    fn verify(&self, line: &[u8], bucket: &str) -> Res<()> {
        let row: ManifestObject = serde_json::from_slice(line).map_err(unproved)?;
        let ok = row.id == self.object_id
            && row.source == self.source.0
            && row.backup.locator.key() == self.locator
            && row.backup.locator.bucket() == bucket
            && i64::try_from(row.backup.proof.bytes).ok() == Some(self.size)
            && row.backup.proof.sha256.as_slice() == self.sha256;
        ok.then_some(()).ok_or(Error::Unproved)
    }
}
pub(super) struct ManifestWriter<W> {
    writer: BufWriter<W>,
    line: Vec<u8>,
}
impl<W: AsyncWrite + Unpin> ManifestWriter<W> {
    pub(super) fn new(writer: W) -> Self {
        Self {
            writer: BufWriter::with_capacity(MANIFEST_BUFFER_BYTES, writer),
            line: Vec::with_capacity(512),
        }
    }
    pub(super) async fn write_line(&mut self, value: &impl Serialize) -> Res<()> {
        self.line.clear();
        serde_json::to_writer(&mut self.line, value).map_err(unproved)?;
        self.line.push(b'\n');
        if self.line.len() as u64 > MAX_MANIFEST_LINE {
            return Err(Error::Unproved);
        }
        self.writer.write_all(&self.line).await.map_err(unproved)
    }
    pub(super) async fn shutdown(mut self) -> Res<()> {
        self.writer.shutdown().await.map_err(unproved)
    }
}
pub(super) async fn expect_line(
    file: &mut (impl AsyncBufReadExt + Unpin),
    line: &mut Vec<u8>,
) -> Res<()> {
    read_line(file, line)
        .await?
        .then_some(())
        .ok_or(Error::Unproved)
}
pub(super) async fn read_line(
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
