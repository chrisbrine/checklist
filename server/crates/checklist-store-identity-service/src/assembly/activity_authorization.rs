use super::{
    AgentAction, ReadContext,
    authorization::{grants, select_role_grants},
    live_actions::{live_agent_actions_all, locked_project_actions},
    messages::role_grants,
};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_activity_service::activity::{ActivityRequest, ActivitySubject, Coverage};
use checklist_store_core::Error;
use checklist_store_identity::CredentialIdentity;
use checklist_store_projects::ReadError;
use sqlx::PgConnection;
use uuid::Uuid;

impl ReadContext<'_> {
    pub async fn authorize_activity(
        &self,
        db: &mut PgConnection,
        access: &str,
        audience: Audience,
        request: ActivityRequest<'_>,
    ) -> Result<Coverage, Error> {
        let epoch =
            sqlx::query_scalar("SELECT authority_epoch::bigint FROM checklist.installation")
                .fetch_one(&mut *db)
                .await?;
        let subject = self
            .credentials
            .check_access(db, access, audience, epoch)
            .await?;
        let action = AgentAction {
            method: request.method,
            capability: if request.method == "events" {
                "project_list"
            } else {
                request.method
            },
            role: "worker",
            permission: Permission::Read,
        };
        let permitted = if request.method == "changes_list" {
            role_grants(
                db,
                &subject,
                request.project,
                action,
                &["worker", "reviewer", "orchestrator"],
            )
            .await?
        } else if matches!(request.method, "history_list" | "work_health_get") {
            role_grants(
                db,
                &subject,
                request.project,
                action,
                &["worker", "reviewer"],
            )
            .await?
        } else if audience == Audience::Owner {
            grants(db, &subject, request.project, Some(action)).await?
        } else {
            agent_activity_grants(db, &subject, &request, action).await?
        };
        let designation = activity_designation(db, &subject, audience, &permitted).await?;
        let subject = ActivitySubject {
            audience: subject.audience,
            id: subject.id,
            principal: subject.principal,
            generation: subject.generation,
            epoch: subject.epoch,
        };
        Coverage::new(subject, permitted, designation)
    }
}

async fn agent_activity_grants(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    request: &ActivityRequest<'_>,
    action: AgentAction,
) -> Result<Vec<(String, i64)>, Error> {
    let rows = match request.project {
        Some(project) => locked_project_actions(db, &subject.id, project)
            .await?
            .into_iter()
            .collect(),
        None => live_agent_actions_all(db, &subject.id).await?,
    };
    let (permitted, _) = select_role_grants(&rows, action, &["worker"]);
    if request.project.is_some() {
        return (!permitted.is_empty())
            .then_some(permitted)
            .ok_or(Error::Unauthorized);
    }
    if request.method != "events" || !permitted.is_empty() {
        return Ok(permitted);
    }
    ["reviewer", "orchestrator"]
        .into_iter()
        .map(|role| select_role_grants(&rows, action, &[role]).0)
        .find(|rows| !rows.is_empty())
        .ok_or(Error::Unauthorized)
}

async fn activity_designation(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    audience: Audience,
    permitted: &[(String, i64)],
) -> Result<Option<(Uuid, i64, i64)>, Error> {
    if audience != Audience::Agent {
        return Ok(None);
    }
    let Some(current) =
        checklist_store_communication_service::communication::current_designation(db, subject)
            .await
            .map_err(read_error)?
    else {
        return Ok(None);
    };
    Ok(permitted
        .iter()
        .find(|(id, _)| id == &current.home_project)
        .map(|(_, generation)| (current.id, current.generation, *generation)))
}

fn read_error(error: ReadError) -> Error {
    match error {
        ReadError::Auth(error) => error.into(),
        ReadError::Rule(_, _) => Error::Conflict,
    }
}
