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
    if check_unchanged(db, (issuer, generation), host).await? {
        return Ok(());
    }
    apply_host_report(db, (issuer, generation), host).await
}

async fn check_unchanged(
    db: &mut PgConnection,
    (issuer, generation): (&str, i64),
    host: &MachineHost,
) -> Result<bool, Error> {
    // Keep any shared issuer lock acquired during authentication at the same strength.
    let machine = live_issuer(db, issuer, false).await?;
    if machine.kind != Audience::Machine.issuer_kind() || machine.generation != generation {
        return Err(Error::Unauthorized);
    }
    let row: Option<(Option<Uuid>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT m.physical_host_id, h.name, h.platform FROM checklist.identity_machines m
         LEFT JOIN checklist.roster_physical_hosts h ON h.computer_id = m.physical_host_id
         WHERE m.issuer_id = $1",
    )
    .bind(issuer)
    .fetch_optional(db)
    .await?;
    let (associated, name, platform) = row.ok_or(Error::Unauthorized)?;
    match (associated, name.as_deref(), platform.as_deref()) {
        (Some(id), _, _) if id != host.computer_id => Err(Error::Conflict),
        (Some(_), _, Some(stored)) if stored != host.platform.as_str() => Err(Error::Conflict),
        (Some(_), Some(stored), Some(_)) if stored == host.name => Ok(true),
        _ => Ok(false),
    }
}

async fn apply_host_report(
    db: &mut PgConnection,
    (issuer, generation): (&str, i64),
    host: &MachineHost,
) -> Result<(), Error> {
    let first = lock_association(db, issuer, host.computer_id).await?;
    let previous = lock_reported_host(db, host, first).await?;
    let renamed = previous.as_deref().is_some_and(|name| name != host.name);
    if renamed {
        sqlx::query("UPDATE checklist.roster_physical_hosts SET name=$2 WHERE computer_id=$1")
            .bind(host.computer_id)
            .bind(&host.name)
            .execute(&mut *db)
            .await?;
    }
    if first {
        sqlx::query(
            "UPDATE checklist.identity_machines SET physical_host_id=$2 WHERE issuer_id=$1",
        )
        .bind(issuer)
        .bind(host.computer_id)
        .execute(&mut *db)
        .await?;
    }
    if first || renamed {
        record_history(db, (issuer, generation), host, (first, previous)).await?;
        mark_semantic(db).await?;
    }
    Ok(())
}

async fn lock_association(db: &mut PgConnection, issuer: &str, id: Uuid) -> Result<bool, Error> {
    let sql = "SELECT physical_host_id FROM checklist.identity_machines WHERE issuer_id=$1 FOR NO KEY UPDATE";
    let associated = sqlx::query_scalar::<_, Option<Uuid>>(sql)
        .bind(issuer)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Unauthorized)?;
    match associated {
        Some(existing) if existing != id => Err(Error::Conflict),
        Some(_) => Ok(false),
        None => Ok(true),
    }
}

async fn lock_reported_host(
    db: &mut PgConnection,
    host: &MachineHost,
    first: bool,
) -> Result<Option<String>, Error> {
    let platform = host.platform.as_str();
    if first {
        let sql = "INSERT INTO checklist.roster_physical_hosts(computer_id, name, platform) VALUES ($1, $2, $3) ON CONFLICT (computer_id) DO NOTHING";
        if sqlx::query(sql)
            .bind(host.computer_id)
            .bind(&host.name)
            .bind(platform)
            .execute(&mut *db)
            .await?
            .rows_affected()
            == 1
        {
            return Ok(None);
        }
    }
    let sql = "SELECT name, platform FROM checklist.roster_physical_hosts WHERE computer_id=$1 FOR NO KEY UPDATE";
    let (name, stored): (String, String) = sqlx::query_as(sql)
        .bind(host.computer_id)
        .fetch_one(db)
        .await?;
    if stored != platform {
        return Err(Error::Conflict);
    }
    Ok(Some(name))
}

async fn record_history(
    db: &mut PgConnection,
    (issuer, generation): (&str, i64),
    host: &MachineHost,
    (first, previous): (bool, Option<String>),
) -> Result<(), Error> {
    let sql = "INSERT INTO checklist.roster_machine_host_history (issuer_id, machine_generation, computer_id, first_association, previous_name, name) VALUES ($1, $2, $3, $4, $5, $6)";
    sqlx::query(sql)
        .bind(issuer)
        .bind(generation)
        .bind(host.computer_id)
        .bind(first)
        .bind(previous)
        .bind(&host.name)
        .execute(db)
        .await?;
    Ok(())
}
