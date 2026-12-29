use checklist_store_media_authoring::Admission;

pub fn binding(
    caller: checklist_store_admission::Caller<'_>,
    scope: checklist_store_admission::Scope<'_>,
    proof: Option<uuid::Uuid>,
    incarnation: uuid::Uuid,
    key_version: i32,
    key: &ring::hmac::Key,
) -> Result<Admission, checklist_store_core::Error> {
    use checklist_domain::identity::Audience;
    use checklist_store_admission::{Caller, IssuerKind};
    use serde_json::json;

    let Caller::Issuer {
        principal,
        id,
        kind,
        generation,
        authority_epoch,
    } = caller
    else {
        return Err(checklist_store_core::Error::Unauthorized);
    };
    let audience = match kind {
        IssuerKind::OwnerDevice | IssuerKind::BrowserReader => Audience::Owner,
        IssuerKind::AgentSession => Audience::Agent,
        _ => return Err(checklist_store_core::Error::Unauthorized),
    };
    Ok(Admission {
        binding: json!({"incarnation":incarnation,"epoch":authority_epoch,"audience":audience,
            "issuer":id,"principal":principal,"generation":generation,"key_version":key_version,
            "project":scope.project(),"grant":scope.grant_generation()}),
        principal: principal.into(),
        issuer: id.into(),
        owner: audience == Audience::Owner,
        proof,
        key: key.clone(),
    })
}

pub async fn scope<'a>(
    db: &mut sqlx::PgConnection,
    caller: checklist_store_admission::Caller<'_>,
    project: &'a str,
) -> Result<checklist_store_admission::Scope<'a>, checklist_store_core::Error> {
    let checklist_store_admission::Caller::Issuer { id, .. } = caller else {
        return Err(checklist_store_core::Error::Unauthorized);
    };
    let current_epoch: i64 = sqlx::query_scalar(
        "SELECT authority_epoch::bigint FROM checklist.installation WHERE singleton",
    )
    .fetch_one(&mut *db)
    .await?;
    checklist_store_admission::check_caller(
        db,
        current_epoch,
        caller,
        checklist_store_admission::Scope::Installation,
    )
    .await?;
    let grant_generation: i64 = if matches!(
        caller,
        checklist_store_admission::Caller::Issuer {
            kind: checklist_store_admission::IssuerKind::BrowserReader,
            ..
        }
    ) {
        sqlx::query_scalar("SELECT 1::bigint FROM checklist.projects WHERE id=$1 FOR SHARE")
            .bind(project)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(checklist_store_core::Error::Unauthorized)?
    } else {
        sqlx::query_scalar(
            "SELECT generation::bigint FROM checklist.project_grants WHERE issuer_id=$1 AND project_id=$2 AND revoked_at IS NULL FOR SHARE",
        ).bind(id).bind(project).fetch_optional(&mut *db).await?.ok_or(checklist_store_core::Error::Unauthorized)?
    };
    Ok(checklist_store_admission::Scope::Project {
        id: project,
        grant_generation,
    })
}

mod access;
pub use access::AuthoringAccess;
