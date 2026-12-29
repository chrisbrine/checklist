use super::{Error, ExactStorage, FileProof, capture::create_private};
use crate::{
    backend::Locator,
    cleanup::{exclusive_effect, schedule::fingerprint},
    versions::Issuer,
};
use checklist_object_delta::{
    incremental::ExplicitEffect,
    portable::{
        PortablePartMeta as Part, build_portable_specs, encode_portable_manifest,
        mark_portable_available, portable_item, register_portable_objects, upload_portable_parts,
    },
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool, types::Json};
use std::path::Path;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

mod projection;
mod publication;
use projection::ProjectionDigest;
pub use projection::{
    projection_available, projection_spool, register_projection, seal_projection,
};

const MAX_PARTS: usize = 2_000;
const MAX_ROWS: usize = 200;
const MAX_PART_BYTES: usize = 1024 * 1024;
const FORMAT: u32 = 1;
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExportRequest {
    pub backup_id: Uuid,
    pub format_version: u32,
}
impl ExportRequest {
    pub fn supported(&self) -> bool {
        self.format_version == FORMAT
    }
}
/// A small explicit projection. A producer uses these scalar columns from the
/// operator-verified isolated snapshot. Details, journals, paths, envelopes,
/// local capabilities and raw recovery bytes have no representation here.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableProject {
    pub id: String,
    pub name: String,
    pub archived: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableTicket {
    pub project_id: String,
    pub id: String,
    pub key: String,
    pub title: String,
    pub kind: Option<String>,
    pub priority: Option<String>,
    pub archived: bool,
}
/// Fixed part types are the allowlist. Binary additions require a new explicit
/// type and independent source verification before the publisher accepts them.
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "rows",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum PortablePart {
    Project(PortableProject),
    Tickets(Vec<PortableTicket>),
}
#[derive(Serialize)]
pub struct ExportReceipt {
    pub export_id: Uuid,
    pub manifest_id: Uuid,
    pub manifest_sha256: String,
    pub part_count: usize,
}
pub struct PortablePublisher {
    pool: PgPool,
    storage: ExactStorage,
}
pub struct PreparedExport {
    id: Uuid,
    backup: Uuid,
    project: String,
    scope: [u8; 32],
    issuer: String,
    principal: String,
    issuer_generation: i64,
    grant_generation: i64,
    incarnation: Uuid,
    manifest: Part,
    parts: Vec<Part>,
}
impl PortablePublisher {
    pub fn new(pool: PgPool, storage: ExactStorage) -> Self {
        Self { pool, storage }
    }
    /// Called only from the restricted operator/projector channel. The source
    /// proof names the exact verified recovery manifest from which the typed
    /// projection was made. The worker supplies a fresh path in its private
    /// attempt directory and owns retiring that scratch file.
    pub async fn prepare(
        &self,
        operation: Uuid,
        source_manifest: [u8; 32],
        spool: &Path,
        projection: impl IntoIterator<Item = Result<PortablePart, Error>>,
    ) -> Result<PreparedExport, Error> {
        let b = load_export(&self.pool, operation, source_manifest).await?;
        let (mut file, mut proofs, mut basis) = (
            create_private(spool).await?,
            Vec::new(),
            ProjectionDigest::new(),
        );
        for data in projection {
            let bytes = basis.add(&b.project, &data?)?;
            file.write_all(&bytes).await.map_err(|_| Error::Unproved)?;
            proofs.push(FileProof::of(&bytes));
        }
        if crate::versions::hash_text(&basis.finish()?) != b.projection_sha256 {
            return Err(Error::Unproved);
        }
        let items: Vec<(Part, Locator)> = proofs
            .into_iter()
            .enumerate()
            .map(|(ord, p)| portable_item(&self.storage, operation, ord, p))
            .collect::<Result<_, _>>()?;
        let parts: Vec<Part> = items.iter().map(|(p, _)| p.clone()).collect();
        let m_bytes = encode_portable_manifest(FORMAT, operation, &b.project, &parts)?;
        let (manifest, m_loc) =
            portable_item(&self.storage, operation, MAX_PARTS, FileProof::of(&m_bytes))?;
        self.stage_all(operation, &mut file, &items, (&manifest, &m_loc, &m_bytes))
            .await?;
        Ok(PreparedExport {
            id: operation,
            backup: b.backup,
            project: b.project,
            scope: b.scope,
            issuer: b.issuer,
            principal: b.principal,
            issuer_generation: b.issuer_generation,
            grant_generation: b.grant_generation,
            incarnation: b.incarnation,
            manifest,
            parts,
        })
    }
    async fn stage_all(
        &self,
        op: Uuid,
        file: &mut tokio::fs::File,
        items: &[(Part, Locator)],
        (m, m_loc, m_bytes): (&Part, &Locator, &[u8]),
    ) -> Result<(), Error> {
        let specs = build_portable_specs(items, m, m_loc);
        let m_proof = specs[items.len()].proof;
        run_locked(&self.pool, op, async |db| {
            register_portable_objects(db, &specs).await
        })
        .await?;
        upload_portable_parts(
            &self.storage,
            file,
            &specs[..items.len()],
            (m_loc, m_proof, m_bytes),
        )
        .await?;
        run_locked(&self.pool, op, async |db| {
            mark_portable_available(db, &specs).await
        })
        .await
    }
}
async fn run_locked<F>(pool: &PgPool, op: Uuid, work: F) -> Result<(), Error>
where
    F: AsyncFnOnce(&mut PgConnection) -> Result<(), Error>,
{
    let mut db = ExplicitEffect::new(exclusive_effect(pool, op).await?);
    let result = work(db.conn_mut()?).await;
    db.release().await;
    result
}

