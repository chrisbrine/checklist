use crate::{
    backend::{Locator, SignedTransfer, Transfer},
    versions::{Authority, HOLD_SECONDS, Issuer, Objects, timestamp},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, types::Json};
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::StorageError as Error;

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
        let member = load_member(db, issuer.id, &live, project, request, &digest).await?;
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

async fn load_member(
    db: &mut PgConnection,
    issuer: &str,
    live: &Authority,
    project: &str,
    request: &PartRequest,
    digest: &[u8; 32],
) -> Result<PortableMember, Error> {
    sqlx::query_as(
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
        ).bind(request.export_id).bind(project).bind(issuer).bind(live.issuer_generation)
            .bind(live.grant_generation).bind(live.incarnation).bind(&live.principal).bind(digest.as_slice())
            .bind(request.part_id).fetch_optional(&mut *db).await?.ok_or(Error::Missing)
}
