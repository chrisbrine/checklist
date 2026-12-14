mod source_attempt;

use super::*;

fn ticket_field(read: Read<'_>) -> &'static str {
    if matches!(read, Read::TicketKey(..)) {
        "key"
    } else {
        "task_id"
    }
}

struct ReadGrants {
    projects: Vec<(String, i64)>,
    roles: Vec<(&'static str, String)>,
    workspace_project: Option<String>,
}

async fn owner_project_grants(
    db: &mut sqlx::PgConnection,
    subject: &Subject,
    project: Option<&str>,
) -> Result<Vec<(String, i64)>, ReadError> {
    if let Some(project) = project {
        return Ok(vec![(
            project.to_owned(),
            project_generation(db, subject, project).await?,
        )]);
    }
    Ok(authorization::grants(db, &credential_identity(subject), None, None).await?)
}

impl ProjectAccess<'_> {
    pub async fn read_project_resource(
        &self,
        access: &str,
        read: Read<'_>,
        args: &Value,
    ) -> Result<ResourceView, ReadError> {
        let audience = request_audience(access)?;
        let (mut tx, installation) = self.primary.begin(Lane::Snapshot).await?;
        let subject = self
            .identity
            .check_access(&mut tx, access, audience, installation.authority_epoch)
            .await?;
        let owner = audience == Audience::Owner;
        if !owner && args.get("view").is_some() {
            return Err(Error::Unauthorized.into());
        }

        let ReadGrants {
            projects: grants,
            roles,
            workspace_project,
        } = self
            .project_read_grants(&mut tx, &subject, read, owner)
            .await?;
        // Derive a separate key from the installation's identity verifier key.
        // This binds all replicas sharing that configured key and store.
        let signed = self.identity.credentials().project_cursor_key();
        let read_state = ReadState {
            owner,
            grants: &grants,
            workspace_project: workspace_project.as_deref(),
            binding: bind_reader_roles(
                json!([
                    self.primary.identity().incarnation,
                    installation.authority_epoch,
                    audience,
                    subject.issuer_id(),
                    subject.generation(),
                    self.key_version,
                    grants
                ]),
                &roles,
            ),
            key: signed.as_ref(),
        };
        if let Read::Triages(project) = read {
            let view = self
                .project_triage_view(&mut tx, project, args, &read_state)
                .await?;
            tx.commit().await?;
            return Ok(view);
        }
        let (result, content) = self
            .project_result(&mut tx, read, args, &read_state)
            .await?;
        let etag = project_read_etag(read, args, &read_state, &result, content.as_deref())?;
        tx.commit().await?;
        Ok(ResourceView { data: result, etag })
    }

    async fn project_result(
        &self,
        db: &mut sqlx::PgConnection,
        read: Read<'_>,
        args: &Value,
        state: &ReadState<'_>,
    ) -> Result<(Value, Option<String>), ReadError> {
        let result = match read {
            Read::Ticket(project, task) | Read::TicketKey(project, task) => {
                let mut data = projects::cache::cached_ticket(
                    self.primary,
                    db,
                    project,
                    ticket_field(read),
                    task,
                )
                .await?;
                projects::project_ticket(
                    db,
                    project,
                    &mut data,
                    projects::Projection {
                        owner: state.owner,
                        origin: self.origin,
                    },
                    self.hooks,
                )
                .await?;
                if args["source_attempt"] == "true" {
                    source_attempt::project(db, project, &mut data).await?;
                }
                (data, None)
            }
            Read::Tickets(project) => {
                let (page, content) = projects::ticket_page::page(db, project, args, state).await?;
                (page, Some(content))
            }
            _ => (projects::read(db, read, args, state).await?, None),
        };
        Ok(result)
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
            | ReceiptOutcome::Operation(Operation {
                state: OperationState::Succeeded(body),
                ..
            }) => body,
            _ => return Ok(receipt),
        };
        let ReceiptBody::Payload(payload) = *body else {
            return Ok(receipt);
        };
        let (mut tx, installation) = self.primary.begin(Lane::Snapshot).await?;
        let subject = self
            .identity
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
    ) -> Result<ReadGrants, ReadError> {
        let mut grants = Vec::new();
        let mut selected = Vec::new();
        if owner {
            return Ok(ReadGrants {
                projects: owner_project_grants(db, subject, read.project()).await?,
                roles: selected,
                workspace_project: None,
            });
        }
        // Both role checks and the projection use this transaction's snapshot.
        for role in ["worker", "reviewer"] {
            let action = AgentAction {
                role,
                ..action(read.method(), Permission::Read)
            };
            let permitted = match authorization::grants(
                db,
                &credential_identity(subject),
                read.project(),
                Some(action),
            )
            .await
            {
                Ok(permitted) => permitted,
                Err(Error::Unauthorized) => continue,
                Err(error) => return Err(error.into()),
            };
            selected.extend(permitted.iter().map(|(project, _)| (role, project.clone())));
            grants.extend(permitted);
        }
        grants.sort();
        grants.dedup();
        if read.project().is_some() && grants.is_empty() {
            return Err(Error::Unauthorized.into());
        }
        Ok(ReadGrants {
            projects: grants,
            roles: selected,
            workspace_project: container_folder_project(db, read, subject).await?,
        })
    }
    async fn project_triage_view(
        &self,
        db: &mut sqlx::PgConnection,
        project: &str,
        args: &Value,
        state: &ReadState<'_>,
    ) -> Result<ResourceView, ReadError> {
        let mut view =
            checklist_store_project_service::triages::list(db, project, args, &state.binding)
                .await?;
        if state.owner
            && let Some(triage) = view.data["groups"][0]["id"]
                .as_str()
                .filter(|_| args["triage_id"].is_string())
                .map(str::to_owned)
        {
            view.data["owner_note_destination"] =
                checklist_store_communication_service::communication::owner_note_destination(
                    db, project, &triage, false,
                )
                .await?;
            view.etag = checklist_store_triage::etag(&state.binding, project, args, &view.data)?;
        }

        Ok(view)
    }
}

