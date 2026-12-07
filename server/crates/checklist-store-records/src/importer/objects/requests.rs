use super::{Error, Result, observe};
use checklist_object_recovery::backups::move_requests::{self, MAX_RETRIES, MoveRequestError};

pub(super) async fn request<T>(
    step: &'static str,
    repeatable: bool,
    operation: impl AsyncFnMut() -> object_store::Result<T>,
) -> Result<T> {
    let failure = |error: &MoveRequestError| Error::ObjectStep {
        step,
        reason: error.reason,
        status: error.status,
        retries: error.retries,
    };
    move_requests::request(
        repeatable,
        |error| {
            observe(|stats| stats.s3_retries += 1);
            eprintln!(
                "{}; retry {}/{MAX_RETRIES}",
                failure(error),
                error.retries + 1
            );
        },
        operation,
    )
    .await
    .map_err(|error| failure(&error))
}
