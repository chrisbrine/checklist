use super::*;
use checklist_container_folder::ContainerFolder;

impl IdentityService {
    pub async fn revoke_container_workspace(
        &self,
        access: &str,
        signed: Mutation<'_>,
        project: &str,
        root: &str,
    ) -> Result<Receipt, AuthError> {
        if !ContainerFolder::valid_ref(root) {
            return Err(Error::InvalidInput.into());
        }
        let args = json!({"project_id":project,"root_ref":root});
        let mut command =
            signed.owner_command("POST /v1/auth/container-workspaces/{id}/revoke", &args);
        command.project = Some(project);
        let (project, root) = (project.to_owned(), root.to_owned());
        self.submit_owner_with_preparation(
            access,
            command,
            Some(Preparation::ContainerProjectGrants),
            move |db, _| apply_revocation(db, project.clone(), root.clone()),
        )
        .await
    }
}

fn apply_revocation(db: &mut PgConnection, project: String, root: String) -> CommandFuture<'_> {
    Box::pin(async move { revoke(db, &project, &root).await })
}

async fn revoke(
    db: &mut PgConnection,
    project: &str,
    root: &str,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let count = checklist_store_container_folder::revoke(db, project, root).await?;
    if count == 0 {
        return Err(Error::NotFound);
    }
    Ok(success(
        json!({"project_id":project,"root_ref":root,"revoked_grants":count}),
    ))
}
