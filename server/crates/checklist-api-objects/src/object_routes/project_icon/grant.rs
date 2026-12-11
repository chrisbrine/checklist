use super::Selection;
use checklist_object_operations::{
    backend::{ReadRange, SignedTransfer, Transfer},
    reads::browser::{IconSelection, icon as lock_icon},
    versions::{Error, GRANT_SECONDS, Grant, HOLD_SECONDS, Issuer, Objects},
};
use serde_json::json;
use sqlx::{PgConnection, types::time::OffsetDateTime};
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
    let observed = lock_icon(
        db,
        project,
        IconSelection {
            id: icon.object_id,
            version: icon.object_version,
            sha256: icon.sha256.as_bytes(),
        },
    )
    .await?;
    let size = observed.size;
    let hold = Uuid::new_v4().to_string();
    let latest = reserve(db, (project, &hold, &authority.principal), icon).await?;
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
                locator: observed.locator,
                transfer: Transfer::Get { range },
                bytes: size,
                latest,
            },
        )
        .await?
        .ok_or(Error::Unavailable)?;
    Ok((size, signed))
}

async fn reserve(
    db: &mut PgConnection,
    (project, hold, principal): (&str, &str, &str),
    icon: &Selection,
) -> Result<OffsetDateTime, Error> {
    sqlx::query_scalar(
        "INSERT INTO checklist.storage_holds
         (id,project_id,object_id,revision,owner_reference_id,kind,state,expires_at,details)
         VALUES ($1,$2,$3,1,$4,'project_icon_reader','active',
                 clock_timestamp()+make_interval(secs=>$5),$6)
         RETURNING expires_at - make_interval(secs=>$7)",
    )
    .bind(hold)
    .bind(project)
    .bind(icon.object_id)
    .bind(principal)
    .bind(HOLD_SECONDS as f64)
    .bind(json!({"object_version":icon.object_version,"sha256":icon.sha256}))
    .bind((HOLD_SECONDS - GRANT_SECONDS) as f64)
    .fetch_one(db)
    .await
    .map_err(Error::from)
}
