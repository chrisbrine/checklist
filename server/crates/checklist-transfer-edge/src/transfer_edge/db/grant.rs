use super::{Error, Request};
use crate::backend::{BucketNames, GrantBinding, ReadRange, Transfer, checksum};
use checklist_object_operations::reads::LOCK_PROJECT_ICON_REFERENCE;
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

mod authority;
mod upload;

use authority::IssuerKind;

pub(in crate::transfer_edge) struct Grant {
    pub(super) id: Uuid,
    pub(super) issuer: String,
    principal: String,
    project: Option<String>,
    generation: i64,
    issuer_generation: i64,
    bucket_role: String,
    hold: Option<String>,
    pub(super) upload: Option<Uuid>,
    object_id: Uuid,
    object_version: i64,
    pub(in crate::transfer_edge) binding: GrantBinding,
    binding_record: Value,
    pub(in crate::transfer_edge) bytes: u64,
    pub(in crate::transfer_edge) object_bytes: u64,
    pub(in crate::transfer_edge) sha256: [u8; 32],
    scope: [u8; 32],
    pub(in crate::transfer_edge) range: Option<ReadRange>,
    pub(in crate::transfer_edge) put: bool,
}

pub(super) async fn lock_grant(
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
    let kind = IssuerKind::parse(&issuer_kind)?;
    let issuer = (issuer, principal, issuer_generation);
    let (grant, discovered_bucket, discovered_key) = read_grant(tx, id, &issuer, false).await?;
    if grant.binding.authority_epoch != epoch || grant.binding.locator.bucket() != discovered_bucket
    {
        return Err(Error::Forbidden);
    }
    match &grant.project {
        Some(project) if grant.bucket_role == "managed" => {
            grant
                .lock_managed_authority(tx, project, kind, (epoch, incarnation))
                .await?;
        }
        None if grant.bucket_role == "portable_export"
            && kind == IssuerKind::Owner
            && grant.binding.agent_scope.is_none()
            && grant.binding.browser_scope.is_none()
            && grant.generation == epoch
            && !grant.put =>
        {
            let live = sqlx::query_scalar::<_, bool>(
                "SELECT checklist.lock_portable_transfer($1,$2,$3,$4)",
            )
            .bind(id)
            .bind(incarnation)
            .bind(&grant.principal)
            .bind(epoch)
            .fetch_one(&mut **tx)
            .await?;
            if !live {
                return Err(Error::Forbidden);
            }
        }
        _ => return Err(Error::Forbidden),
    }
    // Authority is pinned. Now lock the transfer and object, then recheck
    // discovery without accepting a changed locator or grant.
    let (current, bucket, key) = read_grant(tx, id, &issuer, true).await?;
    if !current.same_transfer(&grant) || bucket != discovered_bucket || key != discovered_key {
        return Err(Error::Forbidden);
    }
    grant
        .check_object(tx, &key, kind == IssuerKind::Owner)
        .await?;
    Ok(grant)
}

const GRANT_FIELDS: &str = "SELECT o.id AS object_id, o.object_version::bigint AS object_version, o.project_id::text AS project, o.bucket, o.object_key, o.bucket_role,
                o.size::bigint AS object_bytes, o.sha256::bytea AS sha256,
                g.generation::bigint, g.method, g.locator,
                g.expected_bytes::bigint, g.range_from::bigint, g.range_to::bigint,
                g.hold_id::text, g.upload_id, g.source_scope::bytea AS source_scope
         FROM checklist.transfer_grants g JOIN checklist.objects o ON o.id=g.object_id
         WHERE g.id=$1 AND g.issuer_id=$2 AND g.issuer_generation=$3 AND o.provider_version IS NULL AND
               ((g.method='GET' AND o.state='available') OR (g.method='PUT' AND o.state='reserved'))";

#[derive(sqlx::FromRow)]
struct GrantRow {
    object_id: Uuid,
    object_version: i64,
    project: Option<String>,
    bucket: String,
    object_key: String,
    bucket_role: String,
    object_bytes: i64,
    sha256: Vec<u8>,
    generation: i64,
    method: String,
    locator: Value,
    expected_bytes: i64,
    range_from: Option<i64>,
    range_to: Option<i64>,
    hold_id: Option<String>,
    upload_id: Option<Uuid>,
    source_scope: Vec<u8>,
}

async fn read_grant(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    issuer: &(String, String, i64),
    lock: bool,
) -> Result<(Grant, String, String), Error> {
    let lock = if lock { " FOR SHARE OF g,o" } else { "" };
    let row: GrantRow = sqlx::query_as(sqlx::AssertSqlSafe(format!("{GRANT_FIELDS}{lock}")))
        .bind(id)
        .bind(&issuer.0)
        .bind(issuer.2)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Forbidden)?;
    row.decode(id, issuer)
}

