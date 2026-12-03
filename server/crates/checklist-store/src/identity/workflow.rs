use super::{
    AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand, Subject,
    VerifiedOwner,
};
use crate::{
    Error, Store,
    admission::{
        CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Terminal,
        TransactionWork,
    },
    authority,
    base::Lane,
    communication,
    projects::{self, Actor, Fault, ReadError},
    review::{self, batches},
    triages,
};
use checklist_domain::identity::{Audience, Permission};
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::sync::{Arc, Mutex};

const AUTHORITY: &[&str] = &[
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_recover",
    "work_scope_adjust",
    "work_takeover",
    "work_handoff_offer",
    "work_handoff_accept",
    "work_delegate",
    "work_child_accept",
];
const OWNER_AUTHORITY: &[&str] = &[
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_recover",
];
const OWNER_REVIEW: &[&str] = &[
    "work_submit",
    "review_request",
    "task_complete",
    "finding_waive",
    "finding_severity_set",
    "release_set_complete",
    "review_draft_submit",
];
const REVIEWER: &[&str] = &["review_record", "review_draft_save", "review_evidence_add"];
const BATCH: &[&str] = &[
    "batch_prepare",
    "batch_claim",
    "batch_discard",
    "batch_release",
    "batch_submit",
    "batch_review_record",
    "batch_complete_passing",
    "batch_retriage_remaining",
];
const TRIAGE: &[&str] = &[
    "triage_create",
    "triage_edit",
    "triage_transition",
    "triage_orchestrate",
    "group_membership",
    "group_edit",
    "triage_membership",
    "triage_save",
];

pub fn workflow_method(method: &str) -> Option<&'static str> {
    AUTHORITY
        .iter()
        .chain(OWNER_REVIEW)
        .chain(REVIEWER)
        .chain(BATCH)
        .chain(TRIAGE)
        .copied()
        .find(|name| *name == method)
}

#[derive(Clone, Copy)]
enum Family {
    Authority,
    Review,
    Batch,
    Triage,
}

fn family(method: &str) -> Family {
    if AUTHORITY.contains(&method) {
        Family::Authority
    } else if TRIAGE.contains(&method) {
        Family::Triage
    } else if BATCH.contains(&method) {
        Family::Batch
    } else {
        Family::Review
    }
}

