//! Review transactions. The caller admits the scoped command, publishes events
//! with the receipt, and commits. Acquire storage and project fences first.

mod attempts;
pub mod batches;
mod directions;
mod evidence;
mod findings;
mod human;
mod requirements;
mod targets;
mod source;
mod validation;
mod verdicts;

use crate::{
    Error, Store,
    admission::TransactionWork,
    authority::Subject,
    events::EventDraft,
    projects::{Actor, Fault, ReadError, id, project},
    tickets,
};
use checklist_domain::triages::WorkEvent;
use serde_json::Value;
use sqlx::{Acquire, PgConnection};
use std::collections::BTreeSet;
use uuid::Uuid;

pub use directions::mint_direction_cursor;
pub use evidence::{Report, report_input};
pub use human::{
    apply_human_answer, bind_human_gate, cancel_human_gate,
};
pub(crate) use human::{HumanAnswerContext, apply_human_answer_with_context, bind_human_gate_with_archives};
pub use requirements::pin_review_requirements;
pub use targets::{context, prepare_review, request_view, validate_claim_target};
pub(crate) use targets::validate_takeover_target;
pub(crate) use directions::owner_direction_cursor;
pub(crate) use source::{Archives, source_selections, source_workflow};
pub use source::hold_source_selection;
pub(crate) use targets::{context_with_archives, owner_context_with_archives, prepare_review_with_archives, validate_claim_target_with_archives};

type Result<T> = std::result::Result<T, Fault>;

pub struct Prepared {
    project: String,
    tasks: Vec<String>,
    archives: std::sync::Arc<[crate::source_capture::VerifiedArchive]>,
}
impl Prepared {
    pub fn with_archives(mut self, archives: std::sync::Arc<[crate::source_capture::VerifiedArchive]>) -> Self {
        self.archives = archives;
        self
    }
}

struct Review<'a> {
    project: &'a str,
    task: &'a str,
    ticket: Value,
    settings: Value,
    actor: Actor,
    events: Vec<EventDraft>,
    store: Option<&'a Store>,
    write: bool,
    archives: std::sync::Arc<[crate::source_capture::VerifiedArchive]>,
}

impl Review<'_> {
    async fn load<'a>(
        db: &mut PgConnection,
        project_id: &'a str,
        task: &'a str,
        actor: Actor,
    ) -> Result<Review<'a>> {
        let ticket = tickets::raw(db, project_id, task).await?;
        let settings = project(db, project_id).await?;
        if ticket["purged"] == true || settings["archived"] == true {
            return Err(Fault::code("NOT_FOUND"));
        }
        Ok(Review {
            project: project_id,
            task,
            ticket,
            settings,
            actor,
            events: Vec::new(),
            archives: std::sync::Arc::default(),
            store: None,
            write: false,
        })
    }

    fn revision(&self) -> Result<i64> {
        self.ticket["revision"]
            .as_i64()
            .ok_or(Error::Conflict.into())
    }

    fn event(&mut self, kind: &str, data: Value) -> Result<()> {
        self.events.push(self.actor.event(
            self.project,
            self.task,
            "task",
            kind,
            self.revision()?,
            data,
        ));
        Ok(())
    }

    async fn reconcile(
        &mut self,
        db: &mut PgConnection,
        event: WorkEvent<'_>,
    ) -> Result<Option<String>> {
        let (pin, events) = crate::triages::reconcile_work(
            db,
            self.project,
            self.task,
            event,
            crate::triages::WorkAttribution {
                principal: &self.actor.principal,
                session: self
                    .actor
                    .proof
                    .is_none()
                    .then_some((&self.actor.issuer, self.actor.generation)),
                owner_proof: self.actor.proof,
            },
        )
        .await?;
        self.events.extend(events);
        Ok(pin)
    }

    async fn reconcile_return(
        &mut self,
        db: &mut PgConnection,
        return_triage: Option<&str>,
    ) -> Result<()> {
        // 3B currently infers a target from the review membership for None. An empty
        // lookup cannot match a Triage ID and represents a submission without one.
        self.reconcile(
            db,
            WorkEvent::VerdictReturn {
                return_triage: Some(return_triage.unwrap_or("")),
            },
        )
        .await?;
        Ok(())
    }

    async fn update(
        &mut self,
        db: &mut PgConnection,
        category: &str,
        attempt: Option<&str>,
        manifest: Option<&str>,
        details: &Value,
        status_override: &Value,
    ) -> Result<()> {
        let status: Option<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.statuses WHERE project_id=$1 AND category=$2 AND NOT retired
             AND ($3::text IS NULL OR id=$3) ORDER BY (id=$4) DESC,sort_order,id LIMIT 1",
        ).bind(self.project).bind(category).bind(status_override.as_str()).bind(self.ticket["status_id"].as_str())
          .fetch_optional(&mut *db).await?;
        let status = status.ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
        let changed = sqlx::query(
            "UPDATE checklist.tickets SET active_attempt_id=$3,current_manifest_id=$4,status_id=$5,
                details=(details || $6::jsonb) || CASE WHEN $8='done' THEN jsonb_build_object('completed_at',statement_timestamp())
                  ELSE '{}'::jsonb END, revision=revision+1, updated_at=statement_timestamp(),
                closed_at=CASE WHEN $8='done' THEN statement_timestamp() ELSE closed_at END,
                close_activity_at=CASE WHEN $8='done' THEN statement_timestamp() ELSE close_activity_at END
             WHERE project_id=$1 AND id=$2 AND revision=$7",
        ).bind(self.project).bind(self.task).bind(attempt).bind(manifest)
          .bind(status).bind(details).bind(self.revision()?).bind(category).execute(&mut *db).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict.into());
        }
        if category == "done" {
            crate::retention_records::ticket_status_changed(db, self.project, self.task).await?;
            self.events.extend(
                crate::communication::terminate_ticket_media(db, self.project, self.task).await?,
            );
        }
        self.ticket = tickets::raw(db, self.project, self.task).await?;
        Ok(())
    }
}

