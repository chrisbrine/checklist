mod conditional;
mod resolve;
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
}

async fn preloaded_read_grants(
    db: &mut sqlx::PgConnection,
    issuer: &str,
    read: Read<'_>,
    args: &Value,
    base: AgentAction,
    roles: &[&'static str],
) -> Result<(ReadGrants, Option<checklist_store_projects::resolution::SessionProjectAccess>), ReadError> {
    let explicit = if matches!(read, Read::Resolve) {
        resolve::explicit_project(args)?
    } else {
        None
    };
    let loaded = checklist_store_projects::resolution::load_with_actions(db, issuer, explicit).await?;
    let (projects, selected) = authorization::select_role_grants(&loaded.actions, base, roles);
    Ok((ReadGrants { projects, roles: selected }, Some(loaded)))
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
        self.read_project_resource_conditional(access, read, args, None)
            .await
    }

    pub fn read_project_resource_conditional<'a>(
        &'a self, access: &'a str, read: Read<'a>, args: &'a Value, if_none_match: Option<&'a str>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ResourceView, ReadError>> + Send + 'a>> {
        Box::pin(self.read_project_resource_conditional_inner(access, read, args, if_none_match))
    }
    async fn read_project_resource_conditional_inner(
        &self,
        access: &str,
        read: Read<'_>,
        args: &Value,
        if_none_match: Option<&str>,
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
        let (ReadGrants { projects: grants, roles }, preloaded) = self
            .project_read_grants(&mut tx, &subject, read, args, owner)
            .await?;
        let signed = self.identity.credentials().project_cursor_key();
        let binding = self.read_binding(
            installation.authority_epoch,
            audience,
            &subject,
            &grants,
            &roles,
        );
        let read_state = ReadState { owner, grants: &grants, binding, key: signed.as_ref() };
        let view = self
            .dispatch_conditional_read(&mut tx, (read, preloaded.as_ref()), args, &read_state, if_none_match)
            .await?;
        tx.commit().await?;
        Ok(view)
    }

    async fn dispatch_conditional_read(
        &self,
        db: &mut sqlx::PgConnection,
        (read, preloaded): (
            Read<'_>,
            Option<&checklist_store_projects::resolution::SessionProjectAccess>,
        ),
        args: &Value,
        state: &ReadState<'_>,
        if_none_match: Option<&str>,
    ) -> Result<ResourceView, ReadError> {
        if let Read::Triages(project) = read {
            return self.project_triage_view(db, project, args, state).await;
        }
        if let Some(etag) = conditional::precheck(db, read, args, state, if_none_match).await? {
            return Ok(ResourceView { data: Value::Null, etag });
        }
        let (result, content) = self.project_result(db, (read, preloaded), args, state).await?;
        let etag = conditional::compute_etag(db, read, args, state, &result, content.as_deref()).await?;
        Ok(ResourceView { data: result, etag })
    }

    fn read_binding(
        &self,
        authority_epoch: i64,
        audience: Audience,
        subject: &Subject,
        grants: &[(String, i64)],
        roles: &[(&'static str, String)],
    ) -> Value {
        bind_reader_roles(
            json!([
                self.primary.identity().incarnation,
                authority_epoch,
                audience,
                subject.issuer_id(),
                subject.generation(),
                self.key_version,
                grants
            ]),
            roles,
        )
    }

    async fn project_result(
        &self,
        db: &mut sqlx::PgConnection,
        (read, preloaded): (
            Read<'_>,
            Option<&checklist_store_projects::resolution::SessionProjectAccess>,
        ),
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
            Read::Resolve => (
                resolve::project_resolve(db, preloaded.map(|row| &row.resolution), state).await?,
                None,
            ),
            _ => (
                resolve::project_read(db, (read, preloaded), args, state).await?,
                None,
            ),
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
        args: &Value,
        owner: bool,
    ) -> Result<(ReadGrants, Option<checklist_store_projects::resolution::SessionProjectAccess>), ReadError> {
        if owner {
            let projects = owner_project_grants(db, subject, read.project()).await?;
            return Ok((ReadGrants { projects, roles: Vec::new() }, None));
        }
        let base = action(read.method(), Permission::Read);
        let roles = &["worker", "reviewer"];
        if matches!(read, Read::Resolve) || resolve::is_compact_projects(read, args)? {
            return preloaded_read_grants(db, subject.issuer_id(), read, args, base, roles).await;
        }
        // Both role checks and the projection use this transaction's snapshot.
        let (projects, roles) =
            verified_project_read_grants(db, subject.issuer_id(), read, base, roles).await?;
        Ok((ReadGrants { projects, roles }, None))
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

async fn verified_project_read_grants(
    db: &mut sqlx::PgConnection,
    issuer: &str,
    read: Read<'_>,
    base: AgentAction,
    roles: &[&'static str],
) -> Result<authorization::RoleGrants, Error> {
    match authorization::verified_agent_role_grants(db, issuer, read.project(), base, roles).await {
        Ok(grants) => Ok(grants),
        Err(Error::Unauthorized) if matches!(read, Read::Attachments(..)) => {
            let fallback = AgentAction {
                capability: "attachment_read",
                ..base
            };
            authorization::verified_agent_role_grants(db, issuer, read.project(), fallback, roles)
                .await
        }
        Err(error) => Err(error),
    }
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
