use super::{Error, Request};
use crate::backend::{BucketNames, GrantBinding, ReadRange, Transfer, checksum};
use serde_json::Value;
use sqlx::{
    ConnectOptions, PgPool, Postgres, Row, Transaction,
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
};
use std::{net::IpAddr, str::FromStr, time::Duration};
use time::OffsetDateTime;
use tokio::{sync::Semaphore, time::Instant};
use uuid::Uuid;

pub const GLOBAL_LIMIT: u32 = 32;
pub const ISSUER_LIMIT: u32 = 2;
pub const DEADLINE: Duration = Duration::from_secs(15 * 60);
// Database lock ABI shared with checklist-store::base::ADMISSION_LOCK. The
// store takes it exclusively before moving installation/incarnation fences.
const INSTALLATION_LOCK: i64 = 0x434c_4144_4d49_5401;
const CAPACITY_LOCK: i64 = 0x434c_5452_414e_5346;

pub struct Authority {
    pool: PgPool,
    server_id: Uuid,
    incarnation: Uuid,
    admission_lane: Semaphore,
    lifetime: Duration,
}

pub(super) struct Admission {
    pub(super) id: Uuid,
    pub(super) grant: Grant,
    pub(super) deadline: Instant,
}

pub(super) struct Grant {
    id: Uuid,
    issuer: String,
    principal: String,
    project: Option<String>,
    generation: i64,
    issuer_generation: i64,
    bucket_role: String,
    hold: Option<String>,
    upload: Option<Uuid>,
    object_id: Uuid,
    pub(super) binding: GrantBinding,
    pub(super) bytes: u64,
    pub(super) object_bytes: u64,
    pub(super) sha256: [u8; 32],
    scope: [u8; 32],
    pub(super) range: Option<ReadRange>,
    pub(super) put: bool,
}

impl Authority {
    pub async fn connect(
        database: &str,
        server_id: Uuid,
        incarnation: Uuid,
        ca: Option<&[u8]>,
    ) -> Result<Self, Error> {
        let mut config = PgConnectOptions::from_str(database)
            .map_err(|_| Error::Unavailable)?
            .disable_statement_logging();
        let loopback = config
            .get_host()
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
        if !loopback && config.get_socket().is_none() {
            config = config.ssl_mode(PgSslMode::VerifyFull);
        }
        if let Some(ca) = ca {
            config = config.ssl_root_cert_from_pem(ca.to_vec());
        }
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .min_connections(2)
            .acquire_timeout(Duration::from_secs(2))
            .connect_with(config)
            .await
            .map_err(|_| Error::Unavailable)?;
        let authority = Self {
            pool,
            server_id,
            incarnation,
            admission_lane: Semaphore::new(1),
            lifetime: DEADLINE,
        };
        let mut tx = authority.begin().await?;
        authority.installation(&mut tx).await?;
        tx.rollback().await?;
        Ok(authority)
    }

    /// A deployment may use a smaller total duration. The primary enforces the absolute
    /// deadline for every process, regardless of its local clock or duration setting.
    pub fn shorten_deadline(&mut self, lifetime: Duration) -> Result<(), Error> {
        if lifetime.is_zero() || lifetime > DEADLINE {
            return Err(Error::Unavailable);
        }
        self.lifetime = lifetime;
        Ok(())
    }

