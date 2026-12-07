use super::Selection;
use checklist_object_operations::{
    backend::{Locator, ReadRange, SignedTransfer, Transfer},
    reads::LOCK_PROJECT_ICON_REFERENCE,
    versions::{Error, GRANT_SECONDS, Grant, HOLD_SECONDS, Issuer, Objects, removing},
};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn mint(
    objects: &Objects,
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    icon: &Selection,
) -> Result<(u64, (SignedTransfer, String)), Error> {
    if icon.object_version <= 0 {
        return Err(Error::InvalidInput);
    }
    let authority = issuer.lock(db, project).await?;
    // Hold insertion takes this fence in a trigger. Acquire it before any
    // object or reference lock, in the same order as object retention.
    sqlx::query("SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE")
        .execute(&mut *db)
        .await?;
    let (locator, size) = lock_icon(db, project, icon).await?;
    let hold = Uuid::new_v4().to_string();
    let latest = sqlx::query_scalar(
        "INSERT INTO checklist.storage_holds
         (id,project_id,object_id,revision,owner_reference_id,kind,state,expires_at,details)
         VALUES ($1,$2,$3,1,$4,'project_icon_reader','active',
                 clock_timestamp()+make_interval(secs=>$5),$6)
         RETURNING expires_at - make_interval(secs=>$7)",
    )
    .bind(&hold)
    .bind(project)
    .bind(icon.object_id)
    .bind(&authority.principal)
    .bind(HOLD_SECONDS as f64)
    .bind(json!({"object_version":icon.object_version,"sha256":icon.sha256}))
    .bind((HOLD_SECONDS - GRANT_SECONDS) as f64)
    .fetch_one(&mut *db)
    .await?;
    let range = (!issuer.owner)
        .then(|| ReadRange::new(0, size - 1))
        .transpose()?;
    let signed = objects
        .sign(
            db,
            Grant {
                issuer,
                authority: &authority,
                object: icon.object_id,
                hold: Some(&hold),
                upload: None,
                locator,
                transfer: Transfer::Get { range },
                bytes: size,
                latest,
            },
        )
        .await?
        .ok_or(Error::Unavailable)?;
    Ok((size, signed))
}

async fn lock_icon(
    db: &mut PgConnection,
    project: &str,
    icon: &Selection,
) -> Result<(Locator, u64), Error> {
    let (bucket, key, size): (String, String, i64) = sqlx::query_as(
        "SELECT bucket,object_key,size::bigint FROM checklist.objects
         WHERE id=$1 AND project_id=$2 AND object_version=$3 AND sha256=$4
           AND ticket_id IS NULL AND kind='project_icon' AND state='available'
           AND bucket_role='managed' AND provider_version IS NULL AND size>0 FOR SHARE",
    )
    .bind(icon.object_id)
    .bind(project)
    .bind(icon.object_version)
    .bind(icon.sha256.as_bytes())
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Missing)?;
    if removing(db, icon.object_id).await? {
        return Err(Error::Missing);
    }
    sqlx::query_scalar::<_, i32>(LOCK_PROJECT_ICON_REFERENCE)
        .bind(project)
        .bind(icon.object_id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Missing)?;
    Ok((Locator::new(&bucket, &key)?, size as u64))
}
