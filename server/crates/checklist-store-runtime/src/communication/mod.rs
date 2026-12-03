//! Communication compatibility with verified facade inputs.
mod messages;
use crate::admission::{CommandOutcome, TransactionWork};
use crate::{
    Error, Store,
    identity::{Subject, VerifiedOwner},
    projects::ReadError,
};
use checklist_store_communication_service::communication as service;
use checklist_store_review_mutations::review::DirectionProof;
pub(crate) use messages::TerminalNotes;
pub use messages::{ProtectedMessage, append_protected, pickup};
use serde_json::Value;
use serde_json::value::RawValue;
pub use service::{
    Designation, InboxBudget, InspectedAttachment, ReceivedPage, ReceivedQuery, canonical_content,
};
pub(crate) use service::{InboxSelection, owner_note_destination};
use sqlx::PgConnection;

pub(crate) struct ApprovalContext<'a> {
    pub store: &'a Store,
    pub inspected: Option<InspectedAttachment<'a>>,
    pub archives: crate::review::Archives,
}

pub enum Author<'a> {
    Worker(&'a str),
    DesignatedWorker(&'a Subject),
    Owner(&'a VerifiedOwner),
}

fn subject_snapshot(subject: &Subject) -> checklist_store_identity::CredentialIdentity {
    checklist_store_identity::CredentialIdentity {
        audience: subject.audience(),
        id: subject.issuer_id().into(),
        principal: subject.principal().into(),
        generation: subject.generation(),
        epoch: subject.authority_epoch(),
    }
}

pub fn pickup_actions(method: &'static str) -> [crate::identity::AgentAction; 3] {
    checklist_store_routing::routing::PICKUP_ROLES.map(|role| crate::identity::AgentAction {
        method,
        capability: method,
        role,
        permission: if method == "session_inbox" {
            checklist_domain::identity::Permission::Read
        } else {
            checklist_domain::identity::Permission::Write
        },
    })
}

pub async fn apply(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    author: Author<'_>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    apply_with_approval(db, method, project, args, author, None).await
}

pub(crate) async fn apply_with_approval(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    author: Author<'_>,
    approval: Option<&ApprovalContext<'_>>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let subject;
    let author = match author {
        Author::Worker(session) => service::Author::Worker(session),
        Author::DesignatedWorker(original) => {
            subject = subject_snapshot(original);
            service::Author::DesignatedWorker(&subject)
        }
        Author::Owner(owner) => service::Author::Owner(owner),
    };
    let direction = approval.map(|approval| DirectionProof {
        identity: approval.store.identity,
        admission_key: &approval.store.admission_key,
    });
    let prepared = approval
        .zip(direction.as_ref())
        .map(|(approval, direction)| service::ApprovalContext {
            store: direction,
            archives: approval.archives.clone(),
            inspected: approval
                .inspected
                .as_ref()
                .map(|proof| InspectedAttachment {
                    project: proof.project,
                    task: proof.task,
                    attachment: proof.attachment,
                    digest: proof.digest,
                }),
        });
    service::apply_with_approval(db, method, project, args, author, prepared.as_ref()).await
}

pub async fn set_owner(
    db: &mut PgConnection,
    args: &Value,
    owner: &VerifiedOwner,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    service::set_owner(db, args, owner).await
}

pub async fn current_designation(
    db: &mut PgConnection,
    caller: &Subject,
) -> Result<Option<Designation>, ReadError> {
    service::current_designation(db, &subject_snapshot(caller)).await
}

pub async fn delivery_list(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    task: Option<&str>,
    triage: Option<&str>,
    caller: &Subject,
) -> Result<Value, ReadError> {
    service::delivery_list(db, project, id, task, triage, &subject_snapshot(caller)).await
}

pub async fn inbox(
    db: &mut PgConnection,
    caller: &Subject,
    explicit_project: Option<&str>,
    eligible_projects: &[String],
    designated: bool,
    native_recovery: Vec<Value>,
) -> Result<Box<RawValue>, ReadError> {
    service::inbox(
        db,
        &subject_snapshot(caller),
        explicit_project,
        eligible_projects,
        designated,
        native_recovery,
    )
    .await
}

pub(crate) async fn bounded_inbox(
    db: &mut PgConnection,
    caller: &Subject,
    selection: InboxSelection<'_>,
    budget: InboxBudget,
) -> Result<Box<RawValue>, ReadError> {
    service::bounded_inbox(db, &subject_snapshot(caller), selection, budget).await
}

pub async fn received(
    db: &mut PgConnection,
    owner: &Subject,
    query: ReceivedQuery<'_>,
    cursor_key: &[u8],
) -> Result<ReceivedPage, ReadError> {
    service::received(db, &subject_snapshot(owner), query, cursor_key).await
}

pub async fn received_body<P>(
    db: &mut PgConnection,
    owner: &Subject,
    session: &str,
    project: &str,
    message: &str,
    reserve: impl FnOnce(usize) -> Option<P>,
) -> Result<(String, P), ReadError> {
    service::received_body(
        db,
        &subject_snapshot(owner),
        session,
        project,
        message,
        reserve,
    )
    .await
}

pub async fn request_get(
    db: &mut PgConnection,
    caller: &Subject,
    project: &str,
    request: &str,
) -> Result<Value, ReadError> {
    service::request_get(db, &subject_snapshot(caller), project, request).await
}
