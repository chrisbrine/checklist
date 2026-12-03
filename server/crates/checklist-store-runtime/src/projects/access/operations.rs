use super::*;

impl IdentityService {
    pub async fn project_operation(&self, access: &str, id: Uuid) -> Result<Receipt, AuthError> {
        let audience = request_audience(access)?;
        let subject = self.authenticate(access, audience).await?;
        let (mut tx, _) = self.store.begin(Lane::Read).await?;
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
                    audience,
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
            .map_err(|error| {
                if audience == Audience::Owner {
                    Error::receipt_unavailable(&command_id, error.into()).into()
                } else {
                    error
                }
            })
    }
    async fn project_operation_state(
        &self,
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        request: OperationRequest<'_>,
    ) -> Result<crate::admission::Operation, Error> {
        let OperationRequest {
            access,
            audience,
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
        let authority = if audience == Audience::Owner {
            super::super::Authority::Owner {
                attempt: None,
                receipt: Some(command_id.parse()?),
            }
        } else {
            super::super::Authority::Agent(Some(action(method, Permission::Write)))
        };
        let policy = super::super::Policy {
            service: self,
            access,
            authority,
            preparation: None,
        };
        self.store
            .operation_get(subject.caller(), scope, id, &policy)
            .await
    }
}
#[derive(sqlx::FromRow)]
pub(super) struct OperationBinding {
    pub(super) project: String,
    pub(super) principal: String,
    pub(super) command_id: String,
    pub(super) method: String,
    pub(super) grant_generation: i64,
    pub(super) issuer: String,
    pub(super) kind: String,
    pub(super) generation: i64,
    pub(super) epoch: i64,
}

pub(super) struct OperationWorkerPolicy<'a> {
    pub(super) subject: &'a Subject,
    pub(super) method: &'static str,
    pub(super) action: AgentAction,
}

impl Authorize for OperationWorkerPolicy<'_> {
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
    audience: Audience,
    subject: &'a Subject,
    project: &'a str,
    command_id: &'a str,
    method: &'static str,
    id: Uuid,
}
