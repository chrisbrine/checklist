use super::{Error, ExactStorage, FileProof, StoredObject, capture::create_private};
use crate::{
    backend::{Locator, SignedTransfer, Transfer},
    cleanup::{exclusive_effect, schedule::fingerprint},
    versions::{HOLD_SECONDS, Issuer, Objects, timestamp},
};
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, PgPool, types::Json};
use std::{
    fs::{File, OpenOptions, symlink_metadata},
    io::{BufRead, BufReader, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use uuid::Uuid;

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

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartRequest {
    pub export_id: Uuid,
    pub manifest_sha256: String,
    pub part_id: Uuid,
}

pub struct PortableRead {
    pub object_id: Uuid,
    pub size: i64,
    pub sha256: String,
    pub expires_at: String,
    pub signed: SignedTransfer,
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

impl PreparedExport {
    /// Call only inside the shared operation terminal callback. Recheck the
    /// same project authority, digest, incarnation and exact staged parts.
    pub async fn publish(&self, db: &mut PgConnection) -> Result<ExportReceipt, Error> {
        let current = Issuer {
            id: &self.issuer,
            owner: true,
            capability: "backup_export",
            write: true,
        }
        .lock(db, &self.project)
        .await
        .map_err(|_| Error::Forbidden)?;
        if current.incarnation != self.incarnation
            || current.principal != self.principal
            || current.issuer_generation != self.issuer_generation
            || current.grant_generation != self.grant_generation
        {
            return Err(Error::Forbidden);
        }
        let existing:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.operations WHERE id=$1 AND incarnation=$2 AND method='backup_export'
                           AND state='running' AND project_id=$3 AND principal=$4 AND intent#>>'{args,backup_id}'=$5)",
        ).bind(self.id).bind(self.incarnation).bind(&self.project).bind(&self.principal)
            .bind(self.backup.to_string()).fetch_one(&mut *db).await?;
        if !existing {
            return Err(Error::Forbidden);
        }
        let expected: Vec<_> = std::iter::once(&self.manifest)
            .chain(self.parts.iter())
            .collect();
        let ids: Vec<_> = expected.iter().map(|part| part.id).collect();
        let sizes: Vec<_> = expected.iter().map(|part| part.bytes as i64).collect();
        let hashes: Vec<_> = expected.iter().map(|part| part.sha256.to_vec()).collect();
        let count:i64=sqlx::query_scalar(
            "SELECT count(*) FROM checklist.objects o
             JOIN unnest($1::uuid[],$2::bigint[],$3::bytea[]) AS part(id,size,sha256)
               ON (o.id,o.size,o.sha256)=(part.id,part.size,part.sha256)
             WHERE o.bucket_role='portable_export' AND o.state='available'
               AND o.provider_version IS NULL AND o.object_key='portable/' || $4 || '/' || o.id::text",
        ).bind(&ids).bind(sizes).bind(hashes).bind(self.id.to_string()).fetch_one(&mut *db).await?;
        if count != ids.len() as i64 {
            return Err(Error::Unproved);
        }
        sqlx::query(
            "INSERT INTO checklist.portable_exports(id,backup_id,principal,scope_digest,incarnation,format_version,
                      manifest_object,manifest_digest,published_at,project_id,issuer_id,issuer_generation,grant_generation)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,clock_timestamp(),$9,$10,$11,$12)",
        ).bind(self.id).bind(self.backup.to_string()).bind(&self.principal).bind(self.scope.as_slice())
            .bind(self.incarnation).bind(FORMAT as i32).bind(self.manifest.id).bind(self.manifest.sha256.as_slice())
            .bind(&self.project).bind(&self.issuer).bind(self.issuer_generation).bind(self.grant_generation)
            .execute(&mut *db).await?;
        sqlx::query(
            "INSERT INTO checklist.portable_export_items(export_id,object_id,ordinal)
             SELECT $1,object_id,ordinal-1 FROM unnest($2::uuid[]) WITH ORDINALITY AS part(object_id,ordinal)",
        ).bind(self.id).bind(ids).execute(db).await?;
        Ok(ExportReceipt {
            export_id: self.id,
            manifest_id: self.manifest.id,
            manifest_sha256: crate::versions::hash_text(&self.manifest.sha256),
            part_count: self.parts.len(),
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
    let pending: PendingExport = sqlx::query_as(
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
    ).bind(operation).fetch_optional(&mut *tx).await?.ok_or(Error::Forbidden)?;
    let PendingExport {
        project,
        principal,
        issuer,
        args,
        projection_sha256,
        issuer_generation,
        grant_generation,
        incarnation,
    } = pending;
    if !args.0.supported() {
        return Err(Error::Forbidden);
    }
    let live = Issuer {
        id: &issuer,
        owner: true,
        capability: "backup_export",
        write: true,
    }
    .lock(&mut tx, &project)
    .await
    .map_err(|_| Error::Forbidden)?;
    let valid:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_generations g JOIN checklist.objects m ON m.id=g.manifest_object
                       WHERE g.id=$1 AND g.state='complete' AND g.manifest_sha256=$2 AND m.sha256=$2
                         AND m.bucket_role='operator_recovery' AND m.state='available')",
    ).bind(args.0.backup_id.to_string()).bind(source_manifest.as_slice()).fetch_one(&mut *tx).await?;
    if live.principal != principal
        || live.issuer_generation != issuer_generation
        || live.grant_generation != grant_generation
        || live.incarnation != incarnation
        || !valid
        || projection_available(&mut tx, &project, &args.0)
            .await?
            .as_deref()
            != Some(&projection_sha256)
    {
        return Err(Error::Forbidden);
    }
    let scope = fingerprint(&(
        args.0.backup_id,
        &project,
        &issuer,
        &principal,
        live.incarnation,
        live.issuer_generation,
        live.grant_generation,
        live.epoch,
        FORMAT,
    ))?;
    tx.commit().await?;
    Ok(ExportScope {
        backup: args.0.backup_id,
        project,
        scope,
        issuer,
        principal,
        issuer_generation: live.issuer_generation,
        grant_generation: live.grant_generation,
        incarnation: live.incarnation,
        projection_sha256,
    })
}

impl Objects {
    /// Mint or re-mint an exact manifest member. The signer and its API state
    /// need only managed/portable credentials. The committed grant is the only
    /// source of authority for the edge.
    pub async fn portable_read(
        &self,
        db: &mut PgConnection,
        issuer: &Issuer<'_>,
        project: &str,
        request: &PartRequest,
    ) -> Result<PortableRead, Error> {
        if !issuer.owner {
            return Err(Error::Forbidden);
        }
        let live = issuer
            .lock(db, project)
            .await
            .map_err(|_| Error::Forbidden)?;
        sqlx::query(
            "SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
        )
        .execute(&mut *db)
        .await?;
        let digest =
            crate::versions::hash_bytes(&request.manifest_sha256).map_err(|_| Error::Forbidden)?;
        let member: PortableMember = sqlx::query_as(
            "SELECT o.bucket,o.object_key,o.size::bigint,o.sha256::bytea,o.object_version::bigint,
                    e.scope_digest::bytea
             FROM checklist.portable_exports e JOIN checklist.objects m ON m.id=e.manifest_object
             JOIN checklist.portable_export_items i ON i.export_id=e.id
             JOIN checklist.objects o ON o.id=i.object_id
             WHERE e.id=$1 AND e.project_id=$2 AND e.issuer_id=$3 AND e.issuer_generation=$4
                AND e.grant_generation=$5 AND e.incarnation=$6 AND e.principal=$7 AND e.revoked_at IS NULL
                AND e.manifest_digest=$8 AND m.sha256=$8 AND m.state='available' AND m.provider_version IS NULL
                AND m.kind='export' AND m.bucket=o.bucket AND m.object_key='portable/'||e.id::text||'/'||m.id::text
                AND o.id=$9 AND o.state='available' AND o.provider_version IS NULL
                AND o.kind='export' AND o.bucket_role='portable_export'
                AND o.object_key='portable/'||e.id::text||'/'||o.id::text
             FOR SHARE OF e,m,i,o",
        ).bind(request.export_id).bind(project).bind(issuer.id).bind(live.issuer_generation)
            .bind(live.grant_generation).bind(live.incarnation).bind(&live.principal).bind(digest.as_slice())
            .bind(request.part_id).fetch_optional(&mut *db).await?.ok_or(Error::Missing)?;
        if member.bucket != self.buckets.exports() {
            return Err(Error::Forbidden);
        }
        let locator = Locator::new(&member.bucket, &member.object_key)?;
        let now: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *db)
            .await?;
        let expires = now + time::Duration::seconds(300);
        let hold_until = now + time::Duration::seconds(HOLD_SECONDS);
        let grant = Uuid::new_v4();
        let hold = Uuid::new_v4().to_string();
        let signed = self
            .require_signer()
            .map_err(|_| Error::Forbidden)?
            .sign(
                grant,
                live.epoch,
                locator,
                Transfer::Get { range: None },
                Duration::from_secs(300),
            )
            .await?;
        sqlx::query(
            "INSERT INTO checklist.storage_holds(id,object_id,revision,owner_reference_id,kind,state,expires_at)
             VALUES($1,$2,1,$3,'read','active',$4)",
        ).bind(&hold).bind(request.part_id).bind(issuer.id).bind(hold_until).execute(&mut *db).await?;
        sqlx::query(
            "INSERT INTO checklist.transfer_grants(id,object_id,method,source_scope,generation,locator,expected_bytes,
                     hold_id,created_at,expires_at,issuer_id,issuer_generation,portable_export_id,
                     portable_manifest_digest,portable_object_sha256,portable_object_version)
             VALUES($1,$2,'GET',$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)",
        ).bind(grant).bind(request.part_id).bind(member.scope_digest).bind(live.epoch)
            .bind(Json(&signed.binding)).bind(member.size)
            .bind(hold).bind(now).bind(expires).bind(issuer.id).bind(live.issuer_generation).bind(request.export_id)
            .bind(digest.as_slice()).bind(&member.sha256).bind(member.object_version)
            .execute(db).await?;
        Ok(PortableRead {
            object_id: request.part_id,
            size: member.size,
            sha256: crate::versions::hash_text(&member.sha256),
            expires_at: timestamp(expires),
            signed,
        })
    }
}

