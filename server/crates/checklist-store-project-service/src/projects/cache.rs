//! Cache projections on the admitted PostgreSQL primary.

use checklist_store_core::cache::Key;
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_projects::Fault;
use serde_json::{Value, json};

const INVALIDATION_ROWS: i64 = 512;

/// In-memory checkpoint for this cache only. Never exposed as a client cursor.
#[derive(Clone, Copy)]
pub struct CacheCheckpoint {
    epoch: i64,
    head: i64,
}

pub async fn cached_ticket(
    primary: &Primary,
    db: &mut sqlx::PgConnection,
    project: &str,
    field: &str,
    reference: &str,
) -> Result<Value, Fault> {
    checklist_store_projects::keys::check_ident(field, reference)?;
    let rows: Vec<(String, i64, Option<i64>)> = sqlx::query_as(
        "SELECT t.id::text,t.revision::bigint,s.revision::bigint FROM checklist.tickets t
             LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
             WHERE t.project_id=$1 AND (t.id=$2 OR t.key=$2)
             ORDER BY (t.id=$2) DESC LIMIT 2",
    )
    .bind(project)
    .bind(reference)
    .fetch_all(&mut *db)
    .await?;
    let (id, revision, status_revision) = rows
        .first()
        .ok_or_else(|| Fault::Rule("NOT_FOUND", json!({"field": field})))?;
    if rows.len() > 1 && id != reference {
        return Err(Fault::Rule("CONFLICT", json!({"field": field})));
    }
    let key = Key(
        primary.identity().incarnation,
        project.into(),
        id.clone(),
        *revision,
        *status_revision,
    );
    let cached = primary.cache().get(&key);
    let ticket = match cached.as_ref() {
        Some(record) => record.value.clone(),
        None => {
            let value = checklist_store_tickets::raw(db, project, id).await?;
            primary.cache().insert(key, &value);
            value
        }
    };
    let projection = checklist_store_tickets::projection(db, project, ticket).await?;
    drop(cached);
    Ok(projection)
}

pub async fn advance_cache(
    primary: &Primary,
    checkpoint: Option<CacheCheckpoint>,
) -> Result<CacheCheckpoint, Error> {
    let (mut tx, _) = primary.begin(Lane::Snapshot).await?;
    let (epoch, floor, head): (i64, i64, i64) = sqlx::query_as(
        "SELECT event_window_epoch,event_floor,event_head FROM checklist.installation",
    )
    .fetch_one(&mut *tx)
    .await?;
    let valid = checkpoint.filter(|old| {
        old.epoch == epoch
            && (floor..=head).contains(&old.head)
            && head - old.head <= INVALIDATION_ROWS
    });
    if let Some(old) = valid {
        let rows: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT seq,project_id::text,entity_id::text FROM checklist.events
                 WHERE seq>$1 AND seq<=$2 ORDER BY seq LIMIT $3",
        )
        .bind(old.head)
        .bind(head)
        .bind(INVALIDATION_ROWS)
        .fetch_all(&mut *tx)
        .await?;
        if rows.len() as i64 == head - old.head
            && rows
                .iter()
                .zip(old.head + 1..)
                .all(|(row, seq)| row.0 == seq)
        {
            primary.cache().invalidate(&rows);
        } else {
            primary.cache().flush();
        }
    } else {
        primary.cache().flush();
    }
    tx.commit().await?;
    Ok(CacheCheckpoint { epoch, head })
}