enum Prepared {
    Authority(authority::Prepared),
    Review(review::Prepared),
    Batch(batches::Prepared),
    Triage(&'static str, Vec<triages::transition::MemberId>),
    Epic(&'static str),
}

pub(super) struct Preparation {
    method: &'static str,
    project: String,
    args: Value,
    archives: review::Archives,
    prepared: Mutex<Option<Result<Prepared, ReadError>>>,
}

impl Preparation {
    pub(super) fn with_archives(mut self, archives: review::Archives) -> Self {
        self.archives = archives;
        self
    }
    pub(super) fn for_method(method: &'static str, project: &str, args: &Value) -> Self {
        Self {
            method,
            project: project.into(),
            args: args.clone(),
            archives: review::Archives::default(),
            prepared: Mutex::new(None),
        }
    }

    pub(super) fn take_review(&self) -> Result<review::Prepared, ReadError> {
        let prepared = self
            .prepared
            .lock()
            .map_err(|_| Error::Conflict)?
            .take()
            .ok_or(Error::Conflict)??;
        match prepared {
            Prepared::Review(review) => Ok(review),
            _ => Err(Error::Conflict.into()),
        }
    }

    pub(super) async fn prepare(&self, db: &mut PgConnection) -> Result<(), Error> {
        let mut savepoint = db.begin().await?;
        let work = self.discover(&mut savepoint).await;
        if let Err(ReadError::Auth(AuthError::Store(error))) = &work
            && matches!(error, Error::Database(_) | Error::Migration(_))
        {
            return work.map(|_| ()).map_err(|error| match error {
                ReadError::Auth(error) => error.into(),
                ReadError::Rule(_, _) => Error::Conflict,
            });
        }
        if work.is_ok() {
            savepoint.commit().await?;
        } else {
            savepoint.rollback().await?;
        }
        *self.prepared.lock().map_err(|_| Error::Conflict)? = Some(work);
        Ok(())
    }

    async fn discover(&self, db: &mut PgConnection) -> Result<Prepared, ReadError> {
        let project = self.project.as_str();
        let method = self.method;
        let args = &self.args;
        Ok(match family(method) {
            Family::Authority => {
                Prepared::Authority(authority::prepare(db, method, project, args, None).await?)
            }
            Family::Batch => Prepared::Batch(batches::prepare(db, project, method, args).await?
                .with_archives(self.archives.clone())),
            Family::Review => Prepared::Review(review::prepare(db, project, method, args).await?
                .with_archives(self.archives.clone())),
            Family::Triage => {
                sqlx::query("SELECT index_ready FROM checklist.epic_reference_fence FOR SHARE")
                    .execute(&mut *db)
                    .await?;
                let members = triages::commands::prepare(db, method, project, args).await?;
                let mut command = match method {
                    "triage_save" => triage_save_method(args),
                    "triage_membership" => "group_membership",
                    _ => method,
                };
                if matches!(method, "group_membership" | "group_edit") {
                    let group = args["group_id"]
                        .as_str()
                        .or_else(|| args["epic_id"].as_str())
                        .or_else(|| args["triage_id"].as_str())
                        .ok_or(Error::InvalidInput)?;
                    let (epic, triage): (bool, bool) = sqlx::query_as(
                        "SELECT EXISTS(SELECT FROM checklist.epics WHERE project_id=$1 AND id=$2),
                                EXISTS(SELECT FROM checklist.triages WHERE project_id=$1 AND id=$2)",
                    ).bind(project).bind(group).fetch_one(&mut *db).await?;
                    match (epic, triage) {
                        (true, false) => {
                            if method == "group_edit" && !group_kind_matches(args, "epic") {
                                return Err(Error::InvalidInput.into());
                            }
                            return Ok(Prepared::Epic(if method == "group_edit" {
                                "epic_edit"
                            } else {
                                method
                            }));
                        }
                        (false, true) if method == "group_edit" => {
                            if !group_kind_matches(args, "triage") {
                                return Err(Error::InvalidInput.into());
                            }
                            command = "triage_edit";
                        }
                        (false, true) => (),
                        (false, false) => return Err(Error::NotFound.into()),
                        (true, true) => return Err(Error::Conflict.into()),
                    }
                }
                Prepared::Triage(command, members)
            }
        })
    }

    async fn capability(&self, db: &mut PgConnection) -> Result<&'static str, Error> {
        Ok(match self.method {
            "triage_membership" => "group_membership",
            "triage_save" => triage_save_method(&self.args),
            "group_edit" => {
                let id = self.args["group_id"]
                    .as_str()
                    .or_else(|| self.args["epic_id"].as_str())
                    .or_else(|| self.args["triage_id"].as_str())
                    .ok_or(Error::InvalidInput)?;
                let epic: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM checklist.epics WHERE project_id=$1 AND id=$2)",
                )
                .bind(&self.project)
                .bind(id)
                .fetch_one(db)
                .await?;
                if epic { "epic_edit" } else { "triage_edit" }
            }
            _ => self.method,
        })
    }

    pub(super) async fn check_role(&self, db: &mut PgConnection, role: &str) -> Result<(), Error> {
        if self.role(db).await? == role {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }

    async fn role(&self, db: &mut PgConnection) -> Result<&'static str, Error> {
        if REVIEWER.contains(&self.method) || self.method == "batch_review_record" {
            return Ok("reviewer");
        }
        if self.method == "triage_orchestrate" {
            return Ok("orchestrator");
        }
        let phase: Option<String> = match self.method {
            "work_claim" | "batch_prepare" => self.args["phase"].as_str().map(str::to_owned),
            "batch_claim" | "batch_release" => {
                sqlx::query_scalar(
                    "SELECT phase FROM checklist.batches WHERE project_id=$1 AND id=$2",
                )
                .bind(&self.project)
                .bind(self.args["batch_id"].as_str())
                .fetch_optional(db)
                .await?
            }
            method if AUTHORITY.contains(&method) => {
                if let Some(attempt) = self.args["attempt_id"].as_str() {
                    sqlx::query_scalar(
                        "SELECT phase FROM checklist.attempts WHERE project_id=$1 AND id=$2",
                    )
                    .bind(&self.project)
                    .bind(attempt)
                    .fetch_optional(db)
                    .await?
                } else if method == "work_takeover" {
                    sqlx::query_scalar(
                        "SELECT a.phase FROM checklist.tickets t JOIN checklist.attempts a
                          ON a.project_id=t.project_id AND a.id=t.active_attempt_id
                         WHERE t.project_id=$1 AND (t.id=$2 OR t.key=$2) ORDER BY (t.id=$2) DESC LIMIT 1"
                    ).bind(&self.project).bind(self.args["task_id"].as_str().or_else(|| self.args["key"].as_str()))
                     .fetch_optional(db).await?
                } else {
                    None
                }
            }
            _ => None,
        };
        Ok(if phase.as_deref() == Some("review") {
            "reviewer"
        } else {
            "worker"
        })
    }
}