#[derive(sqlx::FromRow)]
struct PortableMember {
    bucket: String,
    object_key: String,
    size: i64,
    sha256: Vec<u8>,
    object_version: i64,
    scope_digest: Vec<u8>,
}

/// Seal a prebuilt projection in the operator channel. The owner routes can
/// observe availability, but cannot register or read its private source.
pub async fn register_projection(
    db: &mut PgConnection,
    project: &str,
    source: &super::StagedRecovery,
    projection: impl IntoIterator<Item = Result<PortablePart, Error>>,
) -> Result<String, Error> {
    seal_projection(
        db,
        project,
        source.generation(),
        source.manifest_sha256(),
        projection,
    )
    .await
}

/// The separate local operator supplies the digest of its verified snapshot.
/// Bind it to the exact published recovery object and bounded typed spool.
pub async fn seal_projection(
    db: &mut PgConnection,
    project: &str,
    backup: Uuid,
    source_manifest: [u8; 32],
    projection: impl IntoIterator<Item = Result<PortablePart, Error>>,
) -> Result<String, Error> {
    let mut basis = ProjectionDigest::new();
    for part in projection {
        basis.add(project, &part?)?;
    }
    let digest = crate::versions::hash_text(&basis.finish()?);
    let generation = backup.to_string();
    let count=sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,project_id,family,revision,subject_id,state,created_at,details)
         SELECT $1,$2,'portable_projection',1,$3,'verified',clock_timestamp(),
                jsonb_build_object('format_version',1,'source_sha256',encode(g.manifest_sha256,'hex'),
                                   'projection_sha256',$5::text)
         FROM checklist.backup_generations g JOIN checklist.backup_capture_barriers b ON b.backup_id=g.id
         JOIN checklist.objects m ON m.id=g.manifest_object
         WHERE g.id=$3 AND g.state='complete' AND g.verified_at IS NOT NULL
           AND g.manifest_sha256=$4 AND m.sha256=$4 AND m.state='available'
           AND m.bucket_role='operator_recovery' AND b.state='published'
           AND b.capture_metadata->'projects' ? $2 FOR SHARE OF g,b,m
         ON CONFLICT(id) DO NOTHING",
    ).bind(projection_id(&generation,project)).bind(project).bind(&generation)
        .bind(source_manifest.as_slice()).bind(&digest).execute(&mut *db).await?.rows_affected();
    if count == 1 {
        return Ok(digest);
    }
    let exact = projection_available(
        db,
        project,
        &ExportRequest {
            backup_id: backup,
            format_version: FORMAT,
        },
    )
    .await?;
    let source_matches: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_generations WHERE id=$1 AND manifest_sha256=$2)",
    ).bind(generation).bind(source_manifest.as_slice()).fetch_one(db).await?;
    if source_matches && exact.as_deref() == Some(digest.as_str()) {
        Ok(digest)
    } else {
        Err(Error::Changed)
    }
}

