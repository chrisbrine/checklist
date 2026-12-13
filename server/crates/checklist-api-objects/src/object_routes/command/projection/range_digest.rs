//! A lease for part of an object carries `chunk_sha256`, the digest of its
//! byte range. The range is hashed before the GET grant transaction, so a
//! failed backend read commits no grant and a replay signs the lease once.

use super::{Failure, ObjectCommands};
use checklist_object_operations::{
    backend::{self, Locator, ReadRange},
    reads::Lease,
    versions,
};
use checklist_store_core::Error;
use sqlx::PgConnection;

/// Whether the lease covers part of its object and still lacks a range digest.
fn needs_digest(lease: &Lease) -> bool {
    lease.chunk_sha256.is_none() && lease.length > 0 && lease.length < lease.size
}

/// The locator of the lease's exact object version, read without locks. The
/// grant transaction locks and rechecks the object.
async fn leased_locator(
    db: &mut PgConnection,
    project: &str,
    lease: &Lease,
) -> Result<Option<Locator>, Failure> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT bucket,object_key FROM checklist.objects
         WHERE id=$1 AND project_id=$2 AND ticket_id=$3 AND object_version=$4
           AND state='available' AND bucket_role='managed' AND provider_version IS NULL",
    )
    .bind(lease.object_id)
    .bind(project)
    .bind(&lease.attachment.task_id)
    .bind(lease.object_version)
    .fetch_optional(db)
    .await
    .map_err(Error::from)?;
    let locator = row
        .map(|(bucket, key)| Locator::new(&bucket, &key))
        .transpose();
    Ok(locator.map_err(versions::Error::from)?)
}

/// The digest of the leased range and the object it was read from.
pub(super) async fn range_digest(
    routes: &ObjectCommands,
    project: &str,
    lease: &Lease,
) -> Result<Option<(Locator, String)>, Failure> {
    if !needs_digest(lease) {
        return Ok(None);
    }
    let mut db = routes.transaction().await?;
    let locator = leased_locator(&mut db, project, lease).await?;
    db.commit().await.map_err(Error::from)?;
    // An unavailable object gets no grant; read_handle states the reason.
    let Some(locator) = locator else {
        return Ok(None);
    };
    let range = ReadRange::new(lease.offset, lease.offset + lease.length - 1)
        .map_err(versions::Error::from)?;
    let digest = routes
        .objects
        .maintenance()
        .range_sha256(&locator, range, lease.size)
        .await
        .map_err(versions::Error::from)?;
    Ok(Some((locator, digest)))
}

/// Bind the digest only to the object the grant was signed for. Otherwise the
/// grant rolls back and the replayable refusal lets a replay hash again.
pub(super) fn attach_digest(
    lease: &mut Lease,
    granted: &Locator,
    digest: Option<(Locator, String)>,
) -> Result<(), Failure> {
    if !needs_digest(lease) {
        return Ok(());
    }
    match digest {
        Some((hashed, sha256)) if hashed == *granted => {
            lease.chunk_sha256 = Some(sha256);
            Ok(())
        }
        _ => Err(versions::Error::Backend(backend::Error::Unverified).into()),
    }
}
