use super::{Approval, BrowserApproval, SIGNING, scope};
use crate::pairing::{check_key_purpose, insert_issuer, install_key, owner_state};
use checklist_domain::identity::{Audience, PublicKey};
use checklist_store_core::Error;
use sqlx::PgConnection;

pub(super) async fn approve_target(
    db: &mut PgConnection,
    request: &BrowserApproval,
) -> Result<(), Error> {
    let owner = owner_state(db).await?;
    if !owner.initialized
        || request.fingerprint == PublicKey::from_sec1(&owner.recovery_public_key)?.fingerprint()
    {
        return Err(Error::Unauthorized);
    }
    check_key_purpose(db, request.fingerprint, Some(SIGNING.as_str())).await?;
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT FROM checklist.issuer_bindings WHERE id=$1)",
    )
    .bind(&request.issuer_id)
    .fetch_one(&mut *db)
    .await?
    {
        return Err(Error::Conflict);
    }
    scope::check_projects(
        db,
        request
            .projects
            .iter()
            .map(|grant| grant.project_id.as_str()),
    )
    .await
}

pub(super) async fn activate_reader(
    db: &mut PgConnection,
    approval: &Approval,
    key: PublicKey,
) -> Result<(), Error> {
    let request = &approval.request;
    // Owner state (locked in approve_target) before the project creation lock,
    // as machine pairing orders them; project creation takes the same lock.
    approve_target(db, request).await?;
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(&mut *db)
        .await?;
    let consumed = sqlx::query(
        "UPDATE checklist.auth_enrollments SET used_at=clock_timestamp()
         WHERE id=$1 AND used_at IS NULL AND expires_at>clock_timestamp()",
    )
    .bind(approval.approval_id)
    .execute(&mut *db)
    .await?;
    if consumed.rows_affected() != 1 {
        return Err(Error::Unauthorized);
    }
    let id = &request.issuer_id;
    insert_issuer(db, id, id, Audience::Browser, None).await?;
    let owner = owner_state(db).await?;
    install_key(db, &owner, id, 1, SIGNING, key).await?;
    sqlx::query(
        "INSERT INTO checklist.identity_browser_readers (issuer_id,login,web_origin,approval_id)
         VALUES ($1,$2,$3,$4)",
    )
    .bind(id)
    .bind(&request.login)
    .bind(&request.web_origin)
    .bind(approval.approval_id)
    .execute(&mut *db)
    .await?;
    scope::grant_all_projects(db, id).await
}
