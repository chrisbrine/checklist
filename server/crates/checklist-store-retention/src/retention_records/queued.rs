//! Exact queued retention admission and effects.

use super::{archive, failure, lock_work, purge, revision, ticket};
use checklist_domain::retention_records::Method;
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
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
            Method::PurgePreview | Method::Purge => self.apply_purge(db, lookup, incarnation).await,
            Method::ArchivePreview | Method::ArchiveWithCleanup => {
                self.apply_archive(db, lookup, incarnation).await
            }
            _ => Err(Error::Conflict),
        }
    }

    async fn apply_purge(
        &self,
        db: &mut PgConnection,
        lookup: &str,
        incarnation: Uuid,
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
            purge::plan(
                db,
                project,
                lookup,
                incarnation,
                false,
                Some((&self.actor, self.ingress.command_id)),
            )
            .await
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
                receipt_body(db, result).await?,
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
    ) -> Result<TransactionWork<Terminal>, Error> {
        let Ingress {
            project,
            method,
            args,
            ..
        } = self.ingress;
        let plan = match archive::plan(db, project, lookup, incarnation).await {
            Ok(plan) => plan,
            Err(error) => return terminal(Err(error)),
        };
        if method == Method::ArchivePreview {
            return match archive::preview(db, project, &plan).await {
                Ok(result) => Ok(TransactionWork::new(Terminal::Success(
                    receipt_body(db, result).await?,
                ))),
                Err(error) => terminal(Err(error)),
            };
        }
        if let Err(error) = revision(args, plan.ticket.revision) {
            return terminal(Err(error));
        }
        match archive::apply(db, project, args, &plan).await {
            Ok((data, wake)) => {
                let mut audit = json!({});
                if let Some(reason) = data["reason"].as_str() {
                    audit["reason"] = json!(reason)
                }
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
            project,
            method,
            command_id,
            ..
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
            let verified: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.owner_proofs
                 WHERE challenge_id=$1 AND principal=$2 AND project_id=$3 AND action=$4 AND command_id=$5)",
            ).bind(proof).bind(&self.actor).bind(project).bind(method.name())
                .bind(command_id.parse::<Uuid>().map_err(|_| Error::InvalidInput)?)
                .fetch_one(db).await?;
            if !verified {
                return Err(Error::Unauthorized.into());
            }
        } else if method.owner_only() {
            return Err(failure("FORBIDDEN"));
        } else if !state.1 {
            return Err(failure("HUMAN_CHANNEL_REQUIRED"));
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
        let transaction = if let Err(error) = self.authorize(db).await {
            terminal(Err(error))?
        } else if method.queued() {
            return Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(json!({
                    "method":method.name(),"project_id":project,"args":args,
                    "command_id":command_id,"owner_proof_id":self.proof
                })),
            }));
        } else {
            let result = match method {
                Method::ArchiveSettings => archive::save_settings(db, project, args).await,
                Method::CleanupCancel | Method::CleanupRetry => {
                    archive::change_job(db, project, args, method == Method::CleanupRetry).await
                }
                _ => Err(Error::InvalidInput.into()),
            };
            match result {
                Ok(data) => {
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
                    tx
                }
                Err(error) => terminal(Err(error))?,
            }
        };
        Ok(TransactionWork {
            outcome: CommandOutcome::Complete(transaction.outcome),
            events: transaction.events,
            wake_jobs: transaction.wake_jobs,
            protected_refcount: transaction.protected_refcount,
        })
    }

    fn event(
        &self,
        id: &str,
        family: &str,
        kind: &str,
        revision: i64,
        payload: Value,
    ) -> EventDraft {
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(self.ingress.project.into()),
            entity_id: Some(id.into()),
            actor: self.actor.clone(),
            kind: kind.into(),
            entity_kind: Some(family.into()),
            entity_revision: Some(revision),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: self.proof,
            payload,
        }
    }
}

pub fn terminal(result: Result<Value, Fault>) -> Result<TransactionWork<Terminal>, Error> {
    Ok(TransactionWork::new(match result {
        Ok(data) => Terminal::Success(ReceiptBody::Inline(data)),
        Err(Fault::Rule(code, details)) => Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        },
        Err(Fault::Store(error)) => return Err(error),
    }))
}

async fn receipt_body(db: &mut PgConnection, data: Value) -> Result<ReceiptBody, Error> {
    let bytes = serde_json::to_vec(&data).map_err(|_| Error::InvalidInput)?;
    const PART: usize = 256 * 1024;
    if bytes.len() < PART / 2 {
        return Ok(ReceiptBody::Inline(data));
    }
    if bytes.len() > PART * 64 {
        return Err(Error::InvalidInput);
    }
    let id = Uuid::new_v4();
    let parts: Vec<&[u8]> = bytes.chunks(PART).collect();
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,sha256($3),$4)",
    )
    .bind(id)
    .bind(bytes.len() as i64)
    .bind(&bytes)
    .bind(parts.len() as i32)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
         SELECT $1,ordinal-1,part FROM unnest($2::bytea[]) WITH ORDINALITY AS parts(part,ordinal)",
    )
    .bind(id)
    .bind(parts)
    .execute(db)
    .await?;
    Ok(ReceiptBody::Payload(id))
}
