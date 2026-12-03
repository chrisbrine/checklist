use super::*;

impl IdentityService {
    pub async fn read_project_resource(
        &self,
        access: &str,
        read: Read<'_>,
        args: &Value,
    ) -> Result<ResourceView, ReadError> {
        let audience = request_audience(access)?;
        let (mut tx, installation) = self.store.begin(Lane::Snapshot).await?;
        let subject = self
            .check_access(&mut tx, access, audience, installation.authority_epoch)
            .await?;
        let owner = audience == Audience::Owner;
        if !owner && args.get("view").is_some() {
            return Err(Error::Unauthorized.into());
        }

        let grants = self
            .project_read_grants(&mut tx, &subject, read, owner)
            .await?;
        // Derive a separate key from the installation's identity verifier key.
        // This binds all replicas sharing that configured key and store.
        let signed = self.credentials.project_cursor_key();
        let read_state = ReadState {
            owner,
            grants: &grants,
            binding: json!([
                self.store.identity().incarnation,
                installation.authority_epoch,
                audience,
                subject.issuer_id(),
                subject.generation(),
                self.key_version,
                grants
            ]),
            key: signed.as_ref(),
        };
        if let Read::Triages(project) = read {
            let view = self
                .project_triage_view(&mut tx, project, args, &read_state)
                .await?;
            tx.commit().await?;
            return Ok(view);
        }
        let (result, content) = match read {
            Read::Ticket(project, task) => {
                let mut data = self.store.cached_ticket(&mut tx, project, task).await?;
                projects::project_ticket(&mut tx, project, &mut data, owner, self.t3_origin())
                    .await?;
                (data, None)
            }
            Read::Tickets(project) => {
                let (page, content) =
                    crate::tickets::page(&mut tx, project, args, &read_state).await?;
                (page, Some(content))
            }
            _ => (
                projects::read(&mut tx, read, args, &read_state).await?,
                None,
            ),
        };
        let etag = project_read_etag(read, args, &read_state, &result, content.as_deref())?;
        tx.commit().await?;
        Ok(ResourceView { data: result, etag })
    }

    pub(super) async fn inline_project_receipt(
        &self,
        access: &str,
        audience: Audience,
        project: Option<&str>,
        mut receipt: Receipt,
    ) -> Result<Receipt, AuthError> {
        let body = match &mut receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(body))
            | ReceiptOutcome::Operation(crate::admission::Operation {
                state: OperationState::Succeeded(body),
                ..
            }) => body,
            _ => return Ok(receipt),
        };
        let ReceiptBody::Payload(payload) = *body else {
            return Ok(receipt);
        };
        let (mut tx, installation) = self.store.begin(Lane::Snapshot).await?;
        let subject = self
            .check_access(&mut tx, access, audience, installation.authority_epoch)
            .await?;
        if let Some(project) = project {
            project_generation(&mut tx, &subject, project).await?;
        }
        let authorized: Option<uuid::Uuid> = sqlx::query_scalar("SELECT payload_id FROM checklist.commands
            WHERE principal=$1 AND project_id IS NOT DISTINCT FROM $2 AND command_id=$3 AND state='succeeded'")
            .bind(subject.principal()).bind(project).bind(&receipt.command_id).fetch_optional(&mut *tx).await?.flatten();
        if authorized != Some(payload) {
            return Err(Error::ResultExpired.into());
        }
        *body = ReceiptBody::Inline(projects::read_receipt_payload(&mut tx, payload).await?);
        tx.commit().await?;
        Ok(receipt)
    }
    async fn project_read_grants(
        &self,
        db: &mut sqlx::PgConnection,
        subject: &Subject,
        read: Read<'_>,
        owner: bool,
    ) -> Result<Vec<(String, i64)>, ReadError> {
        let mut grants = Vec::new();
        if let Some(project) = read.project() {
            let generation = project_generation(db, subject, project).await?;
            if !owner {
                check_agent_project(
                    db,
                    subject,
                    Scope::Project {
                        id: project,
                        grant_generation: generation,
                    },
                    action(read.method(), Permission::Read),
                )
                .await?;
            }
            grants.push((project.to_owned(), generation));
        } else {
            grants = crate::identity::assembly::grants(
                db,
                subject,
                None,
                Some(action(read.method(), Permission::Read)),
            )
            .await?;
        }

        Ok(grants)
    }
    async fn project_triage_view(
        &self,
        db: &mut sqlx::PgConnection,
        project: &str,
        args: &Value,
        state: &ReadState<'_>,
    ) -> Result<ResourceView, ReadError> {
        let mut view = crate::triages::list(db, project, args, &state.binding).await?;
        if state.owner
            && let Some(triage) = view.data["groups"][0]["id"]
                .as_str()
                .filter(|_| args["triage_id"].is_string())
                .map(str::to_owned)
        {
            view.data["owner_note_destination"] =
                crate::communication::owner_note_destination(db, project, &triage, false).await?;
            view.etag = crate::triages::etag(&state.binding, project, args, &view.data)?;
        }

        Ok(view)
    }
}

fn project_read_etag(
    read: Read<'_>,
    args: &Value,
    state: &ReadState<'_>,
    result: &Value,
    content: Option<&str>,
) -> Result<String, Error> {
    projects::resource_etag(
        &state.binding,
        read.method(),
        read.project(),
        args,
        result,
        content,
    )
}
