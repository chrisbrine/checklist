mod routing;

use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_authority as authority;
pub use checklist_store_authority::CONNECTION_ACCESS;
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::owner::VerifiedOwner;
use checklist_store_project_service::triages;
use checklist_store_projects::ReadError;
use checklist_store_review_mutations::review::{self, batches};
use serde_json::Value;
use sqlx::{Acquire, PgConnection};
use std::sync::Mutex;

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
pub const OWNER_AUTHORITY: &[&str] = &[
    "work_claim",
    "work_claim_recover",
    "work_checkpoint",
    "work_release",
    "work_recover",
];
pub const OWNER_REVIEW: &[&str] = &[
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
pub const TRIAGE: &[&str] = &[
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
        .chain(OWNER_AUTHORITY)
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
    if AUTHORITY.contains(&method) || OWNER_AUTHORITY.contains(&method) {
        Family::Authority
    } else if TRIAGE.contains(&method) {
        Family::Triage
    } else if BATCH.contains(&method) {
        Family::Batch
    } else {
        Family::Review
    }
}

pub enum Prepared {
    Authority(authority::Prepared),
    Connection(authority::PreparedConnection),
    Review(review::Prepared),
    Batch(batches::Prepared),
    Triage(&'static str, Vec<triages::transition::MemberId>),
    Epic(&'static str),
}

pub struct Preparation {
    method: &'static str,
    project: String,
    args: Value,
    archives: review::Archives,
    resolution_rule: Option<(&'static str, Value)>,
    prepared: Mutex<Option<Result<Prepared, ReadError>>>,
}

impl Preparation {
    pub fn with_archives(mut self, archives: review::Archives) -> Self { self.archives = archives; self }
    pub fn for_method(method: &'static str, project: &str, args: &Value) -> Self {
        Self { method, project: project.into(), args: args.clone(), archives: review::Archives::default(), resolution_rule: None, prepared: Mutex::new(None) }
    }
    pub fn with_resolution_rule(mut self, code: &'static str, details: Value) -> Self { self.resolution_rule = Some((code, details)); self }

    pub fn take_review(&self) -> Result<review::Prepared, ReadError> {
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

    pub async fn apply_connection(
        &self,
        db: &mut PgConnection,
        owner: VerifiedOwner,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        match self.run_connection(db, owner).await {
            Ok(work) => Ok(TransactionWork {
                outcome: CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(
                    work.outcome,
                ))),
                events: work.events,
                wake_jobs: work.wake_jobs,
                protected_refcount: work.protected_refcount,
            }),
            Err(ReadError::Rule(code, details)) => Ok(TransactionWork::new(
                CommandOutcome::Complete(Terminal::Failure {
                    code: code.into(),
                    body: Some(ReceiptBody::Inline(details)),
                }),
            )),
            Err(ReadError::Auth(error)) => Err(error.into()),
        }
    }

    async fn run_connection(
        &self,
        db: &mut PgConnection,
        owner: VerifiedOwner,
    ) -> Result<TransactionWork<Value>, ReadError> {
        let Prepared::Connection(connection) = self.take()?? else {
            return Err(Error::Conflict.into());
        };
        connection
            .apply_connection(
                db,
                self.method,
                authority::Subject::Owner {
                    principal: owner.principal(),
                    proof: owner.proof_id(),
                },
            )
            .await
    }

    pub async fn prepare(&self, db: &mut PgConnection) -> Result<(), Error> {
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
        if let Some((code, details)) = &self.resolution_rule {
            return Err(ReadError::Rule(code, details.clone()));
        }
        let project = self.project.as_str();
        let method = self.method;
        let args = &self.args;
        if CONNECTION_ACCESS.contains(&method) {
            return Ok(Prepared::Connection(
                authority::prepare_connection(db, project, args).await?,
            ));
        }
        Ok(match family(method) {
            Family::Authority => {
                Prepared::Authority(authority::prepare(db, method, project, args, None).await?)
            }
            Family::Batch => Prepared::Batch(
                batches::prepare(db, project, method, args)
                    .await?
                    .with_archives(self.archives.clone()),
            ),
            Family::Review => Prepared::Review(
                review::prepare(db, project, method, args)
                    .await?
                    .with_archives(self.archives.clone()),
            ),
            Family::Triage => self.discover_triage(db).await?,
        })
    }
}

impl Preparation {
    pub fn method(&self) -> &'static str {
        self.method
    }
    pub fn project(&self) -> &str {
        &self.project
    }
    pub fn args(&self) -> &Value {
        &self.args
    }
    pub fn archives(&self) -> &review::Archives {
        &self.archives
    }
    pub fn take(&self) -> Result<Result<Prepared, ReadError>, Error> {
        self.prepared
            .lock()
            .map_err(|_| Error::Conflict)?
            .take()
            .ok_or(Error::Conflict)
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

pub fn receipt_projection_error(command_id: &str, error: AuthError) -> AuthError {
    match error {
        AuthError::Store(Error::ResultExpired) => error,
        error => Error::receipt_unavailable(command_id, error.into()).into(),
    }
}

pub fn claim_projection_error(error: ReadError) -> AuthError {
    match error {
        ReadError::Auth(error) => error,
        ReadError::Rule(..) => Error::Conflict.into(),
    }
}

impl Preparation {
    async fn discover_triage(&self, db: &mut PgConnection) -> Result<Prepared, ReadError> {
        let project = self.project.as_str();
        let method = self.method;
        let args = &self.args;
        sqlx::query("SELECT index_ready FROM checklist.epic_reference_fence FOR SHARE")
            .execute(&mut *db)
            .await?;
        let members = triages::commands::prepare(db, method, project, args).await?;
        let command = match method {
            "triage_save" => triage_save_method(args),
            "triage_membership" => "group_membership",
            _ => method,
        };
        if matches!(method, "group_membership" | "group_edit") {
            return self.resolve_triage_group(db, command, members).await;
        }
        Ok(Prepared::Triage(command, members))
    }

    async fn resolve_triage_group(
        &self,
        db: &mut PgConnection,
        command: &'static str,
        members: Vec<triages::transition::MemberId>,
    ) -> Result<Prepared, ReadError> {
        let args = &self.args;
        let project = &self.project;
        let group = args["group_id"]
            .as_str()
            .or_else(|| args["epic_id"].as_str())
            .or_else(|| args["triage_id"].as_str())
            .ok_or(Error::InvalidInput)?;
        let (epic, triage): (bool, bool) = sqlx::query_as(
                        "SELECT EXISTS(SELECT FROM checklist.epics WHERE project_id=$1 AND id=$2),
                                EXISTS(SELECT FROM checklist.triages WHERE project_id=$1 AND id=$2)",
                    ).bind(project).bind(group).fetch_one(&mut *db).await?;
        self.group_preparation(command, members, (epic, triage))
    }
    fn group_preparation(
        &self,
        mut command: &'static str,
        members: Vec<triages::transition::MemberId>,
        (epic, triage): (bool, bool),
    ) -> Result<Prepared, ReadError> {
        let method = self.method;
        let args = &self.args;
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
        Ok(Prepared::Triage(command, members))
    }
}