fn actor(subject: &Subject<'_>) -> Actor {
    let (principal, issuer, generation, proof) = match subject {
        Subject::Agent {
            session,
            principal,
            generation,
        } => (*principal, *session, *generation, None),
        Subject::Owner(proof) => (proof.principal(), "", 0, Some(proof.proof_id())),
    };
    Actor {
        principal: principal.into(),
        issuer: issuer.into(),
        generation,
        proof,
        key_version: 0,
        command_id: String::new(),
    }
}

pub(super) async fn authorize(
    db: &mut PgConnection,
    project: &str,
    subject: &Subject<'_>,
) -> Result<()> {
    attempts::authorized(db, project, &actor(subject)).await?;
    Ok(())
}

fn input<T>(value: std::result::Result<T, &'static str>) -> Result<T> {
    value.map_err(Fault::code)
}

fn text<'a>(args: &'a Value, key: &str, limit: usize) -> Result<&'a str> {
    input(validation::text(&args[key], limit))
}

async fn command_tasks(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
) -> Result<Vec<String>> {
    let rows = match method {
        "work_submit" | "review_record" | "review_draft_save" | "review_evidence_add" => {
            vec![attempts::load(db, p, id(&args["attempt_id"])?).await?.task]
        }
        "review_draft_submit" => {
            let attempt = args
                .get("attempt_id")
                .or_else(|| args.get("review_attempt_id"));
            vec![
                attempts::load(db, p, id(attempt.unwrap_or(&Value::Null))?)
                    .await?
                    .task,
            ]
        }
        "finding_waive" | "finding_severity_set" => {
            vec![findings::load(db, p, id(&args["finding_id"])?).await?.task]
        }
        "release_set_complete" => {
            sqlx::query_scalar(
                "SELECT id::text FROM checklist.tickets WHERE project_id=$1
                  AND details->'release_hold'->>'release_set'=$2 ORDER BY id",
            )
            .bind(p)
            .bind(text(args, "release_set", 200)?)
            .fetch_all(db)
            .await?
        }
        "review_request" | "task_complete" => vec![id(&args["task_id"])?.to_owned()],
        _ => return Err(Fault::code("UNSUPPORTED_METHOD")),
    };
    Ok(rows)
}

