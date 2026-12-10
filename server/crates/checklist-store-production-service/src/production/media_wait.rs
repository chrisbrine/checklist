use checklist_store_admission::queues::{Lease, lock_lease};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::maintenance::{find_import_blocker, park_waiting_operation};
use uuid::Uuid;

/// Wait on one exact still-active member of the prepared deletion. Its
/// settlement will cause another pass to prepare the remaining dependencies.
pub async fn park_media_import(
    primary: &Primary,
    project: &str,
    lease: &Lease,
    imports: &[&str],
) -> Result<bool, Error> {
    if imports.is_empty() {
        return Ok(false);
    }
    let operation = Uuid::parse_str(&lease.target_id).map_err(|_| Error::LeaseLost)?;
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    let blocker = find_import_blocker(&mut tx, project, imports).await?;
    let Some(blocker) = blocker else {
        return Ok(false);
    };
    let job = lock_lease(&mut tx, primary.identity(), lease).await?;
    if job.kind != "operation"
        || job.project_id.as_deref() != Some(project)
        || job.target_id != lease.target_id
    {
        return Err(Error::LeaseLost);
    }
    park_waiting_operation(
        &mut tx,
        operation,
        project,
        &blocker,
        lease.id(),
        lease.epoch(),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}
