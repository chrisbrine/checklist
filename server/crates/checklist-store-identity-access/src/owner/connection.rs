use super::*;
use checklist_store_identity_service::assembly::workflow::CONNECTION_ACCESS;

impl IdentityService {
    pub async fn connection_access(
        &self,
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
        self.submit_owner_with_preparation(
            access,
            command,
            Some(Preparation::Workflow(&preparation)),
            move |db, owner| apply_connection(db, owner, terminal.clone()),
        )
        .await
    }
}

fn apply_connection(
    db: &mut PgConnection,
    owner: VerifiedOwner,
    preparation: Arc<WorkflowPreparation>,
) -> CommandFuture<'_> {
    Box::pin(async move { preparation.apply_connection(db, owner).await })
}
