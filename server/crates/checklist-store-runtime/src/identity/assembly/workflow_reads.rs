use super::*;
use checklist_store_identity_service::assembly::source_archives::SourceArchiveInput;

impl IdentityService {
    pub async fn workflow_read(
        &self,
        access: &str,
        project: Option<&str>,
        method: &'static str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let archives = if let Some(project) = project
            && crate::review::source_workflow(method)
        {
            let action = AgentAction {
                role: "reviewer",
                ..read_action(method)
            };
            self.prepare_source_archives(SourceArchiveInput {
                access,
                project,
                method,
                args,
                action: Some(action),
                command: None,
            })
            .await
        } else {
            crate::identity::source_archives::SourceArchives::default()
        };
        let result = self
            .workflow_read_with_archives(access, project, method, args, &archives.verified)
            .await;
        self.release_source_archives(archives).await;
        result
    }

    async fn workflow_read_with_archives(
        &self,
        access: &str,
        project: Option<&str>,
        method: &'static str,
        args: &Value,
        archives: &crate::review::Archives,
    ) -> Result<Value, ReadError> {
        let audience = audience(access)?;
        let owner = audience == Audience::Owner;
        let (mut tx, subject) = self.scoped_snapshot(access, audience).await?;
        let task_id = args["task_id"].as_str();
        let resolved;
        let project = match project {
            Some(project) => project,
            None if owner && method == "task_context" => {
                let rows: Vec<String> = sqlx::query_scalar(
                    "SELECT t.project_id::text FROM checklist.tickets t JOIN checklist.project_grants g
                      ON g.project_id=t.project_id AND g.issuer_id=$1 AND g.revoked_at IS NULL
                     WHERE t.id=$2 AND NOT t.purged ORDER BY t.project_id LIMIT 2",
                ).bind(subject.issuer_id()).bind(task_id.ok_or(Error::InvalidInput)?).fetch_all(&mut *tx).await?;
                resolved = match rows.as_slice() {
                    [only] => only.clone(),
                    [] => return Err(Error::NotFound.into()),
                    _ => return Err(Error::Conflict.into()),
                };
                &resolved
            }
            None => return Err(Error::InvalidInput.into()),
        };
        let action = match method {
            "review_context" | "review_prepare" | "review_batch_inputs" => AgentAction {
                role: "reviewer",
                ..read_action(method)
            },
            _ => read_action(method),
        };
        grants(&mut tx, &subject, Some(project), Some(action)).await?;
        let input = WorkflowRead {
            owner,
            subject: &subject,
            project,
            method,
            args,
            archives,
        };
        let data = self.workflow_projection(&mut tx, &input).await?;
        tx.commit().await?;
        Ok(data)
    }
    async fn workflow_projection(
        &self,
        db: &mut PgConnection,
        input: &WorkflowRead<'_>,
    ) -> Result<Value, ReadError> {
        match input.method {
            "task_context" => self.task_context_projection(db, input).await,
            "review_context" | "review_prepare" => self.review_context_projection(db, input).await,
            "review_request_get" => {
                crate::review::request_view(
                    db,
                    input.project,
                    input.args["review_request_id"]
                        .as_str()
                        .ok_or(Error::InvalidInput)?,
                )
                .await
            }
            "batch_list" | "batch_get" | "review_batch_inputs" => {
                self.batch_projection(db, input).await
            }
            _ => Err(Error::NotFound.into()),
        }
    }
    async fn task_context_projection(
        &self,
        db: &mut PgConnection,
        input: &WorkflowRead<'_>,
    ) -> Result<Value, ReadError> {
        let WorkflowRead {
            owner,
            subject,
            project,
            method: _,
            args,
            archives: _,
        } = *input;

        let mut ticket = self
            .store
            .cached_ticket(
                db,
                project,
                args["task_id"].as_str().ok_or(Error::InvalidInput)?,
            )
            .await?;
        let id = ticket["id"].as_str().ok_or(Error::Conflict)?.to_owned();
        let cursor = if owner {
            crate::review::owner_direction_cursor(
                &self.store,
                db,
                project,
                &id,
                subject.principal(),
            )
            .await?
        } else {
            crate::review::mint_direction_cursor(&self.store, db, project, &id, &input.agent())
                .await?
        };
        crate::native_handoff::project_ticket(db, project, &mut ticket).await?;
        let mut result = json!({"task":ticket,"direction_cursor":cursor,"project_id":project});
        if owner {
            result["owner_note_destination"] =
                crate::communication::owner_note_destination(db, project, &id, true).await?;
            result["task"]["t3"] =
                crate::agents::t3::ticket_hint(db, self.t3_origin(), project, &id).await?;
        }
        Ok(result)
    }
    async fn review_context_projection(
        &self,
        db: &mut PgConnection,
        input: &WorkflowRead<'_>,
    ) -> Result<Value, ReadError> {
        let WorkflowRead {
            owner,
            subject: _,
            project,
            method,
            args,
            archives,
        } = *input;

        let request = args["review_request_id"]
            .as_str()
            .ok_or(Error::InvalidInput)?;
        if owner {
            return self.owner_review_projection(db, input, request).await;
        }
        if method == "review_prepare" {
            crate::review::prepare_review_with_archives(db, project, args, &input.agent(), archives)
                .await
        } else {
            crate::review::context_with_archives(
                db,
                project,
                request,
                args,
                &input.agent(),
                archives,
            )
            .await
        }
    }
    async fn owner_review_projection(
        &self,
        db: &mut PgConnection,
        input: &WorkflowRead<'_>,
        request: &str,
    ) -> Result<Value, ReadError> {
        let WorkflowRead {
            subject,
            project,
            method,
            args,
            archives,
            ..
        } = *input;
        if method == "review_context"
            && args.as_object().is_some_and(|args| {
                args.keys()
                    .all(|key| matches!(key.as_str(), "review_request_id" | "project_id"))
            })
        {
            crate::owner_inbox::review_context(
                &self.store,
                db,
                project,
                request,
                subject.principal(),
            )
            .await
        } else {
            let mut result = crate::review::owner_context_with_archives(
                db,
                project,
                request,
                args,
                subject.principal(),
                archives,
            )
            .await?;
            if method == "review_prepare" {
                result["mode"] = json!("copy_instruction");
            }
            Ok(result)
        }
    }
    async fn batch_projection(
        &self,
        db: &mut PgConnection,
        input: &WorkflowRead<'_>,
    ) -> Result<Value, ReadError> {
        let WorkflowRead {
            owner,
            subject: _,
            project,
            method,
            args,
            archives,
        } = *input;

        if owner {
            crate::review::batches::owner_projection(db, project, method, args).await
        } else {
            crate::review::batches::read_with_archives(
                db,
                project,
                method,
                args,
                input.agent(),
                archives,
            )
            .await
        }
    }
}

#[derive(Clone, Copy)]
struct WorkflowRead<'a> {
    owner: bool,
    subject: &'a Subject,
    project: &'a str,
    method: &'static str,
    args: &'a Value,
    archives: &'a crate::review::Archives,
}

impl WorkflowRead<'_> {
    fn agent(&self) -> crate::authority::Subject<'_> {
        crate::authority::Subject::Agent {
            session: self.subject.issuer_id(),
            principal: self.subject.principal(),
            generation: self.subject.generation(),
        }
    }
}