impl GrantRow {
    fn decode(
        self,
        id: Uuid,
        issuer: &(String, String, i64),
    ) -> Result<(Grant, String, String), Error> {
        let binding = serde_json::from_value(self.locator.clone()).map_err(|_| Error::Forbidden)?;
        let grant = Grant {
            id,
            issuer: issuer.0.clone(),
            principal: issuer.1.clone(),
            issuer_generation: issuer.2,
            project: self.project,
            generation: self.generation,
            bucket_role: self.bucket_role,
            hold: self.hold_id,
            upload: self.upload_id,
            object_id: self.object_id,
            object_version: self.object_version,
            binding,
            binding_record: self.locator,
            bytes: self
                .expected_bytes
                .try_into()
                .map_err(|_| Error::Forbidden)?,
            object_bytes: self.object_bytes.try_into().map_err(|_| Error::Forbidden)?,
            sha256: self.sha256.try_into().map_err(|_| Error::Forbidden)?,
            scope: self.source_scope.try_into().map_err(|_| Error::Forbidden)?,
            range: grant_range(self.range_from, self.range_to)?,
            put: self.method == "PUT",
        };
        Ok((grant, self.bucket, self.object_key))
    }
}

fn grant_range(from: Option<i64>, to: Option<i64>) -> Result<Option<ReadRange>, Error> {
    match (from, to) {
        (Some(from), Some(to)) if from >= 0 && to >= from => Ok(Some(
            ReadRange::new(from as u64, to as u64).map_err(|_| Error::Forbidden)?,
        )),
        (None, None) => Ok(None),
        _ => Err(Error::Forbidden),
    }
}

impl Grant {
    async fn check_object(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        key: &str,
        allow_empty: bool,
    ) -> Result<(), Error> {
        if !self.put {
            let removing: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM checklist.object_removal_intents
             WHERE object_id=$1 AND state='admitted')",
            )
            .bind(self.object_id)
            .fetch_one(&mut **tx)
            .await?;
            if removing {
                return Err(Error::Forbidden);
            }
        }
        if self.put {
            if self.binding.locator.staging_upload() != self.upload
                || self.bytes != self.object_bytes
            {
                return Err(Error::Forbidden);
            }
        } else if self.binding.locator.key() != key || !self.valid_get_range(allow_empty) {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    fn valid_get_range(&self, allow_empty: bool) -> bool {
        match self.range {
            Some(range) => {
                range.end() < self.object_bytes && range.end() - range.start() + 1 == self.bytes
            }
            None => (self.bytes > 0 || allow_empty) && self.bytes == self.object_bytes,
        }
    }

    pub(super) fn matches(&self, req: &Request, buckets: &BucketNames) -> bool {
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

    pub(super) fn same_transfer(&self, prior: &Self) -> bool {
        let identity = |grant: &Self| {
            (
                grant.id,
                grant.issuer_generation,
                grant.generation,
                grant.object_id,
                grant.object_version,
            )
        };
        let body = |grant: &Self| {
            (
                grant.put,
                grant.bytes,
                grant.object_bytes,
                grant.scope,
                grant.sha256,
                grant.range,
                grant.upload,
            )
        };
        identity(self) == identity(prior)
            && body(self) == body(prior)
            && self.issuer == prior.issuer
            && self.principal == prior.principal
            && self.project == prior.project
            && self.bucket_role == prior.bucket_role
            && self.hold == prior.hold
            && self.binding_record == prior.binding_record
    }

    pub(super) async fn check_reservation(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        deadline: OffsetDateTime,
    ) -> Result<(), Error> {
        if let Some(hold) = &self.hold {
            self.check_read_hold(tx, hold, deadline).await?;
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

    async fn check_read_hold(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        hold: &str,
        deadline: OffsetDateTime,
    ) -> Result<(), Error> {
        let icon: bool = sqlx::query_scalar(
            "SELECT h.kind='project_icon_reader'
             FROM checklist.storage_holds h JOIN checklist.objects o ON o.id=h.object_id
             WHERE h.id=$1 AND h.object_id=$2 AND h.project_id IS NOT DISTINCT FROM $3::text
               AND h.state='active' AND h.expires_at >= $4
               AND (h.kind='project_icon_reader')=(o.kind='project_icon')
               AND (h.kind<>'project_icon_reader' OR (h.attachment_id IS NULL AND o.ticket_id IS NULL
                    AND h.owner_reference_id=$5 AND h.details->'object_version'=to_jsonb(o.object_version)
                    AND h.details->>'sha256'=encode(o.sha256,'hex')))
             FOR SHARE OF h",
        )
        .bind(hold)
        .bind(self.object_id)
        .bind(&self.project)
        .bind(deadline)
        .bind(&self.principal)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Forbidden)?;
        if !icon {
            return Ok(());
        }
        if self.put {
            return Err(Error::Forbidden);
        }
        let project = self.project.as_deref().ok_or(Error::Forbidden)?;
        sqlx::query_scalar::<_, i32>(LOCK_PROJECT_ICON_REFERENCE)
            .bind(project)
            .bind(self.object_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Forbidden)?;
        Ok(())
    }
}
