//! Work authority entry points with signed owner and authenticated worker attribution.

use crate::{admission::TransactionWork, identity::VerifiedOwner, projects::ReadError};
use checklist_store_authority as work;
use serde_json::Value;
use sqlx::PgConnection;

pub use checklist_store_authority::{
    ClosureBasis, FrozenClaim, NativeClosure, Prepared, WorkProofs, attempt_history,
    implementation_contributors, prepare, prepare_closure, prepare_frozen_batch, reconcile_closure,
};

/// Supply an agent from authenticated command admission, or the signed owner
/// proof from the owner route. Neither is parsed from the work arguments.
pub enum Subject<'a> {
    Agent {
        session: &'a str,
        principal: &'a str,
        generation: i64,
    },
    Owner(&'a VerifiedOwner),
}

impl<'a> Subject<'a> {
    pub(crate) fn attribution(&self) -> work::Subject<'a> {
        match *self {
            Self::Agent {
                session,
                principal,
                generation,
            } => work::Subject::Agent {
                session,
                principal,
                generation,
            },
            Self::Owner(owner) => work::Subject::Owner {
                principal: owner.principal(),
                proof: owner.proof_id(),
            },
        }
    }
}

pub async fn apply<'a>(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    proof: impl Into<WorkProofs<'a>>,
) -> Result<TransactionWork<Value>, ReadError> {
    let mut work = work::apply(db, prepared, method, args, subject.attribution(), proof).await?;
    crate::native_handoff::project_checkpoint(db, method, &mut work.outcome).await?;
    checklist_store_communication::messages::deliver_transfer_notice(db, work).await
}

pub async fn rotate_replayed_claim(
    db: &mut PgConnection,
    project: &str,
    attempt: &str,
    subject: &Subject<'_>,
) -> Result<Option<String>, ReadError> {
    work::rotate_replayed_claim(db, project, attempt, &subject.attribution()).await
}
