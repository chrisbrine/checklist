//! Compatibility routes for review commands and signed owner responses.
pub mod batches;

use crate::{Store, admission::TransactionWork, authority::Subject, identity::VerifiedOwner};
use checklist_store_projects::ReadError;
use checklist_store_review_mutations::review as service;
use serde_json::Value;
use sqlx::PgConnection;

pub use checklist_store_review_batches::source_selections;
pub(crate) use service::Archives;
pub use service::{
    Prepared, Report, bind_human_gate, prepare, report_input, request_view, source_workflow,
};

pub(crate) fn direction_proof(store: &Store) -> service::DirectionProof<'_> {
    service::DirectionProof {
        identity: store.identity,
        admission_key: &store.admission_key,
    }
}

pub async fn apply(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    service::apply(db, prepared, method, args, subject.attribution()).await
}

pub async fn apply_with_store(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    store: &Store,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    service::apply_with_store(
        db,
        prepared,
        method,
        args,
        subject.attribution(),
        &direction_proof(store),
    )
    .await
}

pub(crate) async fn complete_under_fence_with_archives(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    subject: &Subject<'_>,
    store: &Store,
    archives: &Archives,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    service::complete_under_fence_with_archives(
        db,
        project,
        args,
        &subject.attribution(),
        &direction_proof(store),
        archives,
    )
    .await
}

pub async fn mint_direction_cursor(
    store: &Store,
    db: &mut PgConnection,
    p: &str,
    task: &str,
    subject: &Subject<'_>,
) -> std::result::Result<String, ReadError> {
    service::mint_direction_cursor(&direction_proof(store), db, p, task, &subject.attribution())
        .await
}

pub(crate) async fn owner_direction_cursor(
    store: &Store,
    db: &mut PgConnection,
    p: &str,
    task: &str,
    principal: &str,
) -> std::result::Result<String, ReadError> {
    service::owner_direction_cursor(&direction_proof(store), db, p, task, principal).await
}

pub async fn validate_claim_target(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<(), ReadError> {
    service::validate_claim_target(db, p, args, &subject.attribution()).await
}

pub(crate) async fn validate_claim_target_with_archives(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
    archives: &Archives,
) -> std::result::Result<(), ReadError> {
    service::validate_claim_target_with_archives(db, p, args, &subject.attribution(), archives)
        .await
}

pub(crate) async fn validate_takeover_target(
    db: &mut PgConnection,
    project: &str,
    attempt: &str,
    subject: &Subject<'_>,
    archives: &Archives,
) -> std::result::Result<(), ReadError> {
    service::validate_takeover_target(db, project, attempt, &subject.attribution(), archives).await
}

pub async fn prepare_review(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    service::prepare_review(db, p, args, &subject.attribution()).await
}

pub(crate) async fn prepare_review_with_archives(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    subject: &Subject<'_>,
    archives: &Archives,
) -> std::result::Result<Value, ReadError> {
    service::prepare_review_with_archives(db, p, args, &subject.attribution(), archives).await
}

pub async fn context(
    db: &mut PgConnection,
    project_id: &str,
    request: &str,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    service::context(db, project_id, request, args, &subject.attribution()).await
}

pub(crate) async fn context_with_archives(
    db: &mut PgConnection,
    p: &str,
    request: &str,
    args: &Value,
    subject: &Subject<'_>,
    archives: &Archives,
) -> std::result::Result<Value, ReadError> {
    service::context_with_archives(db, p, request, args, &subject.attribution(), archives).await
}

pub async fn pin_review_requirements(
    db: &mut PgConnection,
    p: &str,
    attempt: &str,
    subject: &Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    service::pin_review_requirements(db, p, attempt, &subject.attribution()).await
}

pub async fn attach_uploaded_report(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: Subject<'_>,
    upload: uuid::Uuid,
) -> Result<TransactionWork<Value>, ReadError> {
    service::attach_uploaded_report(db, prepared, args, subject.attribution(), upload).await
}

pub async fn apply_human_answer(
    db: &mut PgConnection,
    p: &str,
    human: &str,
    response: &str,
    proof: &VerifiedOwner,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    service::apply_human_answer(db, p, human, response, proof).await
}
