use super::*;

impl ProjectTransfer {
    pub(super) async fn owner_submit<'a>(
        &'a self,
        access: &'a str,
        project: &'a str,
        method: Method,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> Result<Receipt, AuthError> {
        let command = OwnerCommand {
            method: method.name(),
            project: Some(project),
            command_id: mutation.command_id,
            admission: mutation.admission,
            signature: mutation.signature,
            args,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: false,
        };
        let project = project.to_owned();
        let args = args.clone();
        self.identity
            .submit_owner(access, command, move |db, proof| {
                let project = project.clone();
                let args = args.clone();
                Box::pin(
                    async move { admit(db, &project, method, &args, Some(proof.proof_id())).await },
                )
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
                let row = state::project(db, project).await?;
                if row["agent_rule_changes"] != "allowed" {
                    return Err(Error::Unauthorized);
                }
                history::receipt(db, project, id).await
            })
            .await?)
    }
}