async fn namespaces(
    db: &mut PgConnection,
    project: &str,
    tasks: &[String],
) -> Result<BTreeSet<String>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT r.storage_id::text FROM checklist.attempts a
         JOIN checklist.reservations r ON r.project_id=a.project_id AND r.attempt_id=a.id
         WHERE a.project_id=$1 AND a.task_id=ANY($2::text[]) AND r.storage_id IS NOT NULL
           AND ((a.state='active' AND r.released_at IS NULL) OR
                (a.state='submitted' AND r.released_at=a.ended_at AND EXISTS (
                 SELECT 1 FROM checklist.tickets t JOIN checklist.manifests m
                  ON m.project_id=t.project_id AND m.task_id=t.id AND m.id=t.current_manifest_id
                 WHERE t.project_id=a.project_id AND t.id=a.task_id AND m.attempt_id=a.id)))",
    )
    .bind(project)
    .bind(tasks)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect())
}

pub(super) async fn lock_tasks(
    db: &mut PgConnection,
    project: &str,
    tasks: &[String],
) -> Result<()> {
    let storage = namespaces(db, project, tasks).await?;
    for namespace in &storage {
        sqlx::query("SELECT id FROM checklist.reservation_storage WHERE id=$1 FOR UPDATE")
            .bind(namespace)
            .execute(&mut *db)
            .await?;
    }
    sqlx::query("SELECT index_ready FROM checklist.epic_reference_fence FOR SHARE")
        .execute(&mut *db)
        .await?;
    crate::projects::lock_project_work(db, project).await?;
    if !namespaces(db, project, tasks).await?.is_subset(&storage) {
        sqlx::query(
            "DO $$ BEGIN RAISE EXCEPTION USING ERRCODE='40001',
          MESSAGE='Review reservation lock set changed'; END $$",
        )
        .execute(db)
        .await?;
        return Err(Error::Conflict.into());
    }
    Ok(())
}

