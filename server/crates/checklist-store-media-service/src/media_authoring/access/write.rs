use super::*;
use checklist_store_identity_access::AgentCommand;

impl AuthoringAccess<'_> {
    pub fn write_media<'a>(
        &'a self, access: &'a str, method: Method, project: &'a str, args: &'a Value, mutation: Mutation<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Receipt, Fault>> + Send + 'a>> {
        Box::pin(self.write_media_inner(access, method, project, args, mutation))
    }
    async fn write_media_inner(
        &self,
        access: &str,
        method: Method,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, Fault> {
        if method.read() {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        let audience = audience(access, method)?;
        let request = MediaRequest {
            access,
            method,
            project,
            args,
        };
        let subject = self.identity.authenticate(access, audience).await?;
        let (mut db, _) = self.primary.begin(Lane::Read).await?;
        let grant = project_generation(&mut db, &subject, project).await?;
        db.commit().await?;
        let auth = self.media_binding(&subject, project, grant);
        let command_id = mutation
            .command_id
            .parse::<checklist_store_admission::CommandId>()?
            .to_string();
        let input = Input {
            method,
            project: project.to_owned(),
            args: args.clone(),
            auth,
            command_id,
        };
        let mut receipt = self
            .admit_media_write(&request, audience, mutation, input)
            .await?;
        self.hydrate_media_receipt(&request, audience, &mut receipt)
            .await?;
        Ok(receipt)
    }
    async fn admit_media_write(
        &self,
        request: &MediaRequest<'_>,
        audience: Audience,
        mutation: Mutation<'_>,
        input: Input,
    ) -> Result<Receipt, Fault> {
        let MediaRequest {
            access,
            method,
            project,
            args,
        } = *request;
        if audience == Audience::Owner {
            return self.admit_owner_media_write(request, mutation, input).await;
        }
        if mutation.signature.is_some() {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        Ok(self
            .identity
            .submit_agent(
                access,
                AgentCommand {
                    project,
                    action: action(method, Permission::Write),
                    mutation,
                    args,
                },
                async move |db| super::operations::submit(db, input.clone()).await,
            )
            .await?)
    }
    async fn hydrate_media_receipt(
        &self,
        request: &MediaRequest<'_>,
        audience: Audience,
        receipt: &mut Receipt,
    ) -> Result<(), Fault> {
        // The current grant and the same receipt's scoped payload must remain readable.
        let body = match &mut receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(body))
            | ReceiptOutcome::Operation(Operation {
                state: OperationState::Succeeded(body),
                ..
            }) => body,
            _ => return Ok(()),
        };
        let ReceiptBody::Payload(payload) = *body else {
            return Ok(());
        };
        let (mut db, installation) = self.primary.begin(Lane::Snapshot).await?;
        let (subject, _) = self
            .authorize_media_scope(
                &mut db,
                request,
                audience,
                installation.authority_epoch,
                Permission::Write,
            )
            .await?;
        let expected: Option<uuid::Uuid> = sqlx::query_scalar(
            "SELECT payload_id FROM checklist.commands WHERE principal=$1 AND project_id=$2
             AND method=$3 AND command_id=$4 AND state='succeeded'",
        )
        .bind(subject.principal())
        .bind(request.project)
        .bind(request.method.name())
        .bind(&receipt.command_id)
        .fetch_optional(&mut *db)
        .await?
        .flatten();
        if expected != Some(payload) {
            return Err(Error::ResultExpired.into());
        }
        let data = checklist_store_admission::read_receipt_payload(&mut db, payload).await?;
        db.commit().await?;
        *body = ReceiptBody::Inline(data);
        Ok(())
    }

    async fn admit_owner_media_write(
        &self,
        request: &MediaRequest<'_>,
        mutation: Mutation<'_>,
        input: Input,
    ) -> Result<Receipt, Fault> {
        let MediaRequest {
            access,
            method,
            project,
            args,
        } = *request;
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
        Ok(self
            .identity
            .submit_owner(access, command, move |db, proof| {
                let mut input = input.clone();
                input.auth.proof = Some(proof.proof_id());
                Box::pin(super::operations::submit(db, input))
            })
            .await?)
    }
}