fn group_kind_matches(args: &Value, kind: &str) -> bool {
    args.get("kind").is_none_or(|value| value == kind)
}

fn triage_save_method(args: &Value) -> &'static str {
    if args.get("group_id").is_some() || args.get("triage_id").is_some() {
        "triage_edit"
    } else {
        "triage_create"
    }
}

fn receipt_projection_error(command_id: &str, error: AuthError) -> AuthError {
    match error {
        AuthError::Store(Error::ResultExpired) => error,
        error => Error::receipt_unavailable(command_id, error.into()).into(),
    }
}

fn claim_projection_error(error: ReadError) -> AuthError {
    match error {
        ReadError::Auth(error) => error,
        ReadError::Rule(..) => Error::Conflict.into(),
    }
}

impl IdentityService {
    pub fn write_workflow<'a>(
        &'a self,
        access: &'a str,
        project: &'a str,
        method: &'static str,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, ReadError>> {
        Box::pin(async move {
            if workflow_method(method).is_none() {
                return Err(Error::NotFound.into());
            }
            let audience = super::assembly::audience(access)?;
            let mut prep = Preparation::for_method(method, project, args);
            let transient = Arc::new(Mutex::new(None));
            let (mut db, subject) = self.scoped_snapshot(access, audience).await?;
            let grant = super::owner::project_generation(&mut db, &subject, project).await?;
            let role = prep.role(&mut db).await?;
            let capability = prep.capability(&mut db).await?;
            db.commit().await?;
            let action = AgentAction { method, capability, role, permission: Permission::Write };
            let source = self.prepare_source_archives(access, project, method, args,
                Some(action), Some(mutation.command_id.parse()?)).await;
            prep.archives = source.verified.clone();
            let result = async {
            if method == "batch_review_record" {
                return self.submit_batch_verdict(access, project, args, mutation, prep).await;
            }
            let prep = Arc::new(prep);
            let subject = Arc::new(subject);
            let run = Execution {
                prep: prep.clone(),
                subject: subject.clone(),
                store: self.store.clone(),
                key_version: self.key_version,
                command_id: mutation.command_id.into(),
                grant,
                transient: transient.clone(),
            };
            let mut receipt = if audience == Audience::Owner {
                if OWNER_AUTHORITY.contains(&method)
                    || OWNER_REVIEW.contains(&method)
                    || TRIAGE.contains(&method)
                {
                    self.submit_owner_with_preparation(
                        access,
                        OwnerCommand {
                            method,
                            project: Some(project),
                            command_id: mutation.command_id,
                            admission: mutation.admission,
                            signature: mutation.signature,
                            args,
                            legacy_digest: None,
                            removal_scope: RemovalScope::Project,
                            removes_content: false,
                        },
                        Some(super::owner::Preparation::Workflow(&prep)),
                        move |db, proof| Box::pin(run.clone().apply(db, Some(proof))),
                    )
                    .await?
                } else {
                    return Err(Error::Unauthorized.into());
                }
            } else {
                if mutation.signature.is_some() {
                    return Err(Error::InvalidInput.into());
                }
                self.submit_prepared_agent_boxed(
                    access,
                    AgentCommand {
                        project,
                        action,
                        mutation,
                        args,
                    },
                    Some(&prep),
                    run,
                    |db, run| Box::pin(run.clone().apply(db, None)),
                )
                .await?
            };
            if let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) =
                &mut receipt.outcome
            {
                let projection: Result<(), AuthError> = async {
                    let fresh = transient.lock().map_err(|_| Error::Conflict)?.take();
                    if let Some(fresh) = fresh {
                        *value = fresh;
                    } else if audience == Audience::Agent
                        && matches!(
                            method,
                            "work_claim"
                                | "work_takeover"
                                | "work_child_accept"
                                | "work_handoff_accept"
                                | "batch_claim"
                        )
                    {
                        let (mut tx, _) = self.store.begin(Lane::Write).await?;
                        projects::lock_project_work(&mut tx, project).await?;
                        let current = self
                            .check_access(&mut tx, access, audience, subject.epoch)
                            .await?;
                        if current.id != subject.id || current.generation != subject.generation {
                            return Err(Error::Unauthorized.into());
                        }
                        let action = AgentAction {
                            method,
                            capability: method,
                            role,
                            permission: Permission::Write,
                        };
                        super::owner::check_agent_project(
                            &mut tx,
                            &current,
                            crate::admission::Scope::Project {
                                id: project,
                                grant_generation: grant,
                            },
                            action,
                        )
                        .await?;
                        let actor = agent_subject(&current);
                        if method == "batch_claim" {
                            *value = batches::replay_claims(&mut tx, project, value, &actor)
                                .await
                                .map_err(claim_projection_error)?;
                        } else if let Some(id) = value["id"].as_str()
                            && let Some(token) =
                                authority::rotate_replayed_claim(&mut tx, project, id, &actor)
                                    .await
                                    .map_err(claim_projection_error)?
                        {
                            value["claim_token"] = json!(token);
                        }
                        tx.commit().await?;
                    }
                    Ok(())
                }
                .await;
                projection.map_err(|error| receipt_projection_error(&receipt.command_id, error))?;
            }
            Ok(receipt)
            }.await;
            self.release_source_archives(source).await;
            result
        })
    }
}