pub async fn prepare(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> std::result::Result<Prepared, ReadError> {
    let tasks = command_tasks(db, project, method, args).await?;
    lock_tasks(db, project, &tasks).await?;
    if command_tasks(db, project, method, args).await? != tasks {
        return Err(Fault::code("REVISION_CONFLICT").into());
    }
    Ok(Prepared {
        project: project.to_owned(),
        tasks,
        archives: std::sync::Arc::default(),
    })
}

pub async fn apply(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    apply_inner(db, prepared, method, args, subject, None).await
}

pub async fn apply_with_store(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    store: &Store,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    apply_inner(db, prepared, method, args, subject, Some(store)).await
}

async fn apply_inner(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    store: Option<&Store>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    let mut savepoint = db.begin().await?;
    let result = apply_locked(&mut savepoint, prepared, method, args, &subject, store).await;
    match result {
        Ok(output) => {
            savepoint.commit().await?;
            Ok(output)
        }
        Err(error) => {
            savepoint.rollback().await?;
            Err(error.into())
        }
    }
}

async fn apply_locked(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: &Subject<'_>,
    store: Option<&Store>,
) -> Result<TransactionWork<Value>> {
    if command_tasks(db, &prepared.project, method, args).await? != prepared.tasks {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    if method == "release_set_complete" {
        return verdicts::complete_release_set(
            db,
            &prepared.project,
            &prepared.tasks,
            args,
            subject,
            store,
            &prepared.archives,
        )
        .await;
    }
    apply_member_with_store(db, &prepared.project, method, args, subject, store, &prepared.archives).await
}

pub(super) async fn apply_member_with_store(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
    subject: &Subject<'_>,
    store: Option<&Store>,
    archives: &std::sync::Arc<[crate::source_capture::VerifiedArchive]>,
) -> Result<TransactionWork<Value>> {
    let tasks = command_tasks(db, p, method, args).await?;
    let task = tasks.first().ok_or_else(|| Fault::code("NOT_FOUND"))?;
    if args.get("task_id").is_some_and(|id| id != task) {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    lock_ticket(db, p, task).await?;
    let mut work = Review::load(db, p, task, actor(subject)).await?;
    work.store = store;
    work.archives = archives.clone();
    work.write = true;
    attempts::validate_actor(db, &work).await?;
    let output = match method {
        "work_submit" => targets::submit(db, &mut work, args).await?,
        "review_request" => targets::request(db, &mut work, args).await?,
        "review_record" => verdicts::record(db, &mut work, args, None).await?,
        "review_draft_save" => verdicts::save_draft(db, &mut work, args).await?,
        "review_draft_submit" => verdicts::submit_draft(db, &mut work, args).await?,
        "review_evidence_add" => return Err(Fault::code("EVIDENCE_STALE")),
        "finding_waive" | "finding_severity_set" => {
            findings::change(db, &mut work, method, args).await?
        }
        "task_complete" => verdicts::complete(db, &mut work, args).await?,
        _ => return Err(Fault::code("UNSUPPORTED_METHOD")),
    };
    let mut result = TransactionWork::new(output);
    result.events = work.events;
    Ok(result)
}

/// Publish an exact review report after 4A finalizes a managed upload. The
/// adapter passes the upload ID from its trusted operation, never from tool args.
pub async fn attach_uploaded_report(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: Subject<'_>,
    upload: Uuid,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    let mut transaction = db.begin().await?;
    let result = attach_report(&mut transaction, prepared, args, &subject, upload).await;
    match result {
        Ok(output) => {
            transaction.commit().await?;
            Ok(output)
        }
        Err(error) => {
            transaction.rollback().await?;
            Err(error.into())
        }
    }
}

pub(crate) async fn report_target(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<String, ReadError> {
    let tasks = command_tasks(db, &prepared.project, "review_evidence_add", args).await?;
    if tasks != prepared.tasks || tasks.len() != 1 {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH").into());
    }
    let task = &tasks[0];
    lock_ticket(db, &prepared.project, task).await?;
    let mut work = Review::load(db, &prepared.project, task, actor(subject)).await?;
    work.archives = prepared.archives.clone();
    targets::review_claim(db, &work, args, false).await?;
    report_input(args)?;
    Ok(task.to_owned())
}

async fn attach_report(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: &Subject<'_>,
    upload: Uuid,
) -> Result<TransactionWork<Value>> {
    let tasks = command_tasks(db, &prepared.project, "review_evidence_add", args).await?;
    if tasks != prepared.tasks || tasks.len() != 1 {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    let task = &tasks[0];
    lock_ticket(db, &prepared.project, task).await?;
    let mut work = Review::load(db, &prepared.project, task, actor(subject)).await?;
    work.write = true;
    work.archives = prepared.archives.clone();
    let output = evidence::add_report(db, &mut work, args, upload).await?;
    let mut result = TransactionWork::new(output);
    result.events = work.events;
    Ok(result)
}

async fn lock_ticket(db: &mut PgConnection, p: &str, task: &str) -> Result<()> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(p)
    .bind(task)
    .fetch_optional(db)
    .await?;
    if found.is_none() {
        return Err(Fault::code("NOT_FOUND"));
    }
    Ok(())
}

/// Use after the Triage transaction has locked all member work fences.
pub async fn complete_under_fence(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    subject: &Subject<'_>,
    store: &Store,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    complete_under_fence_with_archives(db, project, args, subject, store, &Archives::default()).await
}

pub(crate) async fn complete_under_fence_with_archives(
    db: &mut PgConnection, project: &str, args: &Value, subject: &Subject<'_>, store: &Store,
    archives: &Archives,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    Ok(complete_member_with_store(db, project, args, subject, Some(store), archives).await?)
}

pub(super) async fn complete_member_with_store(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
    store: Option<&Store>,
    archives: &Archives,
) -> Result<TransactionWork<Value>> {
    apply_member_with_store(db, p, "task_complete", args, subject, store, archives).await
}

fn policy_for(ticket: &Value, policy: &Value) -> Value {
    crate::projects::effective_policy(policy, ticket["kind"].as_str().unwrap_or("work"))
}

fn attempt_id(value: &Value) -> Option<&str> {
    value["active_attempt_id"].as_str()
}
