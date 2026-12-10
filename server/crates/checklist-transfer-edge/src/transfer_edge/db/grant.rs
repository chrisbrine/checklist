use super::{Error, Request};
use crate::backend::{BucketNames, GrantBinding, ReadRange, Transfer, checksum};
use checklist_object_operations::reads::LOCK_PROJECT_ICON_REFERENCE;
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

mod upload;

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
    let issuer_is_owner = issuer_kind == "owner_device";
    if !issuer_is_owner && issuer_kind != "agent_session" {
        return Err(Error::Forbidden);
    }
    let issuer = (issuer, principal, issuer_generation);
    let (grant, discovered_bucket, discovered_key) = read_grant(tx, id, &issuer, false).await?;
    if grant.binding.authority_epoch != epoch
        || grant.binding.locator.bucket() != discovered_bucket
        || (issuer_is_owner && grant.binding.agent_scope.is_some())
    {
        return Err(Error::Forbidden);
    }
    match &grant.project {
        Some(project) if grant.bucket_role == "managed" => {
            grant
                .lock_managed_authority(tx, project, issuer_is_owner, epoch, incarnation)
                .await?;
        }
        None if grant.bucket_role == "portable_export"
            && issuer_is_owner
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
    grant.check_object(tx, &key, issuer_is_owner).await?;
    Ok(grant)
}

const GRANT_FIELDS: &str = "SELECT o.id AS object_id, o.project_id::text AS project, o.bucket, o.object_key, o.bucket_role,
                o.size::bigint AS object_bytes, o.sha256::bytea AS sha256,
                g.generation::bigint, g.method, g.locator,
                g.expected_bytes::bigint, g.range_from::bigint, g.range_to::bigint,
                g.hold_id::text, g.upload_id, g.source_scope::bytea AS source_scope
         FROM checklist.transfer_grants g JOIN checklist.objects o ON o.id=g.object_id
         WHERE g.id=$1 AND g.issuer_id=$2 AND g.issuer_generation=$3 AND o.provider_version IS NULL AND
               ((g.method='GET' AND o.state='available') OR (g.method='PUT' AND o.state='reserved'))";

async fn read_grant(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    issuer: &(String, String, i64),
    lock: bool,
) -> Result<(Grant, String, String), Error> {
    let lock = if lock { " FOR SHARE OF g,o" } else { "" };
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{GRANT_FIELDS}{lock}")))
        .bind(id)
        .bind(&issuer.0)
        .bind(issuer.2)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Forbidden)?;
    let binding_record: Value = row.try_get("locator")?;
    let binding: GrantBinding =
        serde_json::from_value(binding_record.clone()).map_err(|_| Error::Forbidden)?;
    let grant = Grant {
        id,
        issuer: issuer.0.clone(),
        principal: issuer.1.clone(),
        project: row.try_get("project")?,
        generation: row.try_get("generation")?,
        issuer_generation: issuer.2,
        bucket_role: row.try_get("bucket_role")?,
        hold: row.try_get("hold_id")?,
        upload: row.try_get("upload_id")?,
        object_id: row.try_get("object_id")?,
        binding,
        binding_record,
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
    Ok((grant, row.try_get("bucket")?, row.try_get("object_key")?))
}

impl Grant {
    async fn check_object(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        key: &str,
        issuer_is_owner: bool,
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
        } else if self.binding.locator.key() != key || !self.valid_get_range(issuer_is_owner) {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    fn valid_get_range(&self, issuer_is_owner: bool) -> bool {
        match self.range {
            Some(range) => {
                range.end() < self.object_bytes && range.end() - range.start() + 1 == self.bytes
            }
            None => (self.bytes > 0 || issuer_is_owner) && self.bytes == self.object_bytes,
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

    async fn lock_managed_authority(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        project: &str,
        owner: bool,
        epoch: i64,
        incarnation: Uuid,
    ) -> Result<(), Error> {
        let (role, capability) = self.managed_role(owner)?;
        sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM checklist.object_authority($1,$2,$3,$4,$5,$6) a
             WHERE a.principal=$7 AND a.issuer_generation=$8 AND a.grant_generation=$9
               AND a.epoch=$10 AND a.incarnation=$11",
        )
        .bind(&self.issuer)
        .bind(project)
        .bind(owner)
        .bind(role)
        .bind(capability)
        .bind(self.put)
        .bind(&self.principal)
        .bind(self.issuer_generation)
        .bind(self.generation)
        .bind(epoch)
        .bind(incarnation)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Forbidden)?;
        Ok(())
    }

    fn managed_role(&self, owner: bool) -> Result<(&str, &str), Error> {
        let (role, capability) = match (&self.binding.agent_scope, owner) {
            (Some(action), false) => (action.role.as_str(), action.capability.as_str()),
            (None, true) => ("worker", "owner"),
            _ => return Err(Error::Forbidden),
        };
        if [role, capability]
            .iter()
            .any(|value| value.is_empty() || value.len() > 128)
        {
            return Err(Error::Forbidden);
        }
        Ok((role, capability))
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
