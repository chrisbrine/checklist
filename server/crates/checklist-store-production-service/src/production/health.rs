use checklist_store_activity_service::activity::observe_activity_health;
use checklist_store_core::AuthError;
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::health::due_health_targets;
use checklist_store_projects::ReadError;
use time::OffsetDateTime;

use checklist_store_operations::health::Health;

pub async fn observe_due_health(primary: &Primary) -> Result<(), Error> {
    let (mut tx, _) = primary.begin(Lane::Snapshot).await?;
    let due = due_health_targets(&mut tx).await?;
    tx.commit().await?;
    for (project, task) in due {
        match observe_activity_health(primary, &Health, &project, &task, OffsetDateTime::now_utc())
            .await
        {
            Ok(_) | Err(ReadError::Auth(AuthError::Store(Error::NotFound))) => (),
            Err(ReadError::Auth(error)) => return Err(error.into()),
            Err(ReadError::Rule(_, _)) => return Err(Error::Conflict),
        }
    }
    Ok(())
}
