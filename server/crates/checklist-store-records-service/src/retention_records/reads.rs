use checklist_domain::{identity::Audience, retention_records::Method};
use checklist_store_core::{Error, Identity};
use checklist_store_identity::CredentialIdentity;
use checklist_store_retention::retention_records::{archive, passes};
use serde_json::{Value, json};
use sqlx::PgConnection;
pub struct ReadContext<'a> {
    pub identity: Identity,
    pub subject: &'a CredentialIdentity,
    pub cursor_key: &'a [u8; 32],
    pub project: &'a str,
    pub method: Method,
    pub args: &'a Value,
}
pub async fn read(
    db: &mut PgConnection,
    context: &ReadContext<'_>,
) -> Result<Value, checklist_store_retention::Fault> {
    let ReadContext {
        subject,
        project,
        method,
        args,
        ..
    } = *context;
    let auth = subject.audience;
    if auth == Audience::Agent && method != Method::CleanupReceipts {
        require_agent_rule_changes(db, project).await?;
    }
    match method {
        Method::CleanupGet => Ok(archive::job(
            db,
            project,
            args["cleanup_job_id"].as_str().ok_or(Error::InvalidInput)?,
        )
        .await?),
        Method::CleanupList => {
            archive::list(
                db,
                project,
                args["task_id"].as_str().ok_or(Error::InvalidInput)?,
            )
            .await
        }
        Method::CleanupReceipts => {
            let scope = json!({
                "incarnation":context.identity.incarnation,
                "authority_epoch":subject.epoch,"issuer":subject.id.as_str(),"principal":subject.principal.as_str(),
                "issuer_generation":subject.generation,
                "grant_generation":grant_generation(db,project,subject.id.as_str()).await?,
            });
            Ok(passes::read(
                db,
                passes::Page {
                    args,
                    project,
                    scope,
                    key: context.cursor_key,
                },
            )
            .await?)
        }
        _ => Err(Error::InvalidInput.into()),
    }
}

async fn require_agent_rule_changes(
    db: &mut PgConnection,
    project: &str,
) -> Result<(), checklist_store_retention::Fault> {
    let allowed: bool = sqlx::query_scalar(
        "SELECT agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1",
    )
    .bind(project)
    .fetch_one(db)
    .await?;
    if !allowed {
        return Err(Error::Unauthorized.into());
    }
    Ok(())
}

pub async fn grant_generation(
    db: &mut PgConnection,
    project: &str,
    issuer: &str,
) -> Result<i64, Error> {
    sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
    )
    .bind(project)
    .bind(issuer)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}