async fn container_folder_project(
    db: &mut sqlx::PgConnection,
    read: Read<'_>,
    subject: &Subject,
) -> Result<Option<String>, Error> {
    if !matches!(read, Read::Resolve) {
        return Ok(None);
    }
    Ok(sqlx::query_scalar(
        "SELECT b.project_id FROM checklist.broker_primary(NULL,$1) b
         JOIN checklist.workspace_grants w ON w.id=b.workspace_id
         WHERE w.root_ref ~ '^container-folder:[0-9a-f]{64}$' AND checklist.container_scope(b.binding_scope)",
    )
    .bind(subject.issuer_id())
    .fetch_optional(db)
    .await?)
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

fn bind_reader_roles(mut binding: Value, roles: &[(&str, String)]) -> Value {
    // Keep existing worker/owner cursor identities. A reviewer scope gets an
    // additional role fence; changing that scope invalidates its old cursor.
    if roles.iter().any(|(role, _)| *role == "reviewer") {
        binding
            .as_array_mut()
            .expect("reader binding is an array")
            .push(json!(roles));
    }
    binding
}

#[cfg(test)]
mod tests {
    use super::bind_reader_roles;
    use serde_json::json;

    #[test]
    fn worker_and_owner_project_cursor_identity_is_preserved() {
        let binding = json!(["store", 4, "agent", "issuer", 2, 1, [["project", 3]]]);
        assert_eq!(bind_reader_roles(binding.clone(), &[]), binding);
        assert_eq!(
            bind_reader_roles(binding.clone(), &[("worker", "project".into())]),
            binding
        );
    }

    #[test]
    fn reviewer_project_cursor_identity_binds_selected_role_and_project() {
        let binding = json!(["store", 4, "agent", "issuer", 2, 1, [["project", 3]]]);
        let reviewer = bind_reader_roles(binding.clone(), &[("reviewer", "project".into())]);
        let combined = bind_reader_roles(
            binding.clone(),
            &[("worker", "project".into()), ("reviewer", "project".into())],
        );
        assert_ne!(reviewer, binding);
        assert_ne!(reviewer, combined);
        assert_eq!(reviewer[7], json!([["reviewer", "project"]]));
    }
}
