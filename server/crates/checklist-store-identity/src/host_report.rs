use crate::pairing::live_issuer;
use checklist_domain::identity::{Audience, MachineHost};
use checklist_store_core::{Error, mark_semantic};
use sqlx::PgConnection;
use uuid::Uuid;

/// Record display metadata after the caller proves this machine generation.
/// Run inside the same transaction as the authenticated connection.
pub async fn report_machine_host(
    db: &mut PgConnection,
    issuer: &str,
    generation: i64,
    host: &MachineHost,
) -> Result<(), Error> {
    host.validate().map_err(|_| Error::InvalidInput)?;
    let first_association = authorize_association(db, issuer, generation, host.computer_id).await?;
    let previous_name = lock_reported_host(db, host, first_association).await?;
    let name_changed = previous_name
        .as_deref()
        .is_some_and(|name| name != host.name);
    if name_changed {
        sqlx::query("UPDATE checklist.roster_physical_hosts SET name=$2 WHERE computer_id=$1")
            .bind(host.computer_id)
            .bind(&host.name)
            .execute(&mut *db)
            .await?;
    }
    if first_association {
        sqlx::query(
            "UPDATE checklist.identity_machines SET physical_host_id=$2 WHERE issuer_id=$1",
        )
        .bind(issuer)
        .bind(host.computer_id)
        .execute(&mut *db)
        .await?;
    }
    if first_association || name_changed {
        record_history(
            db,
            issuer,
            generation,
            host,
            first_association,
            previous_name,
        )
        .await?;
        mark_semantic(db).await?;
    }
    Ok(())
}

async fn authorize_association(
    db: &mut PgConnection,
    issuer: &str,
    generation: i64,
    computer_id: Uuid,
) -> Result<bool, Error> {
    // Keep any shared issuer lock acquired during authentication at the same strength.
    let machine = live_issuer(db, issuer, false).await?;
    if machine.kind != Audience::Machine.issuer_kind() || machine.generation != generation {
        return Err(Error::Unauthorized);
    }
    let association: Option<Uuid> = sqlx::query_scalar(
        "SELECT physical_host_id FROM checklist.identity_machines
         WHERE issuer_id=$1 FOR NO KEY UPDATE",
    )
    .bind(issuer)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    match association {
        Some(associated) if associated != computer_id => Err(Error::Conflict),
        Some(_) => Ok(false),
        None => Ok(true),
    }
}

async fn lock_reported_host(
    db: &mut PgConnection,
    host: &MachineHost,
    first_association: bool,
) -> Result<Option<String>, Error> {
    let platform = host.platform.as_str();
    if first_association {
        let insert = sqlx::query(
            "INSERT INTO checklist.roster_physical_hosts(computer_id, name, platform)
             VALUES ($1, $2, $3) ON CONFLICT (computer_id) DO NOTHING",
        )
        .bind(host.computer_id)
        .bind(&host.name)
        .bind(platform)
        .execute(&mut *db)
        .await?;
        if insert.rows_affected() == 1 {
            return Ok(None);
        }
    }
    let (name, stored_platform): (String, String) = sqlx::query_as(
        "SELECT name, platform FROM checklist.roster_physical_hosts
         WHERE computer_id=$1 FOR NO KEY UPDATE",
    )
    .bind(host.computer_id)
    .fetch_one(db)
    .await?;
    if stored_platform != platform {
        return Err(Error::Conflict);
    }
    Ok(Some(name))
}

async fn record_history(
    db: &mut PgConnection,
    issuer: &str,
    generation: i64,
    host: &MachineHost,
    first_association: bool,
    previous_name: Option<String>,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.roster_machine_host_history
         (issuer_id, machine_generation, computer_id, first_association, previous_name, name)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(issuer)
    .bind(generation)
    .bind(host.computer_id)
    .bind(first_association)
    .bind(previous_name)
    .bind(&host.name)
    .execute(db)
    .await?;
    Ok(())
}