struct ExportScope {
    backup: Uuid,
    project: String,
    scope: [u8; 32],
    issuer: String,
    principal: String,
    issuer_generation: i64,
    grant_generation: i64,
    incarnation: Uuid,
    projection_sha256: String,
}

#[derive(sqlx::FromRow)]
struct PendingExport {
    project: String,
    principal: String,
    issuer: String,
    args: Json<ExportRequest>,
    projection_sha256: String,
    issuer_generation: i64,
    grant_generation: i64,
    incarnation: Uuid,
}

async fn load_export(
    pool: &PgPool,
    operation: Uuid,
    source_manifest: [u8; 32],
) -> Result<ExportScope, Error> {
    let mut tx = pool.begin().await?;
    let pending = pending_export(&mut tx, operation).await?;
    if !pending.args.0.supported() {
        return Err(Error::Forbidden);
    }
    let live = Issuer {
        id: &pending.issuer,
        owner: true,
        capability: "backup_export",
        write: true,
    }
    .lock(&mut tx, &pending.project)
    .await
    .map_err(|_| Error::Forbidden)?;
    let valid:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_generations g JOIN checklist.objects m ON m.id=g.manifest_object
                       WHERE g.id=$1 AND g.state='complete' AND g.manifest_sha256=$2 AND m.sha256=$2
                         AND m.bucket_role='operator_recovery' AND m.state='available')",
    ).bind(pending.args.0.backup_id.to_string()).bind(source_manifest.as_slice()).fetch_one(&mut *tx).await?;
    if live.principal != pending.principal
        || live.issuer_generation != pending.issuer_generation
        || live.grant_generation != pending.grant_generation
        || live.incarnation != pending.incarnation
        || !valid
        || projection_available(&mut tx, &pending.project, &pending.args.0)
            .await?
            .as_deref()
            != Some(&pending.projection_sha256)
    {
        return Err(Error::Forbidden);
    }
    let scope = fingerprint(&(
        pending.args.0.backup_id,
        &pending.project,
        &pending.issuer,
        &pending.principal,
        live.incarnation,
        live.issuer_generation,
        live.grant_generation,
        live.epoch,
        FORMAT,
    ))?;
    tx.commit().await?;
    Ok(ExportScope {
        backup: pending.args.0.backup_id,
        project: pending.project,
        scope,
        issuer: pending.issuer,
        principal: pending.principal,
        issuer_generation: live.issuer_generation,
        grant_generation: live.grant_generation,
        incarnation: live.incarnation,
        projection_sha256: pending.projection_sha256,
    })
}

async fn pending_export(db: &mut PgConnection, operation: Uuid) -> Result<PendingExport, Error> {
    sqlx::query_as(
        "SELECT o.project_id::text AS project,o.principal::text,p.device_id::text AS issuer,
                o.intent->'args' AS args,o.intent->>'projection_sha256' AS projection_sha256,
                p.device_generation::bigint AS issuer_generation,o.grant_generation::bigint,o.incarnation
         FROM checklist.operations o JOIN checklist.internal_receipts r ON r.id='operation-authority:'||o.id::text
              AND r.family='operation_authority'
         JOIN checklist.owner_proofs p ON p.challenge_id::text=o.intent->>'owner_proof_id'
              AND p.command_id::text=o.command_id AND p.action=o.method AND p.principal=o.principal
              AND p.incarnation=o.incarnation AND p.payload_digest=o.intent_digest AND p.project_id=o.project_id
              AND p.device_id=r.details#>>'{identity,issuer}'
         WHERE o.id=$1 AND o.method='backup_export' AND o.state='running' AND o.project_id IS NOT NULL
           AND r.details#>>'{identity,kind}'='owner_device'",
    ).bind(operation).fetch_optional(db).await?.ok_or(Error::Forbidden)
}