impl IdentityService {
    async fn submit_batch_verdict(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
        prep: Preparation,
    ) -> Result<Receipt, ReadError> {
        use crate::admission::{OperationState, Scope};
        if mutation.signature.is_some() {
            return Err(Error::Unauthorized.into());
        }
        let (mut db, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let grant_generation = super::owner::project_generation(&mut db, &subject, project).await?;
        db.commit().await?;
        let scope = Scope::Project {
            id: project,
            grant_generation,
        };
        let caller = subject.caller();
        let receipt = self
            .submit_agent_boxed(
                access,
                AgentCommand {
                    project,
                    action: BATCH_VERDICT,
                    mutation,
                    args,
                },
                (),
                |_, _| {
                    Box::pin(async {
                        Ok(TransactionWork::new(CommandOutcome::Queue {
                            intent: ReceiptBody::Inline(json!({"method":BATCH_VERDICT.method})),
                        }))
                    })
                },
            )
            .await?;
        let ReceiptOutcome::Operation(operation) = &receipt.outcome else {
            return Ok(receipt);
        };
        if !matches!(
            operation.state,
            OperationState::Queued | OperationState::Running
        ) {
            return Ok(receipt);
        }
        let Some(lease) = self
            .store
            .claim_exact_operation_job(operation.id, BATCH_VERDICT.method)
            .await?
        else {
            return Ok(receipt);
        };
        // The validated request is the only copy carrying its claim tokens.
        // An exact admitted replay can provide them again for the same operation.
        let policy = BatchVerdict {
            identity: self,
            access,
            subject: &subject,
            preparation: &prep,
        };
        let run = self
            .store
            .start_resumable_operation(caller, scope, operation.id, &lease, &policy)
            .await?;
        if !matches!(&run.intent, ReceiptBody::Inline(value) if value["method"] == BATCH_VERDICT.method)
        {
            return Err(Error::Conflict.into());
        }
        self.store
            .finish_operation(caller, scope, &run, &lease, &policy, async |db| {
                let prepared = prep
                    .prepared
                    .lock()
                    .map_err(|_| Error::Conflict)?
                    .take()
                    .ok_or(Error::Conflict)?;
                let verdict = match prepared {
                    Ok(Prepared::Batch(batch)) => {
                        batches::apply_with_context(
                            db,
                            &batch,
                            BATCH_VERDICT.method,
                            args,
                            agent_subject(&subject),
                            &[],
                            Some(&self.store),
                        )
                        .await
                    }
                    Ok(_) => return Err(Error::Conflict),
                    Err(error) => Err(error),
                };
                match verdict {
                    Ok(work) => Ok(TransactionWork {
                        outcome: Terminal::Success(ReceiptBody::Inline(work.outcome)),
                        events: work.events,
                        wake_jobs: work.wake_jobs,
                        protected_refcount: work.protected_refcount,
                    }),
                    Err(ReadError::Rule(code, details)) => {
                        Ok(TransactionWork::new(Terminal::Failure {
                            code: code.into(),
                            body: Some(ReceiptBody::Inline(details)),
                        }))
                    }
                    Err(ReadError::Auth(error)) => Err(error.into()),
                }
            })
            .await?;
        Ok(self
            .agent_receipt(access, project, BATCH_VERDICT, &receipt.command_id)
            .await?)
    }
}

const BATCH_VERDICT: AgentAction = AgentAction {
    method: "batch_review_record",
    capability: "batch_review_record",
    role: "reviewer",
    permission: Permission::Write,
};

struct BatchVerdict<'a> {
    identity: &'a IdentityService,
    access: &'a str,
    subject: &'a Subject,
    preparation: &'a Preparation,
}

