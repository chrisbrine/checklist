//! Exact queued retention admission and effects.

mod prescan;

pub use prescan::{QueuedPrescan, terminal};

use super::{archive, failure, lock_work, preview_refs, purge, revision, ticket};
use checklist_domain::retention_records::Method;
use checklist_store_admission::{
    CommandOutcome, ReceiptBody, Terminal, TransactionWork, body_for_storage,
};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct Ingress<'a> {
    pub project: &'a str,
    pub method: Method,
    pub args: &'a Value,
    pub command_id: &'a str,
}

pub struct Work<'a> {
    pub ingress: Ingress<'a>,
    pub actor: String,
    pub proof: Option<Uuid>,
}

impl Work<'_> {
    pub async fn apply_queued(
        &self,
        db: &mut PgConnection,
        owner: bool,
        incarnation: Uuid,
        prescan: Option<&QueuedPrescan>,
    ) -> Result<TransactionWork<Terminal>, Error> {
        if owner != self.proof.is_some() || (self.ingress.method.owner_only() && !owner) {
            return Err(Error::Unauthorized);
        }
        if let Err(error) = self.authorize(db).await {
            return terminal(Err(error));
        }
        let lookup = self.ingress.args["task_id"]
            .as_str()
            .ok_or(Error::InvalidInput)?;
        match self.ingress.method {
            Method::PurgePreview | Method::Purge => {
                let p = prescan.and_then(QueuedPrescan::as_purge);
                self.apply_purge(db, lookup, incarnation, p).await
            }
            Method::ArchivePreview | Method::ArchiveWithCleanup => {
                let p = prescan.and_then(QueuedPrescan::as_archive);
                self.apply_archive(db, lookup, incarnation, p).await
            }
            _ => Err(Error::Conflict),
        }
    }

    async fn apply_purge(
        &self,
        db: &mut PgConnection,
        lookup: &str,
        incarnation: Uuid,
        earlier: Option<&purge::PurgePrescan>,
    ) -> Result<TransactionWork<Terminal>, Error> {
        let Ingress {
            project,
            method,
            args,
            ..
        } = self.ingress;
        let plan = match async {
            let current = ticket(db, project, lookup).await?;
            revision(args, current.revision)?;
            let caller = purge::Caller::Command(&self.actor, self.ingress.command_id, earlier);
            purge::plan(db, project, lookup, incarnation, caller).await
        }
        .await
        {
            Ok(plan) => plan,
            Err(error) => return terminal(Err(error)),
        };
        if method == Method::PurgePreview {
            let result = json!({
                "preview_id":plan.digest,"digest":plan.digest,"impact":plan.impact,
                "can_purge":true,"blockers":[],
                "backup_warning":"Earlier backups and exports may retain this ticket."
            });
            return Ok(TransactionWork::new(Terminal::Success(
                body_for_storage(db, &result).await?,
            )));
        }
        if args["preview_digest"].as_str() != Some(&plan.digest) {
            return terminal(Err(failure("PURGE_PREVIEW_STALE")));
        }
        match purge::apply(db, project, &plan, &self.actor, self.proof).await {
            Ok((result, event, wake)) => {
                let mut transaction = terminal(Ok(result))?;
                transaction.events.push(event);
                transaction.wake_jobs = wake;
                Ok(transaction)
            }
            Err(error) => terminal(Err(error)),
        }
    }

    async fn apply_archive(
        &self,
        db: &mut PgConnection,
        lookup: &str,
        incarnation: Uuid,
        earlier: Option<&preview_refs::PreviewScan>,
    ) -> Result<TransactionWork<Terminal>, Error> {
        let Ingress {
            project,
            method,
            args,
            ..
        } = self.ingress;
        let plan = match archive::plan(db, project, lookup, incarnation, earlier).await {
            Ok(plan) => plan,
            Err(error) => return terminal(Err(error)),
        };
        if method == Method::ArchivePreview {
            return match archive::preview(db, project, &plan).await {
                Ok(result) => Ok(TransactionWork::new(Terminal::Success(
                    body_for_storage(db, &result).await?,
                ))),
                Err(error) => terminal(Err(error)),
            };
        }
        if let Err(error) = revision(args, plan.ticket.revision) {
            return terminal(Err(error));
        }
        match archive::apply(db, project, args, &plan).await {
            Ok((data, wake)) => {
                let audit = archive_audit(&data);
                let mut transaction = terminal(Ok(data))?;
                transaction.events.push(self.event(
                    &plan.ticket.id,
                    "task",
                    "task_archive",
                    plan.ticket.revision + 1,
                    audit,
                ));
                transaction.wake_jobs = wake;
                Ok(transaction)
            }
            Err(error) => terminal(Err(error)),
        }
    }

    async fn authorize(&self, db: &mut PgConnection) -> Result<(), Fault> {
        let Ingress {
            project, method, ..
        } = self.ingress;
        let state: (bool, bool) = sqlx::query_as(
            "SELECT archived,agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1",
        )
        .bind(project)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
        if state.0 && !matches!(method, Method::CleanupCancel | Method::PurgePreview) {
            return Err(failure("PROJECT_ARCHIVED"));
        }
        if let Some(proof) = self.proof {
            self.verify_owner_proof(db, proof).await?;
        } else if method.owner_only() {
            return Err(failure("FORBIDDEN"));
        } else if !state.1 {
            return Err(failure("HUMAN_CHANNEL_REQUIRED"));
        }
        Ok(())
    }

    async fn verify_owner_proof(&self, db: &mut PgConnection, proof: Uuid) -> Result<(), Fault> {
        let Ingress {
            project,
            method,
            command_id,
            ..
        } = self.ingress;
        let verified: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.owner_proofs
             WHERE challenge_id=$1 AND principal=$2 AND project_id=$3 AND action=$4 AND command_id=$5)",
        )
        .bind(proof)
        .bind(&self.actor)
        .bind(project)
        .bind(method.name())
        .bind(command_id.parse::<Uuid>().map_err(|_| Error::InvalidInput)?)
        .fetch_one(db)
        .await?;
        if !verified {
            return Err(Error::Unauthorized.into());
        }
        Ok(())
    }

    pub async fn admit(
        self,
        db: &mut PgConnection,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        let Ingress {
            project,
            method,
            args,
            command_id,
        } = self.ingress;
        if !method.queued() {
            lock_work(db, project).await?;
        }
        if let Err(error) = self.authorize(db).await {
            return wrap_completed(terminal(Err(error))?);
        }
        if method.queued() {
            return Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(json!({
                    "method":method.name(),"project_id":project,"args":args,
                    "command_id":command_id,"owner_proof_id":self.proof
                })),
            }));
        }
        wrap_completed(self.admit_sync(db).await?)
    }

    async fn admit_sync(&self, db: &mut PgConnection) -> Result<TransactionWork<Terminal>, Error> {
        let Ingress {
            project,
            method,
            args,
            ..
        } = self.ingress;
        let result = match method {
            Method::ArchiveSettings => archive::save_settings(db, project, args).await,
            Method::CleanupCancel | Method::CleanupRetry => {
                archive::change_job(db, project, args, method == Method::CleanupRetry).await
            }
            _ => Err(Error::InvalidInput.into()),
        };
        let data = match result {
            Ok(data) => data,
            Err(error) => return terminal(Err(error)),
        };
        let id = data["id"].as_str().ok_or(Error::Conflict)?;
        let revision = data["revision"].as_i64().ok_or(Error::Conflict)?;
        let (kind, family) = match method {
            Method::ArchiveSettings => ("archive_storage_settings_changed", "project"),
            Method::CleanupCancel => ("archive_cleanup_canceled", "cleanup_job"),
            _ => ("archive_cleanup_retry_queued", "cleanup_job"),
        };
        let mut tx = terminal(Ok(data.clone()))?;
        tx.wake_jobs = method == Method::CleanupRetry;
        tx.events
            .push(self.event(id, family, kind, revision, json!({})));
        Ok(tx)
    }
}

fn archive_audit(data: &Value) -> Value {
    let mut audit = json!({});
    if let Some(reason) = data["reason"].as_str() {
        audit["reason"] = json!(reason);
    }
    audit
}

fn wrap_completed(
    transaction: TransactionWork<Terminal>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    Ok(TransactionWork {
        outcome: CommandOutcome::Complete(transaction.outcome),
        events: transaction.events,
        wake_jobs: transaction.wake_jobs,
        protected_refcount: transaction.protected_refcount,
    })
}
