mod pass34;

use super::*;
use crate::identity::owner::credential_identity;
use checklist_store_identity_service::activity::{
    ChangesCursorOrigin, ChangesScopeTarget, mint_scoped_changes_continuation,
};
use checklist_store_identity_service::assembly::{
    keys::authorize_and_resolve_workflow_read, live_actions::workflow_grant,
    source_archives::SourceArchiveInput,
};

use checklist_store_owner_service::owner_inbox::{
    OwnerReviewRead, TicketHistory, WorkerRead, extend_ticket_records, review_projection,
};
use checklist_store_review_mutations::review::{
    mint_cursor_and_settings, required_field, task_context_extras,
};

impl IdentityService {
    pub async fn workflow_read(&self, access: &str, project: Option<&str>, method: &'static str, args: &Value) -> Result<Value, ReadError> {
        self.workflow_read_with_cursor(access, project, method, args, None).await
    }

    pub async fn workflow_read_with_cursor(&self, access: &str, project: Option<&str>, method: &'static str, args: &Value, cursor: Option<&CursorKey>) -> Result<Value, ReadError> {
        let archives = if let Some(project) = project && crate::review::source_workflow(method) {
            let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
            let (_, action) = workflow_grant(&mut tx, &credential_identity(&subject), project, method).await?;
            let resolved = checklist_store_projects::keys::resolve_args(&mut tx, project, args).await?;
            tx.commit().await?;
            self.prepare_source_archives(SourceArchiveInput { access, project, method, args: &resolved, action, command: None }).await
        } else {
            crate::identity::source_archives::SourceArchives::default()
        };
        let result = self.workflow_read_with_archives(access, project, method, args, (&archives.verified, cursor)).await;
        self.release_source_archives(archives).await;
        result
    }

