//! Runtime-injected review-gate hooks for human approval requests (CL-1016).

use checklist_store_admission::{DirectionProof, TransactionWork};
use checklist_store_identity::owner::VerifiedOwner;
use checklist_store_projects::{Fault, ReadError};
use futures_util::future::BoxFuture;
use serde_json::Value;
use sqlx::PgConnection;

/// Context for applying an owner's answer through a review human gate (CL-1016).
pub struct HumanAnswerInput<'a> {
    pub project: &'a str,
    pub request: &'a str,
    pub response: &'a str,
    pub owner: &'a VerifiedOwner,
    pub store: &'a DirectionProof<'a>,
    pub args: &'a Value,
}

/// Runtime-injected review-gate hooks for human approval requests (CL-1016).
pub trait HumanGate: Send + Sync {
    fn bind<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: &'a str,
        request: &'a str,
        review: &'a str,
    ) -> BoxFuture<'a, Result<(), ReadError>>;

    fn cancel<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: &'a str,
        request: &'a str,
    ) -> BoxFuture<'a, Result<(), ReadError>>;

    fn apply_answer<'a>(
        &'a self,
        db: &'a mut PgConnection,
        input: HumanAnswerInput<'a>,
    ) -> BoxFuture<'a, Result<TransactionWork<Value>, ReadError>>;
}

/// Prepared evidence for the exact approval target.
pub struct ApprovalContext<'a> {
    pub store: &'a DirectionProof<'a>,
    pub inspected: Option<InspectedAttachment<'a>>,
    pub gate: &'a dyn HumanGate,
}

/// Internal proof from the trusted exact-object preparation path.
pub struct InspectedAttachment<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub attachment: &'a str,
    pub digest: &'a [u8],
}

pub(super) fn review_fault(error: ReadError) -> Fault {
    match error {
        ReadError::Rule(code, details) => Fault::Rule(code, details),
        ReadError::Auth(error) => Fault::Store(error.into()),
    }
}