impl crate::admission::Authorize for BatchVerdict<'_> {
    fn prepares_new(&self) -> bool {
        true
    }

    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        self.preparation.prepare(db).await
    }

    async fn authorize(
        &self,
        db: &mut PgConnection,
        _: crate::admission::Caller<'_>,
        scope: crate::admission::Scope<'_>,
        access: crate::admission::Access<'_>,
    ) -> Result<(), Error> {
        if access
            != (crate::admission::Access::RunOperation {
                method: BATCH_VERDICT.method,
            })
        {
            return Err(Error::Unauthorized);
        }
        let current = self
            .identity
            .check_access(db, self.access, Audience::Agent, self.subject.epoch)
            .await?;
        if current.id != self.subject.id || current.generation != self.subject.generation {
            return Err(Error::Unauthorized);
        }
        super::owner::check_agent_project(db, &current, scope, BATCH_VERDICT).await
    }
}

fn agent_subject(subject: &Subject) -> authority::Subject<'_> {
    authority::Subject::Agent {
        session: &subject.id,
        principal: &subject.principal,
        generation: subject.generation,
    }
}

#[derive(Clone)]
struct Execution {
    prep: Arc<Preparation>,
    subject: Arc<Subject>,
    store: Arc<Store>,
    key_version: i32,
    command_id: String,
    grant: i64,
    transient: Arc<Mutex<Option<Value>>>,
}

