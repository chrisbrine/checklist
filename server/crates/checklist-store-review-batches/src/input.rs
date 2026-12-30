use super::{PgConnection, Prepared, ReadError, Subject, TransactionWork, Value, apply_with_context};
use checklist_domain::authority::VerifiedFiles;
use checklist_store_review_mutations::review::DirectionProof;

#[derive(Default)]
pub struct Context<'a> {
    pub files: &'a [Option<&'a VerifiedFiles>],
    pub direction: Option<&'a DirectionProof<'a>>,
}

pub async fn apply(
    db: &mut PgConnection, prepared: &Prepared, method: &str, args: &Value, subject: Subject<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    apply_with_context(db, prepared, method, args, subject, Context::default()).await
}