pub fn projection_spool(
    scratch: &Path,
    backup: Uuid,
    project: &str,
) -> Result<impl Iterator<Item = Result<PortablePart, Error>> + use<>, Error> {
    fn io(error: std::io::Error) -> Error {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::Missing
        } else {
            Error::Unproved
        }
    }
    if !scratch.is_absolute() {
        return Err(Error::Unproved);
    }
    let root = scratch.join("projections");
    let generation = root.join(backup.to_string());
    for path in [scratch, root.as_path(), generation.as_path()] {
        let data = symlink_metadata(path).map_err(io)?;
        if !data.is_dir() || data.mode() & 0o077 != 0 {
            return Err(Error::Unproved);
        }
    }
    let key = crate::versions::hash_text(
        ring::digest::digest(&ring::digest::SHA256, project.as_bytes()).as_ref(),
    );
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(generation.join(key))
        .map_err(io)?;
    let metadata = file.metadata().map_err(io)?;
    if !metadata.is_file() || metadata.mode() & 0o077 != 0 {
        return Err(Error::Unproved);
    }
    let mut reader = BufReader::new(file);
    Ok(std::iter::from_fn(move || {
        let mut line = Vec::new();
        match (&mut reader)
            .take((MAX_PART_BYTES + 2) as u64)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => None,
            Ok(_) if line.len() <= MAX_PART_BYTES + 1 && line.last() == Some(&b'\n') => {
                Some(serde_json::from_slice(&line).map_err(|_| Error::Unproved))
            }
            Ok(_) | Err(_) => Some(Err(Error::Unproved)),
        }
    }))
}

