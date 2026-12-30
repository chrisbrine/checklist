use super::*;
use checklist_store_admission::{Access, Authorize, Caller};
use checklist_store_identity_access::owner::check_agent_project;

fn wrap_receipt_error(audience: Audience, command_id: &str, error: AuthError) -> AuthError {
    if audience == Audience::Owner {
        Error::receipt_unavailable(command_id, error.into()).into()
    } else {
        error
    }
}

impl ProjectAccess<'_> {
    pub async fn project_operation(&self, access: &str, id: Uuid) -> Result<Receipt, AuthError> {
        let audience = request_audience(access)?;
        let (mut tx, subject) = self.identity.scoped_snapshot(access, audience).await?;
        let (project, command_id, method): (String, String, String) = sqlx::query_as(
            "SELECT project_id::text,command_id::text,method FROM checklist.operations
             WHERE id=$1 AND principal=$2 AND project_id IS NOT NULL",
        )
        .bind(id)
        .bind(subject.principal())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
        let method = projects::operation_method(&method).ok_or(Error::NotFound)?;
        let result = self
            .project_operation_state(
                tx,
                OperationRequest {
                    access,
                    subject: &subject,
                    project: &project,
                    command_id: &command_id,
                    method,
                    id,
                },
            )
            .await;
        let operation = match result {
            Err(error) if audience == Audience::Owner => {
                return Err(self
                    .identity
                    .owner_recovery_error(
                        access,
                        command_id.parse()?,
                        Some(&project),
                        None,
                        error.into(),
                    )
                    .await);
            }
            result => result?,
        };
        let receipt = Receipt {
            command_id: command_id.clone(),
            outcome: ReceiptOutcome::Operation(operation),
        };
        self.inline_project_receipt(access, audience, Some(&project), receipt)
            .await
            .map_err(|error| wrap_receipt_error(audience, &command_id, error))
    }
    async fn project_operation_state(
        &self,
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        request: OperationRequest<'_>,
    ) -> Result<Operation, Error> {
        let OperationRequest {
            access,
            subject,
            project,
            command_id,
            method,
            id,
        } = request;

        let scope = Scope::Project {
            id: project,
            grant_generation: project_generation(&mut tx, subject, project).await?,
        };
        tx.commit().await?;
        self.identity
            .operation_receipt(
                access,
                subject,
                scope,
                id,
                (command_id, action(method, Permission::Write)),
            )
            .await
    }
}
#[derive(sqlx::FromRow)]
pub struct OperationBinding {
    pub project: String,
    pub principal: String,
    pub command_id: String,
    pub method: String,
    pub grant_generation: i64,
    pub issuer: String,
    pub kind: String,
    pub generation: i64,
    pub epoch: i64,
}

pub struct OperationWorkerPolicy<'a> {
    pub subject: &'a Subject,
    pub project: &'a str,
    pub method: &'static str,
    pub action: AgentAction,
}

impl Authorize for OperationWorkerPolicy<'_> {
    fn prepares_new(&self) -> bool {
        projects::guards_project_settings(self.method)
    }

    async fn prepare_new(&self, db: &mut sqlx::PgConnection) -> Result<(), Error> {
        checklist_store_core::lock_project_work(db, self.project).await
    }

    async fn authorize(
        &self,
        db: &mut sqlx::PgConnection,
        _: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        if access
            != (Access::RunOperation {
                method: self.method,
            })
        {
            return Err(Error::Unauthorized);
        }
        if self.subject.audience() == Audience::Agent {
            check_agent_project(db, self.subject, scope, self.action).await?;
        }
        Ok(())
    }
}

struct OperationRequest<'a> {
    access: &'a str,
    subject: &'a Subject,
    project: &'a str,
    command_id: &'a str,
    method: &'static str,
    id: Uuid,
}

pub async fn operation_binding(primary: &Primary, id: Uuid) -> Result<OperationBinding, Error> {
    let (mut tx, _) = primary.begin(Lane::Read).await?;
    let queued: OperationBinding = sqlx::query_as(
        "SELECT o.project_id::text AS project, o.principal::text, o.command_id::text,
                    o.method, o.grant_generation::bigint,
                    r.details->'identity'->>'issuer' AS issuer,
                    r.details->'identity'->>'kind' AS kind,
                    (r.details->'identity'->>'generation')::bigint AS generation,
                    (r.details->'identity'->>'authority_epoch')::bigint AS epoch
             FROM checklist.operations o JOIN checklist.internal_receipts r
               ON r.subject_id=o.id::text AND r.id='operation-authority:'||o.id::text
                AND r.family='operation_authority' AND r.project_id=o.project_id
             WHERE o.id=$1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::NotFound)?;
    tx.commit().await?;

    Ok(queued)
}
