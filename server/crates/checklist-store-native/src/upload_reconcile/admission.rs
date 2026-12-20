//! Write admission for the reconcile turn (CL-784 review). Every transaction the turn opens
//! passes the request drives' write admission on the service's own verified primary, so a
//! fenced, read-only, importing or unpromoted store, a changed server or incarnation, or a
//! blocked primary writes nothing; the next turn tries again. The one write outside these
//! transactions is a dispatch's one-shot copy fence, whose trigger checks the same admission
//! and the upload's incarnation before Garage can receive a copy.

use super::{RECONCILE_GRACE_SECONDS, TURN_BYTES, TURN_UPLOADS, reconcile};
use checklist_object_operations::backend::Maintenance;
use checklist_store_core::{Error, Lane, Primary};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

/// Why one upload's settlement stopped.
pub(super) enum Refused {
    /// Write admission refused: the rest of the turn writes nothing.
    Admission(Error),
    /// This upload's own refusal; the turn goes on with the next upload.
    Upload(Error),
}

/// Open a write transaction under the admission fence, after the identity and mode checks.
pub(super) async fn admit(primary: &Primary) -> Result<Transaction<'static, Postgres>, Refused> {
    let (db, _) = primary
        .begin(Lane::Write)
        .await
        .map_err(Refused::Admission)?;
    Ok(db)
}

/// Settle the interrupted upload commits that no request drives any more, oldest first.
/// Returns how many this turn settled and the refusals to log. One refused upload does not
/// hold back the others; a refused admission ends the turn.
pub async fn turn(maintenance: &Maintenance, primary: &Primary) -> (usize, Vec<Error>) {
    let candidates = match candidates(primary).await {
        Ok(candidates) => candidates,
        Err(Refused::Admission(error) | Refused::Upload(error)) => return (0, vec![error]),
    };
    let (mut settled, mut refused, mut read) = (0, Vec::new(), 0);
    for (upload, project) in candidates {
        match reconcile(maintenance, primary, upload, &project).await {
            Ok((done, bytes)) => (settled, read) = (settled + usize::from(done), read + bytes),
            Err(Refused::Upload(error)) => refused.push(error),
            Err(Refused::Admission(error)) => {
                refused.push(error);
                break;
            }
        }
        if read >= TURN_BYTES {
            break;
        }
    }
    (settled, refused)
}

async fn candidates(primary: &Primary) -> Result<Vec<(Uuid, String)>, Refused> {
    let mut db = admit(primary).await?;
    let found = sqlx::query_as(include_str!("candidates.sql"))
        .bind(RECONCILE_GRACE_SECONDS)
        .bind(TURN_UPLOADS)
        .fetch_all(&mut *db)
        .await
        .map_err(|error| Refused::Upload(error.into()))?;
    db.commit()
        .await
        .map_err(|error| Refused::Upload(error.into()))?;
    Ok(found)
}