pub async fn projection_available(
    db: &mut PgConnection,
    project: &str,
    request: &ExportRequest,
) -> Result<Option<String>, Error> {
    if !request.supported() {
        return Ok(None);
    }
    let generation = request.backup_id.to_string();
    Ok(sqlx::query_scalar(
        "SELECT r.details->>'projection_sha256'
         FROM checklist.internal_receipts r JOIN checklist.backup_generations g ON g.id=r.subject_id
         JOIN checklist.objects m ON m.id=g.manifest_object
         WHERE r.id=$1 AND r.family='portable_projection' AND r.state='verified'
           AND r.project_id=$2 AND r.subject_id=$3 AND r.details->>'format_version'='1'
           AND g.state='complete' AND g.verified_at IS NOT NULL AND m.state='available'
           AND m.bucket_role='operator_recovery' AND m.sha256=g.manifest_sha256
           AND encode(g.manifest_sha256,'hex')=r.details->>'source_sha256'",
    )
    .bind(projection_id(&generation, project))
    .bind(project)
    .bind(&generation)
    .fetch_optional(db)
    .await?)
}

fn projection_id(backup: &str, project: &str) -> String {
    use ring::digest::{SHA256, digest};
    let id = digest(&SHA256, format!("{backup}/{project}").as_bytes());
    format!("portable:{}", crate::versions::hash_text(id.as_ref()))
}

struct ProjectionDigest {
    hash: ring::digest::Context,
    parts: usize,
    last_ticket: Option<String>,
}

impl ProjectionDigest {
    fn new() -> Self {
        Self {
            hash: ring::digest::Context::new(&ring::digest::SHA256),
            parts: 0,
            last_ticket: None,
        }
    }
    fn add(&mut self, project: &str, part: &PortablePart) -> Result<Vec<u8>, Error> {
        match part {
            PortablePart::Project(row) if self.parts == 0 && row.id == project => {}
            PortablePart::Tickets(rows)
                if self.parts > 0 && (1..=MAX_ROWS).contains(&rows.len()) =>
            {
                for row in rows {
                    if row.project_id != project
                        || self.last_ticket.as_ref().is_some_and(|id| id >= &row.id)
                    {
                        return Err(Error::Unproved);
                    }
                    self.last_ticket = Some(row.id.clone());
                }
            }
            _ => return Err(Error::Unproved),
        }
        let bytes = serde_json::to_vec(part).map_err(|_| Error::Unproved)?;
        if self.parts >= MAX_PARTS || bytes.len() > MAX_PART_BYTES {
            return Err(Error::ScheduleLimit);
        }
        self.hash.update(&(bytes.len() as u64).to_be_bytes());
        self.hash.update(&bytes);
        self.parts += 1;
        Ok(bytes)
    }
    fn finish(self) -> Result<[u8; 32], Error> {
        if self.parts == 0 {
            return Err(Error::Unproved);
        }
        Ok(self.hash.finish().as_ref().try_into().expect("SHA-256"))
    }
}
