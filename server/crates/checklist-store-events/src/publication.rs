use super::{Error, EventDraft, Postgres, Transaction, publish_transaction};

/// All work that can access domain rows has finished. This is the only
/// allocator for live events. Commit order and event order are identical.
pub fn finish_transaction<'a>(
    tx: Transaction<'a, Postgres>,
    events: Vec<EventDraft>,
    wake_jobs: bool,
) -> impl std::future::Future<Output = Result<(), Error>> + Send + 'a {
    Box::pin(async move {
        publish_transaction(tx, events, wake_jobs)
            .await
            .map_err(|e| match e {
                PublishError::Database(db) => db.into(),
                PublishError::Rejected(reason) => reason,
            })
    })
}

/// Keep the original driver error for callers that own their database error mapping.
#[derive(Debug)]
pub enum PublishError {
    Database(sqlx::Error),
    Rejected(Error),
}

impl From<sqlx::Error> for PublishError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}
