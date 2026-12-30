mod deletion;
pub mod effects;
mod fence;
mod rework_keys;
mod scans;
pub mod warning_dispatch;

pub use crate::media_authoring::scope as live_scope;
use checklist_store_admission::queues::{Lease, lock_lease, require_live_lease};
use checklist_store_admission::{
    Access, AdmissionStore, Authorize, Caller, OperationRun, Scope, Terminal, TransactionWork,
    body_for_storage, check_caller,
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_events::EventDraft;
use checklist_store_media_authoring::{Admission, Fault};
use checklist_store_media_decisions as engine;
use engine::{DeletionContext, DeletionStep, Method, PreparedDeletionPlan, ReceiptScan};
use ring::hmac;
use scans::ReceiptScans;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct DecisionContext<'a> {
    pub primary: &'a Primary,
    pub admission: &'a AdmissionStore,
    pub key: &'a hmac::Key,
    pub key_version: i32,
    scans: &'a ReceiptScans,
}

pub struct DeletionRun<'a, P> {
    pub caller: Caller<'a>,
    pub scope: Scope<'a>,
    pub run: &'a OperationRun,
    pub lease: &'a Lease,
    pub policy: &'a P,
}

impl DecisionContext<'_> {
    fn binding(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        proof: Option<Uuid>,
    ) -> Result<Admission, Error> {
        crate::media_authoring::binding(
            caller,
            scope,
            proof,
            self.primary.identity().incarnation,
            self.key_version,
            self.key,
        )
    }
}

pub struct PreparedDeletion {
    command_id: String,
    proof: Option<Uuid>,
    binding: Value,
    intent: checklist_store_admission::CommandDigest,
    plan: Option<Result<PreparedDeletionPlan, Fault>>,
    receipts: Arc<ReceiptScan>,
    elapsed: f64,
}

impl PreparedDeletion {
    pub fn import_blockers(&self) -> Vec<&str> {
        self.plan
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map_or_else(Vec::new, engine::import_blockers)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeletionProgress {
    Committed,
    Waiting(&'static str),
    Finished,
}

fn operation_intent(
    run: &OperationRun,
    method: Method,
) -> Result<(&Value, &str, Option<Uuid>), Error> {
    let checklist_store_admission::ReceiptBody::Inline(intent) = &run.intent else {
        return Err(Error::Conflict);
    };
    if intent["method"] != method.name()
        && !(method == Method::RoundDelete && intent.get("method").is_none())
    {
        return Err(Error::Conflict);
    }
    let proof =
        serde_json::from_value(intent["owner_proof_id"].clone()).map_err(|_| Error::Conflict)?;
    Ok((
        &intent["args"],
        intent["command_id"].as_str().ok_or(Error::Conflict)?,
        proof,
    ))
}

pub async fn terminal(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    result: Result<Value, Fault>,
) -> Result<TransactionWork<Terminal>, Error> {
    use checklist_store_admission::ReceiptBody;
    let data = match result {
        Ok(data) => data,
        Err(Fault::Rule(code, details)) => {
            return Ok(TransactionWork::new(Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(details)),
            }));
        }
        Err(Fault::Auth(error)) => return Err(error.into()),
    };
    let mut tx = TransactionWork::new(Terminal::Success(body_for_storage(db, &data).await?));
    let id = args["round_id"]
        .as_str()
        .or(data["round_id"].as_str())
        .or(data["id"].as_str())
        .unwrap_or(project);
    tx.events.push(EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.into()),
        entity_id: Some(id.into()),
        actor: auth.principal.clone(),
        kind: method.name().into(),
        entity_kind: Some(
            if args["round_id"].is_string() || method == Method::RoundSuccessor {
                "media_round"
            } else {
                "media_review_context"
            }
            .into(),
        ),
        entity_revision: (method != Method::RoundDelete)
            .then(|| data["revision"].as_i64())
            .flatten(),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: auth.proof,
        payload: json!({}),
    });
    tx.wake_jobs = method == Method::RoundDelete && data["cleanup_state"] == "pending";
    Ok(tx)
}

pub async fn authorize(
    db: &mut PgConnection,
    auth: &Admission,
    method: Method,
    project: &str,
    command_id: &str,
) -> Result<(), Fault> {
    let state: (bool, bool) = sqlx::query_as(
        "SELECT archived,agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1",
    )
    .bind(project)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    if state.0 {
        return Err(Fault::rule("PROJECT_ARCHIVED"));
    }
    if let Some(proof) = auth.proof {
        let verified: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.owner_proofs WHERE challenge_id=$1 AND principal=$2
             AND project_id=$3 AND action=$4 AND command_id=$5)",
        ).bind(proof).bind(&auth.principal).bind(project).bind(method.name())
            .bind(command_id.parse::<Uuid>().map_err(|_| Error::InvalidInput)?).fetch_one(db).await?;
        if !auth.owner || !method.owner() || !verified {
            return Err(Error::Unauthorized.into());
        }
    } else if auth.owner || !method.worker() {
        return Err(Fault::rule("FORBIDDEN"));
    } else if method.setting() && !state.1 {
        return Err(Fault::rule("HUMAN_CHANNEL_REQUIRED"));
    }
    Ok(())
}

mod access;
pub use access::MediaDecisions;
mod execution;

mod access_effects;
