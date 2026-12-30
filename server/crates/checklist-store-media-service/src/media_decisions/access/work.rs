use super::{MediaDecisions, caller};
use super::super::live_scope;
use checklist_store_admission::{CommandOutcome, ReceiptBody, TransactionWork};
use checklist_store_core::Error;
use checklist_store_identity_access::{CommandFuture, Subject, VerifiedOwner};
use checklist_store_media_decisions::Method;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct Work {
    pub(super) service: MediaDecisions,
    pub(super) method: Method,
    pub(super) subject: Arc<Subject>,
    pub(super) project: String,
    pub(super) args: Value,
    pub(super) command_id: String,
}

impl Work {
    pub(super) fn run(
        self,
        db: &mut PgConnection,
        owner: Option<VerifiedOwner>,
    ) -> CommandFuture<'_> {
        Box::pin(run_decision_work(self, db, owner))
    }
}

async fn run_decision_work(
    work: Work,
    db: &mut PgConnection,
    owner: Option<VerifiedOwner>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let caller = caller(&work.subject);
    let scope = live_scope(db, caller, &work.project).await?;
    let proof = owner.as_ref().map(VerifiedOwner::proof_id);
    let auth = work.service.binding(caller, scope, proof)?;
    if matches!(work.method, Method::RoundDelete | Method::RoundSuccessor) {
        return Ok(TransactionWork::new(CommandOutcome::Queue {
            intent: ReceiptBody::Inline(json!({
                "args": work.args,
                "owner_proof_id": proof,
                "command_id": work.command_id,
                "method": work.method.name()
            })),
        }));
    }
    super::super::rework_keys::apply_rework(
        db,
        (&work.project, work.method, &work.args, &work.command_id),
        (owner.as_ref(), &auth, work.service.hooks),
    )
    .await
}

pub(super) async fn receipt_body(
    db: &mut PgConnection,
    project: &str,
    command: &str,
    payload: Uuid,
    subject: &Subject,
) -> Result<Value, Error> {
    sqlx::query("SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE")
        .bind(project)
        .fetch_one(&mut *db)
        .await?;
    live_scope(db, caller(subject), project).await?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.commands WHERE project_id=$1 AND principal=$2
            AND command_id=$3 AND state='succeeded' AND payload_id=$4 AND (replay_until>clock_timestamp() OR protected_refcount>0))",
    )
    .bind(project)
    .bind(subject.principal())
    .bind(command)
    .bind(payload)
    .fetch_one(&mut *db)
    .await?;
    if !live {
        return Err(Error::ResultExpired);
    }
    checklist_store_admission::read_receipt_payload(db, payload).await
}
