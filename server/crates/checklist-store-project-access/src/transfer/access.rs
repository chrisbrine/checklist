use super::*;
use checklist_store_admission::{CommandOutcome, RemovalScope, TransactionWork};
use sqlx::PgConnection;
use uuid::Uuid;

impl ProjectTransfer {
    pub(super) async fn owner_submit<'a>(
        &'a self,
        access: &'a str,
        project: &'a str,
        method: Method,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> Result<Receipt, AuthError> {
        let mut command = mutation.owner_command(method.name(), args);
        command.project = Some(project);
        command.removal_scope = RemovalScope::Project;
        let (project, args) = (project.to_owned(), args.clone());
        self.identity
            .submit_owner(access, command, move |db, proof| {
                Box::pin(admit_owner(
                    db,
                    project.clone(),
                    method,
                    args.clone(),
                    proof.proof_id(),
                ))
            })
            .await
    }
    pub(super) async fn agent_receipt(
        &self,
        access: &str,
        project: &str,
        id: &str,
    ) -> Result<Value, AuthError> {
        Ok(self
            .identity
            .with_agent_authority(access, project, action(Method::Receipt), async |db| {
                read_agent_receipt(db, project, id).await
            })
            .await?)
    }
}

async fn admit_owner(
    db: &mut PgConnection,
    project: String,
    method: Method,
    args: Value,
    proof: Uuid,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    admit(db, &project, method, &args, Some(proof)).await
}

async fn read_agent_receipt(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<Value, Error> {
    if state::project(db, project).await?["agent_rule_changes"] != "allowed" {
        return Err(Error::Unauthorized);
    }
    history::receipt(db, project, id).await
}