impl Execution {
    async fn apply(
        self,
        db: &mut PgConnection,
        owner: Option<VerifiedOwner>,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        *self.transient.lock().map_err(|_| Error::Conflict)? = None;
        let prepared = self
            .prep
            .prepared
            .lock()
            .map_err(|_| Error::Conflict)?
            .take()
            .ok_or(Error::Conflict)?;
        let result = match prepared {
            Ok(prepared) => self.apply_prepared(db, prepared, owner.as_ref()).await,
            Err(error) => Err(error),
        };
        let mut work = match result {
            Ok(work) => work,
            Err(ReadError::Rule(code, details)) => return Ok(refusal(code, details)),
            Err(ReadError::Auth(AuthError::Store(Error::InvalidInput))) => {
                return Ok(refusal("INVALID_INPUT", json!({})));
            }
            Err(ReadError::Auth(AuthError::Store(Error::NotFound))) => {
                return Ok(refusal("NOT_FOUND", json!({})));
            }
            Err(ReadError::Auth(error)) => return Err(error.into()),
        };
        let durable = if self.prep.method == "batch_claim" {
            Some(batches::redact_claims(&work.outcome))
        } else if work.outcome.get("claim_token").is_some() {
            let mut redacted = work.outcome.clone();
            if let Some(object) = redacted.as_object_mut() {
                object.remove("claim_token");
            }
            Some(redacted)
        } else {
            None
        };
        if let Some(redacted) = durable {
            *self.transient.lock().map_err(|_| Error::Conflict)? =
                Some(std::mem::replace(&mut work.outcome, redacted));
        }
        Ok(TransactionWork {
            outcome: CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(work.outcome))),
            events: work.events,
            wake_jobs: work.wake_jobs,
            protected_refcount: work.protected_refcount,
        })
    }

    async fn apply_prepared(
        &self,
        db: &mut PgConnection,
        prepared: Prepared,
        owner: Option<&VerifiedOwner>,
    ) -> Result<TransactionWork<Value>, ReadError> {
        let project = self.prep.project.as_str();
        let method = self.prep.method;
        let args = &self.prep.args;
        let subject = owner.map_or_else(|| agent_subject(&self.subject), authority::Subject::Owner);
        match prepared {
            Prepared::Authority(prepared) => {
                let review = args["phase"] == "review" && method == "work_claim";
                if review {
                    review::validate_claim_target_with_archives(db, project, args, &subject, &self.prep.archives).await?;
                }
                let mut work = authority::apply(db, &prepared, method, args, subject, None).await?;
                let review_takeover =
                    method == "work_takeover" && work.outcome["phase"] == "review";
                if (review || review_takeover)
                    && let Some(attempt) = work.outcome["id"].as_str()
                {
                    let subject = owner
                        .map_or_else(|| agent_subject(&self.subject), authority::Subject::Owner);
                    if review_takeover {
                        review::validate_takeover_target(db, project, attempt, &subject, &self.prep.archives).await?;
                    }
                    review::pin_review_requirements(db, project, attempt, &subject).await?;
                }
                if owner.is_none()
                    && matches!(
                        method,
                        "work_claim" | "work_takeover" | "work_checkpoint" | "work_handoff_accept"
                    )
                {
                    let task = work.outcome["task_id"]
                        .as_str()
                        .or_else(|| args["task_id"].as_str())
                        .map(str::to_owned);
                    if let Some(task) = task {
                        add_pickup(db, project, Some(&task), None, &self.subject.id, &mut work)
                            .await?;
                    }
                }
                Ok(work)
            }
            Prepared::Review(prepared) => {
                review::apply_with_store(db, &prepared, method, args, subject, &self.store).await
            }
            Prepared::Batch(prepared) => {
                batches::apply_with_context(
                    db,
                    &prepared,
                    method,
                    args,
                    subject,
                    &[],
                    Some(&self.store),
                )
                .await
            }
            Prepared::Triage(command, members) => {
                let actor = self.actor(owner);
                let complete = ReviewCompletion {
                    store: self.store.clone(),
                    owner: owner.cloned(),
                    archives: self.prep.archives.clone(),
                };
                let binding = json!([
                    self.store.identity().incarnation,
                    self.subject.epoch,
                    self.subject.audience,
                    self.subject.id,
                    self.subject.generation,
                    self.key_version,
                    [[project, self.grant]],
                ]);
                let mut work = triages::TriageWrite {
                    project,
                    actor: &actor,
                    events: Vec::new(),
                };
                let output = triages::commands::apply(
                    db,
                    command,
                    args,
                    triages::commands::ConditionScope::Resource(&binding),
                    &mut work,
                    &members,
                    Some(&complete),
                )
                .await?;
                let mut result = TransactionWork::new(output);
                result.events = work.events;
                if method == "triage_orchestrate"
                    && owner.is_none()
                    && matches!(
                        args["action"].as_str(),
                        Some("start" | "takeover" | "resume" | "checkpoint")
                    )
                    && let Some(triage) = result.outcome["id"].as_str()
                {
                    let triage = triage.to_owned();
                    add_pickup(
                        db,
                        project,
                        None,
                        Some(&triage),
                        &self.subject.id,
                        &mut result,
                    )
                    .await?;
                }
                Ok(result)
            }
            Prepared::Epic(command) => {
                let actor = self.actor(owner);
                let mut events = Vec::new();
                let value =
                    projects::apply(db, command, Some(project), args, &actor, &mut events).await?;
                let mut result = TransactionWork::new(value);
                result.events = events;
                Ok(result)
            }
        }
    }

    fn actor(&self, owner: Option<&VerifiedOwner>) -> Actor {
        Actor {
            principal: self.subject.principal.clone(),
            issuer: self.subject.id.clone(),
            generation: self.subject.generation,
            key_version: self.key_version,
            proof: owner.map(VerifiedOwner::proof_id),
            command_id: self.command_id.clone(),
        }
    }
}

