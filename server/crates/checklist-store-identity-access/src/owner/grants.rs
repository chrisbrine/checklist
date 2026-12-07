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
    ) -> Result<Receipt, AuthError> {
        if !identifier_valid(issuer) || !capabilities_valid(&capabilities) {
            return Err(Error::InvalidInput.into());
        }
        let capabilities = json!(capabilities);
        let args = json!({"issuer_id":issuer,"capabilities":capabilities});
        let issuer = issuer.to_owned();
        self.submit_owner(
            access,
            signed.owner_command(REPLACE_GRANTS, &args),
            move |db, owner| {
                Box::pin(replace(
                    db,
                    issuer.clone(),
                    capabilities.clone(),
                    owner.proof_id(),
                ))
            },
        )
        .await
    }
}

async fn replace(
    db: &mut PgConnection,
    issuer: String,
    capabilities: Value,
    proof: Uuid,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    // Enroll and work commands take the project fence before touching bindings.
    sqlx::query(
        "SELECT f.project_id FROM checklist.project_work_fences f
         JOIN checklist.project_grants g ON g.project_id=f.project_id
         WHERE g.issuer_id=$1 AND g.revoked_at IS NULL ORDER BY f.project_id FOR UPDATE OF f",
    )
    .bind(&issuer)
    .execute(&mut *db)
    .await?;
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
    let result: Value = sqlx::query_scalar(include_str!("grants/replace.sql"))
        .bind(issuer)
        .bind(capabilities)
        .bind(machine.generation)
        .bind(proof)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(success(result))
}
