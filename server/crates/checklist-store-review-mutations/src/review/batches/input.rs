use crate::review::DirectionProof;
use checklist_domain::authority::VerifiedFiles;
pub struct Context<'a> {
    pub files: &'a [Option<&'a VerifiedFiles>],
    pub direction: Option<&'a DirectionProof<'a>>,
}

use super::{
    PgConnection, Prepared, ReadError, Subject, TransactionWork, Value, apply_with_context,
};

pub async fn apply(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    apply_with_context(
        db,
        prepared,
        method,
        args,
        subject,
        Context {
            files: &[],
            direction: None,
        },
    )
    .await
}