async fn add_pickup(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    triage: Option<&str>,
    session: &str,
    work: &mut TransactionWork<Value>,
) -> Result<(), ReadError> {
    let mut pickup_tx = db.begin().await?;
    match communication::pickup(&mut pickup_tx, project, task, triage, session).await {
        Ok(pickup) => {
            pickup_tx.commit().await?;
            work.events.extend(pickup.events);
            work.wake_jobs |= pickup.wake_jobs;
        }
        // Pickup can return this before any delivery is written if the
        // current actor lacks an inbox grant or is not an eligible recipient.
        Err(ReadError::Auth(AuthError::Store(Error::Unauthorized))) => pickup_tx.rollback().await?,
        Err(error) => return Err(error),
    }
    Ok(())
}

struct ReviewCompletion {
    store: Arc<Store>,
    owner: Option<VerifiedOwner>,
    archives: review::Archives,
}

impl triages::transition::CompleteMember for ReviewCompletion {
    fn complete<'db>(
        &self,
        db: &'db mut PgConnection,
        project: &'db str,
        args: &'db Value,
        actor: &'db Actor,
        events: &'db mut Vec<crate::events::EventDraft>,
    ) -> std::pin::Pin<Box<dyn Future<Output = projects::CommandResult> + Send + 'db>> {
        let store = self.store.clone();
        let owner = self.owner.clone();
        let archives = self.archives.clone();
        Box::pin(async move {
            let subject = match &owner {
                Some(owner) => authority::Subject::Owner(owner),
                None => authority::Subject::Agent {
                    session: &actor.issuer,
                    principal: &actor.principal,
                    generation: actor.generation,
                },
            };
            let result = review::complete_under_fence_with_archives(db, project, args, &subject, &store, &archives)
                .await
                .map_err(|error| match error {
                    ReadError::Rule(code, details) => Fault::Rule(code, details),
                    ReadError::Auth(error) => Fault::Store(error.into()),
                })?;
            events.extend(result.events);
            Ok(result.outcome)
        })
    }
}

fn refusal(code: &str, details: Value) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
        code: code.into(),
        body: Some(ReceiptBody::Inline(details)),
    }))
}

#[cfg(test)]
mod projection_tests {
    use super::*;

    #[test]
    fn projection_errors_retain_the_committed_command_id() {
        for error in [Error::Conflict, Error::Unauthorized, Error::Database(None)] {
            let code = error.code();
            let projected = receipt_projection_error("committed-command", error.into());
            assert!(
                matches!(projected,
                    AuthError::Store(Error::ReceiptUnavailable { command_id, cause })
                        if command_id == "committed-command" && cause.code() == code
                ),
                "expected RECEIPT_UNAVAILABLE for {code}"
            );
        }
    }

    #[test]
    fn projection_preserves_an_authorized_expired_result() {
        assert!(matches!(
            receipt_projection_error("committed-command", Error::ResultExpired.into()),
            AuthError::Store(Error::ResultExpired)
        ));
    }
}
