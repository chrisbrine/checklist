use crate::assembly::workflow::{CONNECTION_ACCESS, Preparation as WorkflowPreparation};
use checklist_store_admission::{Receipt, RemovalScope};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity_access::{
    CommandFuture, IdentityService, Mutation, VerifiedOwner, owner::Preparation,
};
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::Arc;

pub(crate) async fn connection_access(
    service: &IdentityService,
    access: &str,
    method: &str,
    project: &str,
    args: &Value,
    signed: Mutation<'_>,
) -> Result<Receipt, AuthError> {
    let method = CONNECTION_ACCESS
        .iter()
        .copied()
        .find(|name| *name == method)
        .ok_or(Error::NotFound)?;
    let mut command = signed.owner_command(method, args);
    command.project = Some(project);
    command.removal_scope = RemovalScope::Project;
    let preparation = Arc::new(WorkflowPreparation::for_method(method, project, args));
    let terminal = preparation.clone();
    service
        .submit_owner_with_preparation(
            access,
            command,
            Some(Preparation::Workflow(preparation.as_ref())),
            move |db, owner| apply_connection(db, owner, terminal.clone()),
        )
        .await
}

fn apply_connection(
    db: &mut PgConnection,
    owner: VerifiedOwner,
    preparation: Arc<WorkflowPreparation>,
) -> CommandFuture<'_> {
    Box::pin(async move { preparation.apply_connection(db, owner).await })
}
