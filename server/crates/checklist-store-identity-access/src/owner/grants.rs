use super::*;
use checklist_domain::identity::{capabilities_valid, identifier_valid};
use std::collections::BTreeSet;

const REPLACE_GRANTS: &str = "POST /v1/auth/issuers/{issuer_id}/grants";

impl IdentityService {
    pub async fn replace_machine_grants(
        &self,
        access: &str,
        signed: Mutation<'_>,
        issuer: &str,
        capabilities: BTreeSet<String>,
        all_projects: Option<bool>,
    ) -> Result<Receipt, AuthError> {
        if !identifier_valid(issuer) || !capabilities_valid(&capabilities) {
            return Err(Error::InvalidInput.into());
        }
        let capabilities = json!(capabilities);
        let mut args = json!({"issuer_id":issuer,"capabilities":capabilities});
        if let Some(value) = all_projects {
            args["all_projects"] = json!(value);
        }
        let target = issuer.to_owned();
        self.submit_owner_with_preparation(
            access,
            signed.owner_command(REPLACE_GRANTS, &args),
            Some(Preparation::MachineGrants(issuer)),
            move |db, owner| {
                Box::pin(replace(
                    db,
                    target.clone(),
                    capabilities.clone(),
                    owner.proof_id(),
                    all_projects,
                ))
            },
        )
        .await
    }
}

pub(super) async fn prepare_replacement(db: &mut PgConnection, issuer: &str) -> Result<(), Error> {
    // Admission holds its authority locks through the write. Order the
    // advisory lock and work fences ahead of both admission and replacement.
    checklist_store_identity::broker::lock_container_project_grants(db).await?;
    sqlx::query(
        "SELECT f.project_id FROM checklist.project_work_fences f
         JOIN checklist.project_grants g ON g.project_id=f.project_id
         WHERE g.issuer_id=$1 AND g.revoked_at IS NULL ORDER BY f.project_id FOR UPDATE OF f",
    )
    .bind(issuer)
    .execute(db)
    .await?;
    Ok(())
}

async fn replace(
    db: &mut PgConnection,
    issuer: String,
    capabilities: Value,
    proof: Uuid,
    all_projects: Option<bool>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let machine = live_issuer(db, &issuer, false).await?;
    if machine.kind != Audience::Machine.issuer_kind() {
        return Err(Error::Unauthorized);
    }
    // Token verification reads the broker rows before the machine's live scopes.
    sqlx::query(
        "SELECT b.session_id FROM checklist.identity_broker_sessions b
         JOIN checklist.sessions s ON s.id=b.session_id
         WHERE s.machine_id=$1 AND s.state='active' AND s.ended_at IS NULL
         ORDER BY b.session_id FOR UPDATE OF b",
    )
    .bind(&issuer)
    .execute(&mut *db)
    .await?;
    let mut result: Value = sqlx::query_scalar(include_str!("grants/replace.sql"))
        .bind(&issuer)
        .bind(capabilities)
        .bind(machine.generation)
        .bind(proof)
        .bind(all_projects)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(enabled) = all_projects {
        apply_project_scope(db, &issuer, enabled).await?;
        result["all_projects"] = json!(enabled);
    }
    Ok(success(result))
}

async fn apply_project_scope(
    db: &mut PgConnection,
    issuer: &str,
    enabled: bool,
) -> Result<(), Error> {
    if enabled {
        sqlx::query("SELECT checklist.add_all_project_machine_grants($1,NULL,true)")
            .bind(issuer)
            .execute(&mut *db)
            .await?;
        sqlx::query("SELECT checklist.add_container_session_projects($1,NULL,NULL,true)")
            .bind(issuer)
            .execute(db)
            .await?;
    } else {
        sqlx::query("SELECT checklist.revoke_all_project_grants($1)")
            .bind(issuer)
            .execute(db)
            .await?;
    }
    Ok(())
}
