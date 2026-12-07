use checklist_domain::identity::MachineHost;
use checklist_store_core::Error;
use sqlx::PgConnection;

/// Link the newly paired issuer to its owner-approved roster identity.
pub(super) async fn record(
    db: &mut PgConnection,
    issuer: &str,
    host: &MachineHost,
) -> Result<(), Error> {
    let changed = sqlx::query(
        "WITH paired_host AS (
            INSERT INTO checklist.roster_physical_hosts AS existing(computer_id,name,platform)
            VALUES ($2,$3,$4)
            ON CONFLICT (computer_id) DO UPDATE SET name=excluded.name
            WHERE existing.platform=excluded.platform
            RETURNING computer_id
         )
         UPDATE checklist.identity_machines m SET physical_host_id=paired_host.computer_id
         FROM paired_host WHERE m.issuer_id=$1",
    )
    .bind(issuer)
    .bind(host.computer_id)
    .bind(&host.name)
    .bind(host.platform.as_str())
    .execute(db)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}
