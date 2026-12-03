use super::LiveIssuer;
use checklist_domain::identity::{Audience, Digest, KeyPurpose, PublicKey};
use checklist_store_core::Error;
use sqlx::PgConnection;

pub async fn insert_issuer(
    db: &mut PgConnection,
    id: &str,
    principal: &str,
    audience: Audience,
    key: Option<PublicKey>,
) -> Result<(), Error> {
    let affected =
        sqlx::query!(
        "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,public_key,created_at)
         VALUES ($1,$2,$3,1,$4,clock_timestamp()) ON CONFLICT DO NOTHING",
        id, principal, audience.issuer_kind(), key.as_ref().map(|key| &key.as_bytes()[..]),
    )
        .execute(db)
        .await?
        .rows_affected();
    if affected != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(crate) async fn install_key(
    db: &mut PgConnection,
    owner: &OwnerState,
    id: &str,
    generation: i64,
    purpose: KeyPurpose,
    key: PublicKey,
) -> Result<(), Error> {
    let fingerprint = key.fingerprint();
    if PublicKey::from_sec1(&owner.recovery_public_key)?.fingerprint() == fingerprint {
        return Err(Error::Unauthorized);
    }
    check_key_purpose(db, fingerprint, Some(purpose.as_str())).await?;
    sqlx::query!(
        "INSERT INTO checklist.issuer_keys(issuer_id,generation,purpose,public_key,fingerprint)
         VALUES ($1,$2,$3,$4,$5)",
        id,
        generation,
        purpose.as_str(),
        &key.as_bytes()[..],
        &fingerprint.as_bytes()[..],
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn check_key_purpose(
    db: &mut PgConnection,
    fingerprint: Digest,
    matching_purpose: Option<&str>,
) -> Result<(), Error> {
    let conflicts = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT FROM checklist.issuer_keys
            WHERE fingerprint=$1 AND ($2::text IS NULL OR purpose<>$2)) AS "conflicts!""#,
        &fingerprint.as_bytes()[..],
        matching_purpose,
    )
    .fetch_one(db)
    .await?;
    if conflicts {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

pub async fn current_key(
    db: &mut PgConnection,
    id: &str,
    generation: i64,
    purpose: KeyPurpose,
) -> Result<PublicKey, Error> {
    let key = sqlx::query_scalar!(
        "SELECT public_key FROM checklist.issuer_keys WHERE issuer_id=$1 AND generation=$2
         AND purpose=$3 AND revoked_at IS NULL FOR SHARE",
        id,
        generation,
        purpose.as_str(),
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    PublicKey::from_sec1(&key).map_err(|_| Error::Conflict)
}

pub async fn live_issuer(
    db: &mut PgConnection,
    id: &str,
    exclusive: bool,
) -> Result<LiveIssuer, Error> {
    let row = if exclusive {
        sqlx::query_as!(
            LiveIssuer,
            r#"SELECT principal::text AS "principal!",generation::bigint AS "generation!",kind
               FROM checklist.issuer_bindings WHERE id=$1 AND revoked_at IS NULL FOR UPDATE"#,
            id,
        )
        .fetch_optional(db)
        .await?
    } else {
        sqlx::query_as!(
            LiveIssuer,
            r#"SELECT principal::text AS "principal!",generation::bigint AS "generation!",kind
               FROM checklist.issuer_bindings WHERE id=$1 AND revoked_at IS NULL FOR SHARE"#,
            id,
        )
        .fetch_optional(db)
        .await?
    };
    row.ok_or(Error::Unauthorized)
}

pub async fn revoke_keys_and_families(db: &mut PgConnection, id: &str) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.issuer_keys SET revoked_at=clock_timestamp()
         WHERE issuer_id=$1 AND revoked_at IS NULL",
        id,
    )
    .execute(&mut *db)
    .await?;
    revoke_families(db, id).await
}

pub async fn revoke_families(db: &mut PgConnection, id: &str) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp()
         WHERE issuer_id=$1 AND revoked_at IS NULL",
        id,
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) struct OwnerState {
    pub principal: String,
    pub initialized: bool,
    pub recovery_public_key: Vec<u8>,
}

pub(crate) async fn owner_state(db: &mut PgConnection) -> Result<OwnerState, Error> {
    sqlx::query_as!(
        OwnerState,
        r#"SELECT principal::text AS "principal!",initialized,recovery_public_key
           FROM checklist.identity_owner_state FOR UPDATE"#,
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}

/// Project grants belong to the approved owner principal. A new device copies
/// only still-current explicit project scope recorded for that principal.
pub async fn inherit_owner_grants(
    db: &mut PgConnection,
    device: &str,
    principal: &str,
) -> Result<(), Error> {
    sqlx::query!(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         SELECT DISTINCT ON (g.project_id) g.project_id,$1::text,1,g.capabilities
           FROM checklist.project_grants g JOIN checklist.issuer_bindings i ON i.id=g.issuer_id
          WHERE i.kind='owner_device' AND i.principal=$2 AND i.id<>$1 AND g.revoked_at IS NULL
          ORDER BY g.project_id,g.generation DESC,i.id
         ON CONFLICT DO NOTHING",
        device,
        principal,
    )
    .execute(db)
    .await?;
    Ok(())
}