    async fn workflow_read_with_archives(
        &self, access: &str, project: Option<&str>, method: &'static str, args: &Value, (archives, cursor): (&crate::review::Archives, Option<&CursorKey>),
    ) -> Result<Value, ReadError> {
        let audience = audience(access)?;
        let owner = audience == Audience::Owner;
        let (mut tx, subject) = self.scoped_snapshot(access, audience).await?;
        let credential = credential_identity(&subject);
        let resolved;
        let project = match project {
            Some(project) => project,
            None if owner && method == "task_context" => {
                resolved = checklist_store_projects::owner_task_project(&mut tx, &credential.id, required_field(args, "task_id")?).await?;
                &resolved
            }
            None => return Err(Error::InvalidInput.into()),
        };
        let (grant, resolved_args) = authorize_and_resolve_workflow_read(&mut tx, &credential, project, method, args).await?;
        let input = WorkflowRead { access, owner, subject: &subject, project, grant, method, args: &resolved_args, archives, cursor };
        let data = self.workflow_projection(&mut tx, &input).await?;
        tx.commit().await?;
        Ok(data)
    }
    async fn workflow_projection(
        &self, db: &mut PgConnection, input: &WorkflowRead<'_>,
    ) -> Result<Value, ReadError> {
        let mut data = self.workflow_reply(db, input).await?;
        attach_current_context(db, input, &mut data).await?;
        Ok(data)
    }
    async fn workflow_reply(
        &self,
        db: &mut PgConnection,
        input: &WorkflowRead<'_>,
    ) -> Result<Value, ReadError> {
        match input.method {
            "task_context" => self.task_context_projection(db, input).await,
            "work_resume" => self.work_resume_projection(db, input).await,
            "work_wait_list" | "triage_overview" | "work_reservations_preview"
            | "triage_parallel_suggest" | "triage_outcome" => {
                self.coordination_projection(db, input).await
            }
            "task_find_related" | "work_impact_preview" | "work_submit_prepare" | "work_validate"
            | "review_prepare_assessment" => self.extended_workflow_projection(db, input).await,
            "work_handoff_prepare" => checklist_store_agent_service::handoff_prepare::read_handoff_prepare(db, (input.owner, input.subject.issuer_id()), input.project, input.args).await,
            "review_context" | "review_prepare" => self.review_context_projection(db, input).await,
            "review_request_get" => crate::review::request_view(db, input.project, required_field(input.args, "review_request_id")?).await,
            "batch_list" | "batch_get" | "review_batch_inputs" => self.batch_projection(db, input).await,
            _ => Err(Error::NotFound.into()),
        }
    }
    async fn extended_workflow_projection(&self, db: &mut PgConnection, input: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        match input.method {
            "task_find_related" => self.related_projection(db, input).await,
            "work_impact_preview" => {
                crate::native_handoff::preview_impact(db, input.project, input.args).await
            }
            "work_submit_prepare" => self.submit_prepare_projection(db, input).await,
            "work_validate" => self.work_validate_projection(db, input).await,
            "review_prepare_assessment" => self.prepare_assessment_projection(db, input).await,
            _ => Err(Error::NotFound.into()),
        }
    }
    async fn coordination_projection(&self, db: &mut PgConnection, i: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        let s = self.store.admission_key.mint_observation(self.store.identity, "checklist:coord-cursor:v1");
        let c = self.read_caller(i);
        if i.method == "triage_outcome" {
            return checklist_store_activity_service::triage_outcome::read_triage_outcome(db, c, i.project, i.args, s.proof().as_bytes()).await;
        }
        checklist_store_triage::read_coordination(db, i.method, c, i.project, i.args, s.proof().as_bytes()).await
    }
    async fn related_projection(&self, db: &mut PgConnection, i: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        let s = self.store.admission_key.mint_observation(self.store.identity, "checklist:related-cursor:v1");
        let key: [u8; 32] = checklist_domain::identity::Digest::hash(s.proof().as_bytes())
            .as_bytes()
            .try_into()
            .expect("SHA-256 key");
        checklist_store_project_access::related::find_related(db, self.read_caller(i), i.project, i.args, &key).await
    }
    fn read_caller<'a>(&self, i: &'a WorkflowRead<'a>) -> checklist_store_projects::triage_deltas::TriageReadCaller<'a> {
        checklist_store_projects::triage_deltas::TriageReadCaller { session_id: i.subject.issuer_id(), generation: i.subject.generation(), grant_generation: i.grant, authority_epoch: i.subject.authority_epoch(), server_id: self.store.identity.server_id, incarnation: self.store.identity.incarnation, owner: i.owner }
    }
    async fn direction_cursor(&self, db: &mut PgConnection, i: &WorkflowRead<'_>, task: &str) -> Result<String, ReadError> {
        if i.owner { crate::review::owner_direction_cursor(&self.store, db, i.project, task, i.subject.principal()).await }
        else { crate::review::mint_direction_cursor(&self.store, db, i.project, task, &i.agent()).await }
    }
    async fn attach_changes_continuation(&self, db: &mut PgConnection, i: &WorkflowRead<'_>, target: ChangesScopeTarget<'_>, origin: ChangesCursorOrigin, out: &mut Value) -> Result<(), ReadError> {
        let Some(key) = i.cursor else { return Ok(()); };
        let ctx = checklist_store_identity_service::assembly::ReadContext { primary: &self.store.primary, credentials: self.credentials() };
        out["changes_continuation"] = mint_scoped_changes_continuation(&ctx, db, (i.access, i.subject.audience()), key, (target, origin)).await?;
        Ok(())
    }
    async fn work_resume_projection(&self, db: &mut PgConnection, i: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        use checklist_store_agent_service::work_resume::{ResumeCaller, ResumeQuery, attach_ticket_extras, read_work_resume};
        let c = ResumeCaller { session_id: i.subject.issuer_id(), generation: i.subject.generation(), authority_epoch: i.subject.authority_epoch(), identity: self.store.identity, owner: i.owner };
        let mut out = read_work_resume(db, c, ResumeQuery::from_args(i.project, i.args)).await?;
        if !i.owner {
            let binding = TicketHistory::binding(self.store.identity, &credential_identity(i.subject), i.grant);
            checklist_store_production_service::resume_versions::apply(&binding, &self.context_version_key(), i.project, &mut out, i.args.get("context_versions"))?;
        }
        let target_id = out["target"]["id"].as_str().map(str::to_owned);
        if out["mode"] == "ticket" && let Some(tid) = target_id.as_deref() {
            let cur = self.direction_cursor(db, i, tid).await?;
            let delta = checklist_store_activity_service::activity::summarize_resume_changes(db, i.project, tid, &out, (c.session_id, c.generation)).await?;
            attach_ticket_extras(&mut out, Some(cur), Some(delta));
            attach_resume_external_refs(db, i.project, tid, &mut out).await?;
        }
        if let Some(tid) = target_id.as_deref() {
            let target = resume_changes_target(i.project, &out["mode"], tid);
            self.attach_changes_continuation(db, i, target, ChangesCursorOrigin::WorkResume, &mut out).await?;
        }
        Ok(out)
    }
    async fn task_context_projection(&self, db: &mut PgConnection, input: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        let project = input.project;
        let mut ticket = checklist_store_project_service::projects::read_ticket(db, project, "task_id", required_field(input.args, "task_id")?).await?;
        let id = ticket["id"].as_str().ok_or(Error::Conflict)?.to_owned();
        let (cursor, settings) = self.context_cursor(db, input, &id).await?;
        crate::native_handoff::project_ticket(db, project, &mut ticket).await?;
        let (open, measures) = task_context_extras(db, project, &ticket).await?;
        let mut result = json!({"task":ticket,"direction_cursor":cursor,"project_id":project,"open_review_requests":open,"evidence_measures":measures});
        if input.owner {
            result["owner_note_destination"] =
                crate::communication::owner_note_destination(db, project, &id, true).await?;
            result["task"]["t3"] =
                crate::agents::t3::ticket_hint(db, self.t3_origin(), project, &id).await?;
        }
        self.ticket_context_details(db, input, (&id, settings), &mut result)
            .await?;
        let target = ChangesScopeTarget::Task { project_id: project, task_id: &id };
        self.attach_changes_continuation(db, input, target, ChangesCursorOrigin::TaskContext, &mut result).await?;
        Ok(result)
    }
    /// The direction cursor and, for a worker, the project row that its mint read (CL-739).
    async fn context_cursor(&self, db: &mut PgConnection, i: &WorkflowRead<'_>, task: &str) -> Result<(String, Option<Value>), ReadError> {
        if i.owner {
            return Ok((self.direction_cursor(db, i, task).await?, None));
        }
        let (proof, subject) = (crate::review::direction_proof(&self.store), i.agent().attribution());
        let (cursor, settings) = mint_cursor_and_settings(&proof, db, i.project, task, &subject).await?;
        Ok((cursor, Some(settings)))
    }
    async fn ticket_context_details(
        &self, db: &mut PgConnection, input: &WorkflowRead<'_>, (task, settings): (&str, Option<Value>), result: &mut Value,
    ) -> Result<(), ReadError> {
        let subject = input.subject;
        let history = TicketHistory::includes_history(input.args, input.owner)?;
        if input.owner && !history {
            return TicketHistory::extend_context(db, input.project, None, input.args, result).await;
        }
        let (grant, identity, admission) = (input.grant, self.store.identity, &self.store.admission_key);
        let binding = TicketHistory::binding(identity, &credential_identity(subject), grant);
        let reader = if input.owner {
            None
        } else {
            Some(WorkerRead::new(subject.issuer_id(), &binding, admission, identity, settings.ok_or(Error::Conflict)?))
        };
        TicketHistory::extend_context(db, input.project, reader, input.args, result).await?;
        let history_ctx = TicketHistory { project: input.project, task, args: input.args, worker: (!input.owner).then_some(subject.issuer_id()), binding };
        extend_ticket_records(db, (admission, identity, history), history_ctx, result).await
    }
    async fn review_context_projection(&self, db: &mut PgConnection, input: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        let request = required_field(input.args, "review_request_id")?;
        if input.owner {
            let read = OwnerReviewRead {
                project: input.project, request, principal: input.subject.principal(),
                args: input.args, method: input.method, archives: input.archives,
            };
            return review_projection(&crate::review::direction_proof(&self.store), db, read).await;
        }
        if input.method == "review_prepare" {
            return crate::review::prepare_review_with_archives(db, input.project, input.args, &input.agent(), input.archives).await;
        }
        let agent = input.agent();
        let mut result = crate::review::context_with_archives(db, input.project, request, input.args, &agent, input.archives).await?;
        let task = result["task"]["id"].as_str().ok_or(Error::Conflict)?;
        result["direction_cursor"] = json!(crate::review::mint_direction_cursor(&self.store, db, input.project, task, &agent).await?);
        Ok(result)
    }
    async fn batch_projection(&self, db: &mut PgConnection, i: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        if i.owner {
            crate::review::batches::owner_projection(db, i.project, i.method, i.args).await
        } else {
            crate::review::batches::read_with_archives(db, i.project, i.method, i.args, i.agent(), i.archives).await
        }
    }
}

