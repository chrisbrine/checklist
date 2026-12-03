//! Compatibility routes for review batch commands.
use super::direction_proof;
use crate::{admission::TransactionWork, authority::Subject};
use checklist_domain::authority::VerifiedFiles;
use checklist_store_projects::ReadError;
use checklist_store_review_mutations::review::batches as service;
use serde_json::Value;
use sqlx::PgConnection;

pub use service::{Prepared, owner_projection, prepare, prepare_with_files, redact_claims};

pub async fn apply(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    service::apply(db, prepared, method, args, subject.attribution()).await
}

pub struct Context<'a> {
    pub files: &'a [Option<&'a VerifiedFiles>],
    pub store: Option<&'a crate::Store>,
}

pub async fn apply_with_context(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    context: Context<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    let Context { files, store } = context;
    let proof = store.map(direction_proof);
    let context = service::Context {
        files,
        direction: proof.as_ref(),
    };
    service::apply_with_context(db, prepared, method, args, subject.attribution(), context).await
}

pub async fn read(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    service::read(db, project, method, args, subject.attribution()).await
}

pub(crate) async fn read_with_archives(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    archives: &super::Archives,
) -> std::result::Result<Value, ReadError> {
    service::read_with_archives(db, project, method, args, subject.attribution(), archives).await
}

pub async fn replay_claims(
    db: &mut PgConnection,
    project: &str,
    value: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    service::replay_claims(db, project, value, &subject.attribution()).await
}