    async fn begin(&self) -> Result<Transaction<'static, Postgres>, Error> {
        let tx = self.pool.begin_with("BEGIN READ WRITE").await?;
        bounded(tx).await
    }

    async fn installation(&self, tx: &mut Transaction<'_, Postgres>) -> Result<i64, Error> {
        sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(INSTALLATION_LOCK)
            .execute(&mut **tx)
            .await?;
        // Event publication updates the singleton row. The advisory lock already
        // fences installation changes, so the reader takes no heavyweight row lock.
        sqlx::query_scalar(
            "SELECT authority_epoch::bigint FROM checklist.installation
             WHERE singleton AND server_id=$1 AND incarnation=$2 AND admission_mode='writable'
               AND NOT pg_is_in_recovery()
               AND NOT EXISTS (SELECT 1 FROM checklist.promotion_boundary WHERE promoted_at IS NULL)",
        )
        .bind(self.server_id)
        .bind(self.incarnation)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Forbidden)
    }

    pub(super) async fn admit(
        &self,
        req: &Request,
        buckets: &BucketNames,
    ) -> Result<Admission, Error> {
        // A single local admission operation can use the capacity lock or a connection. Already
        // admitted streams share the other connection and never wait behind an admission queue.
        let _permit = self
            .admission_lane
            .try_acquire()
            .map_err(|_| Error::Capacity)?;
        let tx = self
            .pool
            .try_begin_with("BEGIN READ WRITE")
            .await?
            .ok_or(Error::Capacity)?;
        let mut tx = bounded(tx).await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(CAPACITY_LOCK)
            .execute(&mut *tx)
            .await?;
        let epoch = self.installation(&mut tx).await?;
        let grant = lock_grant(&mut tx, req.id, epoch, self.incarnation).await?;
        if !grant.matches(req, buckets) {
            return Err(Error::Forbidden);
        }
        let started = Instant::now();
        let (now, expires): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
            "SELECT clock_timestamp(), expires_at FROM checklist.transfer_grants WHERE id=$1",
        )
        .bind(req.id)
        .fetch_one(&mut *tx)
        .await?;
        if expires <= now {
            return Err(Error::Forbidden);
        }
        let deadline = now + self.lifetime;
        grant.check_reservation(&mut tx, deadline).await?;
        let (all, issuer): (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE g.issuer_id=$2)
             FROM checklist.transfer_admissions a JOIN checklist.transfer_grants g ON g.id=a.grant_id
             WHERE a.finished_at IS NULL AND a.deadline > $1",
        ).bind(now).bind(&grant.issuer).fetch_one(&mut *tx).await?;
        if all >= GLOBAL_LIMIT as i64 || issuer >= ISSUER_LIMIT as i64 {
            return Err(Error::Capacity);
        }
        if let Some(upload) = grant.upload {
            let used: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions a
                 JOIN checklist.transfer_grants g ON g.id=a.grant_id WHERE g.upload_id=$1)",
            )
            .bind(upload)
            .fetch_one(&mut *tx)
            .await?;
            if used {
                return Err(Error::Forbidden);
            }
        }
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline) VALUES ($1,$2,$3,$4)")
            .bind(id).bind(req.id).bind(now).bind(deadline).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Admission {
            id,
            grant,
            deadline: started + self.lifetime,
        })
    }

    /// The callback is synchronous. Its caller may hand off one bounded chunk with a
    /// nonblocking write. It cannot await transport readiness while the fence is held.
    pub(super) async fn recheck<T>(
        &self,
        admission: &Admission,
        handoff: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        // The transport's absolute deadline also covers pool wait, lock wait and commit.
        let mut tx = self.begin().await?;
        let epoch = self.installation(&mut tx).await?;
        let current = lock_grant(&mut tx, admission.grant.id, epoch, self.incarnation).await?;
        if !current.same_transfer(&admission.grant) {
            return Err(Error::Forbidden);
        }
        let deadline = sqlx::query_scalar::<_, OffsetDateTime>(
            "SELECT deadline FROM checklist.transfer_admissions
             WHERE id=$1 AND grant_id=$2 AND finished_at IS NULL
               AND edge_ended_at IS NULL AND proxy_ended_at IS NULL AND deadline > clock_timestamp()
             FOR SHARE",
        )
        .bind(admission.id)
        .bind(admission.grant.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Forbidden)?;
        current.check_reservation(&mut tx, deadline).await?;
        if Instant::now() >= admission.deadline {
            return Err(Error::Deadline);
        }
        let result = handoff();
        // A commit error stops the transfer. It cannot release a pending capacity charge.
        tx.commit().await?;
        result
    }

    pub(super) async fn end(&self, admission: &Admission) -> Result<(), Error> {
        // Called only after both owned transports and their pending buffers have been dropped.
        sqlx::query(
            "WITH ended AS (SELECT clock_timestamp() AS at)
             UPDATE checklist.transfer_admissions
             SET edge_ended_at=ended.at, proxy_ended_at=ended.at, finished_at=ended.at
             FROM ended WHERE id=$1 AND grant_id=$2 AND finished_at IS NULL",
        )
        .bind(admission.id)
        .bind(admission.grant.id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

async fn bounded(
    mut tx: Transaction<'static, Postgres>,
) -> Result<Transaction<'static, Postgres>, Error> {
    sqlx::query("SET LOCAL statement_timeout = '1500ms'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn lock_grant(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    epoch: i64,
    incarnation: Uuid,
) -> Result<Grant, Error> {
    // Take the same issuer and project-grant row locks as identity revocation. Keep
    // these before the hold/upload locks so revocation cannot interleave with a handoff.
    let (issuer, principal, issuer_kind, issuer_generation): (String, String, String, i64) = sqlx::query_as(
        "SELECT i.id::text, i.principal::text, i.kind::text, i.generation::bigint
         FROM checklist.issuer_bindings i JOIN checklist.transfer_grants g ON g.issuer_id=i.id
         WHERE g.id=$1 AND i.revoked_at IS NULL AND i.generation=g.issuer_generation FOR SHARE OF i",
    ).bind(id).fetch_optional(&mut **tx).await?.ok_or(Error::Forbidden)?;
    let row = sqlx::query(
        "SELECT o.id AS object_id, o.project_id::text AS project, o.bucket, o.object_key, o.bucket_role,
                o.size::bigint AS object_bytes, o.sha256::bytea AS sha256,
                g.generation::bigint, g.method, g.locator,
                g.expected_bytes::bigint, g.range_from::bigint, g.range_to::bigint,
                g.hold_id::text, g.upload_id, g.source_scope::bytea AS source_scope
         FROM checklist.transfer_grants g JOIN checklist.objects o ON o.id=g.object_id
         WHERE g.id=$1 AND g.issuer_id=$2 AND g.issuer_generation=$3 AND o.provider_version IS NULL AND
               ((g.method='GET' AND o.state='available') OR (g.method='PUT' AND o.state='reserved'))
         FOR SHARE OF g,o",
    ).bind(id).bind(&issuer).bind(issuer_generation).fetch_optional(&mut **tx).await?.ok_or(Error::Forbidden)?;
    let binding: GrantBinding = serde_json::from_value(row.try_get::<Value, _>("locator")?)
        .map_err(|_| Error::Forbidden)?;
    let grant = Grant {
        id,
        issuer,
        principal,
        project: row.try_get("project")?,
        generation: row.try_get("generation")?,
        issuer_generation,
        bucket_role: row.try_get("bucket_role")?,
        hold: row.try_get("hold_id")?,
        upload: row.try_get("upload_id")?,
        object_id: row.try_get("object_id")?,
        binding,
        bytes: row
            .try_get::<i64, _>("expected_bytes")?
            .try_into()
            .map_err(|_| Error::Forbidden)?,
        object_bytes: row
            .try_get::<i64, _>("object_bytes")?
            .try_into()
            .map_err(|_| Error::Forbidden)?,
        sha256: row
            .try_get::<Vec<u8>, _>("sha256")?
            .try_into()
            .map_err(|_| Error::Forbidden)?,
        scope: row
            .try_get::<Vec<u8>, _>("source_scope")?
            .try_into()
            .map_err(|_| Error::Forbidden)?,
        range: match (
            row.try_get::<Option<i64>, _>("range_from")?,
            row.try_get::<Option<i64>, _>("range_to")?,
        ) {
            (Some(from), Some(to)) if from >= 0 && to >= from => {
                Some(ReadRange::new(from as u64, to as u64).map_err(|_| Error::Forbidden)?)
            }
            (None, None) => None,
            _ => return Err(Error::Forbidden),
        },
        put: row.try_get::<&str, _>("method")? == "PUT",
    };
    if grant.binding.authority_epoch != epoch
        || grant.binding.locator.bucket() != row.try_get::<&str, _>("bucket")?
    {
        return Err(Error::Forbidden);
    }
    let issuer_is_owner = issuer_kind == "owner_device";
    if (issuer_is_owner && grant.binding.agent_scope.is_some())
        || (!issuer_is_owner && issuer_kind != "agent_session")
    {
        return Err(Error::Forbidden);
    }
    match &grant.project {
        Some(project) if grant.bucket_role == "managed" => {
            let workspace = sqlx::query_scalar::<_, Option<String>>(
                "SELECT workspace_id::text FROM checklist.project_grants
                 WHERE project_id=$1 AND issuer_id=$2 AND generation=$3 AND revoked_at IS NULL FOR SHARE",
            ).bind(project).bind(&grant.issuer).bind(grant.generation)
                .fetch_optional(&mut **tx).await?.ok_or(Error::Forbidden)?;
            match (issuer_is_owner, workspace) {
                (true, None) => {}
                (false, Some(workspace)) => {
                    grant.lock_agent_authority(tx, project, &workspace).await?
                }
                _ => return Err(Error::Forbidden),
            }
        }
        None if grant.bucket_role == "portable_export"
            && issuer_is_owner
            && grant.generation == epoch
            && !grant.put =>
        {
            sqlx::query_scalar::<_, i32>(
                "SELECT 1 FROM checklist.transfer_grants g
                 JOIN checklist.portable_exports e ON e.id=g.portable_export_id
                 JOIN checklist.objects m ON m.id=e.manifest_object
                 WHERE g.id=$1 AND e.incarnation=$2 AND e.principal=$3 AND e.scope_digest=g.source_scope
                   AND m.state='available' AND m.provider_version IS NULL AND m.sha256=e.manifest_digest
                 FOR SHARE OF e,m",
            ).bind(id).bind(incarnation).bind(&grant.principal)
                .fetch_optional(&mut **tx).await?.ok_or(Error::Forbidden)?;
        }
        _ => return Err(Error::Forbidden),
    }
    if !grant.put {
        let removing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.object_removal_intents
             WHERE object_id=$1 AND state='admitted')",
        )
        .bind(grant.object_id)
        .fetch_one(&mut **tx)
        .await?;
        if removing {
            return Err(Error::Forbidden);
        }
    }
    if grant.put {
        if grant.binding.locator.staging_upload() != grant.upload
            || grant.bytes != grant.object_bytes
        {
            return Err(Error::Forbidden);
        }
    } else if grant.binding.locator.key() != row.try_get::<&str, _>("object_key")?
        || match grant.range {
            Some(range) => {
                range.end() >= grant.object_bytes || range.end() - range.start() + 1 != grant.bytes
            }
            None => !issuer_is_owner || grant.bytes != grant.object_bytes,
        }
    {
        return Err(Error::Forbidden);
    }
    Ok(grant)
}