async fn attach_current_context(
    db: &mut PgConnection, input: &WorkflowRead<'_>, data: &mut Value,
) -> Result<(), ReadError> {
    use checklist_store_production_service::current_context;
    let Some(task) = current_context::ticket(input.method, data).map(str::to_owned) else {
        return Ok(());
    };
    if !input.owner && input.method != "task_context" {
        let credential = credential_identity(input.subject);
        match workflow_grant(db, &credential, input.project, "task_context").await {
            Ok(_) => {}
            Err(Error::Unauthorized) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    current_context::attach(db, input.project, &task, input.method, data).await
}

fn resume_changes_target<'a>(project: &'a str, mode: &Value, id: &'a str) -> ChangesScopeTarget<'a> {
    if mode == "triage" { ChangesScopeTarget::Triage { project_id: project, triage_id: id } }
    else { ChangesScopeTarget::Task { project_id: project, task_id: id } }
}

async fn attach_resume_external_refs(db: &mut PgConnection, project: &str, task: &str, out: &mut Value) -> Result<(), ReadError> {
    let mut cards = checklist_integration_writeback::review_context_external_cards(db, project, task).await.map_err(|_| Error::Conflict)?;
    if cards.is_empty() { return Ok(()); }
    cards.truncate(50);
    out["external_refs"] = json!(cards);
    Ok(())
}

struct WorkflowRead<'a> {
    access: &'a str,
    owner: bool,
    subject: &'a Subject,
    project: &'a str,
    grant: i64,
    method: &'static str,
    args: &'a Value,
    archives: &'a crate::review::Archives,
    cursor: Option<&'a CursorKey>,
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
