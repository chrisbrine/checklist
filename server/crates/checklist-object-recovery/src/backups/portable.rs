use super::{Error, ExactStorage, FileProof, StoredObject, capture::create_private};
use crate::{
    cleanup::{exclusive_effect, schedule::fingerprint},
    versions::Issuer,
};
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, PgPool, types::Json};
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use uuid::Uuid;

mod projection;
mod publication;

pub use checklist_object_operations::portable_read::{PartRequest, PortableRead};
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

#[derive(Clone, Serialize, Deserialize)]
struct Part {
    id: Uuid,
    bytes: u64,
    sha256: [u8; 32],
}

#[derive(Serialize)]
struct PortableManifest<'a> {
    format: &'static str,
    version: u32,
    export_id: Uuid,
    project_id: &'a str,
    parts: &'a [Part],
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
        let binding = load_export(&self.pool, operation, source_manifest).await?;
        let mut file = create_private(spool).await?;
        let mut proofs = Vec::new();
        let mut basis = ProjectionDigest::new();
        for data in projection {
            let bytes = basis.add(&binding.project, &data?)?;
            file.write_all(&bytes).await.map_err(|_| Error::Unproved)?;
            proofs.push(FileProof::of(&bytes));
        }
        if crate::versions::hash_text(&basis.finish()?) != binding.projection_sha256 {
            return Err(Error::Unproved);
        }
        file.rewind().await.map_err(|_| Error::Unproved)?;
        let mut db = exclusive_effect(&self.pool, operation).await?;
        let mut parts = Vec::with_capacity(proofs.len());
        let mut bytes = Vec::new();
        for (ordinal, proof) in proofs.into_iter().enumerate() {
            bytes.resize(proof.bytes as usize, 0);
            file.read_exact(&mut bytes)
                .await
                .map_err(|_| Error::Unproved)?;
            if FileProof::of(&bytes) != proof {
                return Err(Error::Unproved);
            }
            parts.push(
                self.stage(&mut db, operation, ordinal, &bytes, proof)
                    .await?,
            );
        }
        let doc = PortableManifest {
            format: "portable_export",
            version: FORMAT,
            export_id: operation,
            project_id: &binding.project,
            parts: &parts,
        };
        let bytes = serde_json::to_vec(&doc).map_err(|_| Error::Unproved)?;
        let manifest = self
            .stage(&mut db, operation, MAX_PARTS, &bytes, FileProof::of(&bytes))
            .await?;
        Ok(PreparedExport {
            id: operation,
            backup: binding.backup,
            project: binding.project,
            scope: binding.scope,
            issuer: binding.issuer,
            principal: binding.principal,
            issuer_generation: binding.issuer_generation,
            grant_generation: binding.grant_generation,
            incarnation: binding.incarnation,
            manifest,
            parts,
        })
    }

    async fn stage(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        ordinal: usize,
        bytes: &[u8],
        proof: FileProof,
    ) -> Result<Part, Error> {
        let mut raw: [u8; 16] = fingerprint(&(operation, ordinal))?[..16]
            .try_into()
            .expect("UUID bytes");
        raw[6] = (raw[6] & 0x0f) | 0x80;
        raw[8] = (raw[8] & 0x3f) | 0x80;
        let id = Uuid::from_bytes(raw);
        let locator = self
            .storage
            .locator(&format!("portable/{operation}/{id}"))?;
        let mut tx = db.begin().await?;
        sqlx::query(
            "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
                   object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$1,'export',1,1,$2,'portable_export',$3,'export',$4,$5,'verifying',clock_timestamp(),clock_timestamp())
             ON CONFLICT(id) DO NOTHING",
        ).bind(id).bind(locator.bucket()).bind(locator.key()).bind(proof.bytes as i64).bind(proof.sha256.as_slice())
            .execute(&mut *tx).await?;
        let exact:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.objects WHERE id=$1 AND bucket=$2 AND object_key=$3
                AND size=$4 AND sha256=$5 AND state IN ('available','verifying')
                AND kind='export' AND bucket_role='portable_export' AND provider_version IS NULL AND object_version=1)",
        ).bind(id).bind(locator.bucket()).bind(locator.key()).bind(proof.bytes as i64)
            .bind(proof.sha256.as_slice()).fetch_one(&mut *tx).await?;
        if !exact {
            return Err(Error::Changed);
        }
        tx.commit().await?;
        if self.storage.absent(&locator).await? {
            self.storage.upload_bytes(&locator, bytes).await?;
        } else {
            self.storage
                .verify(&StoredObject {
                    locator: locator.clone(),
                    proof,
                })
                .await?;
        }
        let changed = sqlx::query(
            "UPDATE checklist.objects SET state='available',updated_at=clock_timestamp()
             WHERE id=$1 AND state IN ('verifying','available') AND bucket=$2 AND object_key=$3
               AND size=$4 AND sha256=$5 AND provider_version IS NULL AND object_version=1",
        )
        .bind(id)
        .bind(locator.bucket())
        .bind(locator.key())
        .bind(proof.bytes as i64)
        .bind(proof.sha256.as_slice())
        .execute(db)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(Error::Changed);
        }
        Ok(Part {
            id,
            bytes: proof.bytes,
            sha256: proof.sha256,
        })
    }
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