impl Grant {
    fn matches(&self, req: &Request, buckets: &BucketNames) -> bool {
        if self.put != req.put
            || !self.binding.matches_target(&req.target)
            || !self.binding.locator.route_matches(req.path())
        {
            return false;
        }
        if self.put {
            req.length == Some(self.bytes)
                && req.checksum.as_deref() == Some(checksum(&self.sha256).as_str())
                && req.range.is_none()
                && buckets.allows(
                    &self.binding.locator,
                    Transfer::Put {
                        bytes: self.bytes,
                        sha256: self.sha256,
                    },
                )
        } else {
            req.length.is_none()
                && req.range == self.range.map(ReadRange::header)
                && buckets.allows(&self.binding.locator, Transfer::Get { range: self.range })
        }
    }

    fn same_transfer(&self, prior: &Self) -> bool {
        self.id == prior.id
            && self.issuer == prior.issuer
            && self.principal == prior.principal
            && self.project == prior.project
            && self.issuer_generation == prior.issuer_generation
            && self.generation == prior.generation
            && self.bucket_role == prior.bucket_role
            && self.object_id == prior.object_id
            && self.hold == prior.hold
            && self.upload == prior.upload
            && self.put == prior.put
            && self.bytes == prior.bytes
            && self.object_bytes == prior.object_bytes
            && self.scope == prior.scope
            && self.sha256 == prior.sha256
            && self.range == prior.range
            && self.binding.locator == prior.binding.locator
            && self.binding.authority_epoch == prior.binding.authority_epoch
            && self.binding.target_sha256 == prior.binding.target_sha256
            && self.binding.agent_scope == prior.binding.agent_scope
    }

