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
        let (expires, hold_until) = (
            now + time::Duration::seconds(300),
            now + time::Duration::seconds(HOLD_SECONDS),
        );
        let (grant, hold) = (Uuid::new_v4(), Uuid::new_v4().to_string());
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
        record_portable_grant(
            db,
            (issuer.id, &live, request, &digest, &member),
            (grant, &hold, now, expires, hold_until, &signed),
        )
        .await?;
        Ok(PortableRead {
            object_id: request.part_id,
            size: member.size,
            sha256: crate::versions::hash_text(&member.sha256),
            expires_at: timestamp(expires),
            signed,
        })
    }
}

async fn record_portable_grant(
    db: &mut PgConnection,
    (issuer_id, live, request, digest, member): (
        &str,
        &crate::versions::Authority,
        &PartRequest,
        &[u8; 32],
        &PortableMember,
    ),
    (grant, hold, now, expires, hold_until, signed): (
        Uuid,
        &str,
        OffsetDateTime,
        OffsetDateTime,
        OffsetDateTime,
        &SignedTransfer,
    ),
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.storage_holds(id,object_id,revision,owner_reference_id,kind,state,expires_at)
         VALUES($1,$2,1,$3,'read','active',$4)",
    )
    .bind(hold)
    .bind(request.part_id)
    .bind(issuer_id)
    .bind(hold_until)
    .execute(&mut *db)
    .await?;
    sqlx::query(include_str!("portable_read_grant.sql"))
        .bind(grant)
        .bind(request.part_id)
        .bind(&member.scope_digest)
        .bind(live.epoch)
        .bind(Json(&signed.binding))
        .bind(member.size)
        .bind(hold)
        .bind(now)
        .bind(expires)
        .bind(issuer_id)
        .bind(live.issuer_generation)
        .bind(request.export_id)
        .bind(digest.as_slice())
        .bind(&member.sha256)
        .bind(member.object_version)
        .execute(db)
        .await?;
    Ok(())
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
    sqlx::query_as(include_str!("portable_read_member.sql"))
        .bind(request.export_id).bind(project).bind(issuer).bind(live.issuer_generation)
            .bind(live.grant_generation).bind(live.incarnation).bind(&live.principal).bind(digest.as_slice())
            .bind(request.part_id).fetch_optional(&mut *db).await?.ok_or(Error::Missing)
}
