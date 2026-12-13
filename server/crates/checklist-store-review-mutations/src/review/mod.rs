//! Review transactions. The caller admits the scoped command, publishes events
//! with the receipt, and commits. Acquire storage and project fences first.
mod fences;
use fences::{command_tasks, lock_tasks};

mod attempts;
pub mod batches;
mod directions;
mod evidence;
mod findings;
mod human;
mod report;
mod requirements;
pub use report::attach_uploaded_report;
pub use report::report_target;
mod source;
mod targets;
use checklist_store_review::validation;
mod verdicts;

use checklist_store_core::Error;

use checklist_domain::triages::WorkEvent;
use checklist_store_admission::TransactionWork;
use checklist_store_authority::Subject;
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, Fault, ReadError, id, project};
use checklist_store_tickets as tickets;
use serde_json::Value;
use sqlx::{Acquire, PgConnection};
use std::collections::BTreeSet;

pub use checklist_store_review::preparation::{open_requests, prepare_review_reply, required_field, task_context_extras};
pub use directions::{mint_direction_cursor, owner_direction_cursor};
pub use checklist_store_review::report_body::{Report, report_input};
pub use human::{
    HumanAnswerContext, apply_human_answer_with_context, bind_human_gate_with_archives,
};
pub use human::{apply_human_answer, bind_human_gate, cancel_human_gate};
pub use requirements::pin_review_requirements;
pub use source::hold_source_selection;
pub use source::{Archives, source_selections, source_workflow};
pub use targets::validate_takeover_target;
pub use targets::{context, prepare_review, request_view, validate_claim_target};
pub use targets::{
    context_with_archives, owner_context_with_archives, prepare_review_with_archives,
    validate_claim_target_with_archives,
};

#[derive(Clone, Copy)]
pub struct DirectionProof<'a> {
    pub identity: checklist_store_core::Identity,
    pub admission_key: &'a checklist_store_admission::proof::AdmissionKey,
}

pub use checklist_store_identity::owner::VerifiedOwner;

type Result<T> = std::result::Result<T, Fault>;

pub struct Prepared {
    project: String,
    tasks: Vec<String>,
    archives: std::sync::Arc<[checklist_store_native::source_capture::ArchiveVerification]>,
}
impl Prepared {
    pub fn with_archives(
        mut self,
        archives: std::sync::Arc<[checklist_store_native::source_capture::ArchiveVerification]>,
    ) -> Self {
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
    store: Option<DirectionProof<'a>>,
    write: bool,
    archives: std::sync::Arc<[checklist_store_native::source_capture::ArchiveVerification]>,
}

impl Review<'_> {
    fn claim(&self) -> checklist_store_review::claim::Claim<'_> {
        checklist_store_review::claim::Claim {
            task: self.task,
            current_attempt: attempt_id(&self.ticket),
            actor: &self.actor,
        }
    }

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
            (self.task, "task"),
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
        let (pin, events) = checklist_store_triage::reconcile_work(
            db,
            self.project,
            self.task,
            event,
            checklist_store_triage::WorkAttribution {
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
        transition: TicketTransition<'_>,
    ) -> Result<()> {
        let TicketTransition {
            category,
            attempt,
            manifest,
            details,
            target_status: status_override,
        } = transition;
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
            checklist_store_retention::retention_records::ticket_status_changed(
                db,
                self.project,
                self.task,
            )
            .await?;
            self.events.extend(
                checklist_store_media_decisions::terminate_ticket_media(
                    db,
                    self.project,
                    self.task,
                )
                .await?,
            );
        }
        self.ticket = tickets::raw(db, self.project, self.task).await?;
        Ok(())
    }
}

struct TicketTransition<'a> {
    category: &'a str,
    attempt: Option<&'a str>,
    manifest: Option<&'a str>,
    details: &'a Value,
    target_status: &'a Value,
}

struct MemberContext<'a, 'subject, 'store> {
    subject: &'a Subject<'subject>,
    store: Option<&'a DirectionProof<'store>>,
    archives: &'a Archives,
}

fn actor(subject: &Subject<'_>) -> Actor {
    let (principal, issuer, generation, proof) = match subject {
        Subject::Agent {
            session,
            principal,
            generation,
        } => (*principal, *session, *generation, None),
        Subject::Owner { principal, proof } => (*principal, "", 0, Some(*proof)),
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

use checklist_store_review::helpers::{array_field, text_field as text};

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
    store: &DirectionProof<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    apply_inner(db, prepared, method, args, subject, Some(store)).await
}

async fn apply_inner(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    store: Option<&DirectionProof<'_>>,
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
    store: Option<&DirectionProof<'_>>,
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
            verdicts::CompletionContext {
                subject,
                store,
                archives: &prepared.archives,
            },
        )
        .await;
    }
    apply_member_with_store(
        db,
        &prepared.project,
        method,
        args,
        crate::review::MemberContext {
            subject,
            store,
            archives: &prepared.archives,
        },
    )
    .await
}

async fn apply_member_with_store(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
    context: MemberContext<'_, '_, '_>,
) -> Result<TransactionWork<Value>> {
    let MemberContext {
        subject,
        store,
        archives,
    } = context;
    let tasks = command_tasks(db, p, method, args).await?;
    let task = tasks.first().ok_or_else(|| Fault::code("NOT_FOUND"))?;
    if args.get("task_id").is_some_and(|id| id != task) {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    lock_ticket(db, p, task).await?;
    let mut work = Review::load(db, p, task, actor(subject)).await?;
    work.store = store.copied();
    work.archives = archives.clone();
    work.write = true;
    attempts::validate_actor(db, &work).await?;
    let output = match method {
        "work_submit" => targets::submit(db, &mut work, args).await?,
        "review_request" => targets::request(db, &mut work, args).await?,
        "review_record" => verdicts::record(db, &mut work, args, None).await?,
        "review_draft_save" => verdicts::save_draft(db, &mut work, args).await?,
        "review_draft_submit" => verdicts::submit_draft(db, &mut work, args).await?,
        "review_evidence_add" => {
            return Err(Fault::stale_evidence(
                "report_upload_unavailable",
                serde_json::json!({"state":"prepared_review_report"}),
                serde_json::json!({"state":"unprepared"}),
                "Upload and commit the report before adding it as review evidence.",
            ));
        }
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

/// Use after the Triage transaction has locked all member work fences.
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

pub async fn complete_under_fence_with_archives(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    subject: &Subject<'_>,
    store: &DirectionProof<'_>,
    archives: &Archives,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    Ok(complete_member_with_store(db, project, args, subject, Some(store), archives).await?)
}

pub(super) async fn complete_member_with_store(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
    store: Option<&DirectionProof<'_>>,
    archives: &Archives,
) -> Result<TransactionWork<Value>> {
    apply_member_with_store(
        db,
        p,
        "task_complete",
        args,
        crate::review::MemberContext {
            subject,
            store,
            archives,
        },
    )
    .await
}

fn policy_for(ticket: &Value, policy: &Value) -> Value {
    checklist_store_projects::effective_policy(policy, ticket["kind"].as_str().unwrap_or("work"))
}

fn attempt_id(value: &Value) -> Option<&str> {
    value["active_attempt_id"].as_str()
}