    async fn lock_agent_authority(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        project: &str,
        workspace: &str,
    ) -> Result<(), Error> {
        let action = self.binding.agent_scope.as_ref().ok_or(Error::Forbidden)?;
        if [&action.role, &action.capability]
            .iter()
            .any(|value| value.is_empty() || value.len() > 128)
        {
            return Err(Error::Forbidden);
        }
        // Identity owns these broker records. Use the same live rows as the
        // 5A command authorizer, including revocation of the agent's machine.
        sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM checklist.sessions s
             JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
             JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.machine_id=s.machine_id
             JOIN checklist.issuer_bindings m ON m.id=w.machine_id
             JOIN checklist.identity_machines im ON im.issuer_id=m.id
             JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
             JOIN checklist.project_grants mg ON mg.project_id=w.project_id AND mg.issuer_id=m.id
             JOIN checklist.project_grants ag ON ag.project_id=w.project_id AND ag.issuer_id=s.id
             WHERE s.id=$1 AND s.authorization_generation=$2 AND s.state='active' AND s.ended_at IS NULL
               AND w.project_id=$3 AND w.id=$4 AND w.revision=b.workspace_revision AND w.revoked_at IS NULL
               AND b.attestation->>'workspace_id'=w.id
               AND b.attestation->>'root_ref'=w.root_ref
               AND b.attestation->>'root_fingerprint'=encode(w.root_fingerprint, 'hex')
               AND b.attestation->>'binding_scope'=w.binding_scope
               AND im.providers ? (b.attestation->>'provider')
               AND m.kind='machine' AND m.revoked_at IS NULL AND m.generation=b.machine_generation
               AND mg.generation=b.machine_grant_generation AND mg.revoked_at IS NULL
               AND (mg.workspace_id IS NULL OR mg.workspace_id=w.id)
               AND (NOT $5 OR w.permission='write')
               AND (b.attestation->'roles') ? $6::text
               AND (b.attestation->'capabilities') ? $7::text
               AND ag.capabilities ? $7::text AND mg.capabilities ? $7::text AND wc.capabilities ? $7::text
             FOR SHARE OF s,b,w,m,im,wc,mg,ag",
        ).bind(&self.issuer).bind(self.issuer_generation).bind(project).bind(workspace)
            .bind(self.put).bind(&action.role).bind(&action.capability)
            .fetch_optional(&mut **tx).await?.ok_or(Error::Forbidden)?;
        Ok(())
    }

    async fn check_reservation(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        deadline: OffsetDateTime,
    ) -> Result<(), Error> {
        if let Some(hold) = &self.hold {
            sqlx::query_scalar::<_, i32>(
                "SELECT 1 FROM checklist.storage_holds WHERE id=$1 AND object_id=$2
                 AND project_id IS NOT DISTINCT FROM $3::text AND state='active' AND expires_at >= $4 FOR SHARE",
            ).bind(hold).bind(self.object_id).bind(&self.project).bind(deadline)
                .fetch_optional(&mut **tx).await?.ok_or(Error::Forbidden)?;
        } else if let Some(upload) = self.upload {
            sqlx::query_scalar::<_, i32>(
                "SELECT 1 FROM checklist.uploads u JOIN checklist.issuer_bindings i ON i.principal=u.principal
                 WHERE u.id=$1 AND u.object_id=$2 AND i.id=$3 AND u.grant_generation=$4
                   AND u.staging_key=$5 AND u.expires_at >= $6 AND u.state='reserved'
                   AND u.staging_version IS NULL FOR SHARE OF u",
            ).bind(upload).bind(self.object_id).bind(&self.issuer).bind(self.generation)
                .bind(self.binding.locator.key()).bind(deadline)
                .fetch_optional(&mut **tx).await?.ok_or(Error::Forbidden)?;
        } else {
            return Err(Error::Forbidden);
        }
        Ok(())
    }
}
