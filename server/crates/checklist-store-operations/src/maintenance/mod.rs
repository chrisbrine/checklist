//! Bounded maintenance queries and effects within the caller's transaction.

mod clear_candidate;
mod media_wait;
mod private;

pub use media_wait::{find_import_blocker, park_waiting_operation};
pub use private::{PrivateBinding, private_binding};

use checklist_store_core::Error;
use checklist_store_core::queues::{Job, enqueue_job};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

const SWEEP: &str = "ticket-retention-sweep";

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Sweep {
    pub project: Option<String>,
    pub ticket: Option<String>,
    pub preview: Option<String>,
    pub tickets_complete: bool,
}

impl Sweep {
    pub fn is_mid_project(&self) -> bool {
        self.project.is_some()
            && (self.ticket.is_some() || self.preview.is_some() || self.tickets_complete)
    }
}

pub struct SweepRecord {
    pub revision: Option<i64>,
    pub sweep: Sweep,
}

pub async fn automatic_clear(
    db: &mut PgConnection,
    after: &mut Option<(String, String)>,
) -> Result<bool, Error> {
    use checklist_object_recovery::cleanup::{self, Filter};
    let bookmark = after
        .as_ref()
        .map(|(project, task)| (project.as_str(), task.as_str()));
    let candidate = clear_candidate::automatic_candidate(db, bookmark)
        .await
        .map_err(|_| Error::RetentionUnproved)?;
    let Some((project, task, at)) = candidate else {
        *after = None;
        return Ok(false);
    };
    *after = Some((project.clone(), task.clone()));
    checklist_store_core::lock_project_work(db, &project).await?;
    let target = Uuid::new_v4();
    let filter = Filter {
        ticket_id: Some(task.clone()),
        kind: None,
        due_before: Some(at),
    };
    match cleanup::automatic(db, &project, &filter, target).await {
        Ok(_) => (),
        Err(cleanup::Error::ScheduleLimit) => return Ok(false),
        Err(_) => return Err(Error::RetentionUnproved),
    }
    let target = target.to_string();
    sqlx::query("UPDATE checklist.storage_jobs SET details=details || jsonb_build_object('automatic_ticket_id',$2::text)
                     WHERE id=$1 AND project_id=$3 AND kind='object_clear_schedule'")
            .bind(&target).bind(task).bind(&project).execute(&mut *db).await?;
    enqueue_job(
        db,
        &Job {
            kind: "object_clear_schedule",
            dedupe_key: &target,
            project_id: Some(&project),
            machine_id: None,
            target_id: &target,
            target_generation: None,
        },
    )
    .await?;
    Ok(true)
}

pub async fn newest_backup_proof(db: &mut PgConnection) -> Result<Option<i64>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT max(cleanup_proof_order)::bigint FROM checklist.cleanup_backup_generations",
    )
    .fetch_one(db)
    .await?)
}

pub async fn load_sweep_record(db: &mut PgConnection) -> Result<SweepRecord, Error> {
    let previous: Option<(i64, serde_json::Value)> = sqlx::query_as(
        "SELECT revision::bigint, details::jsonb
         FROM checklist.internal_receipts
         WHERE id=$1 AND family=$1",
    )
    .bind(SWEEP)
    .fetch_optional(&mut *db)
    .await?;
    match previous {
        Some((revision, details)) => Ok(SweepRecord {
            revision: Some(revision),
            sweep: serde_json::from_value(details).map_err(|_| Error::Conflict)?,
        }),
        None => Ok(SweepRecord {
            revision: None,
            sweep: Sweep::default(),
        }),
    }
}

pub async fn save_sweep(
    db: &mut PgConnection,
    mut next: Sweep,
    finished_project: Option<&str>,
) -> Result<i64, Error> {
    if let Some(project) = finished_project {
        next = Sweep {
            project: next_project(db, Some(project)).await?,
            ..Sweep::default()
        };
    }
    let details = serde_json::to_value(next).map_err(|_| Error::Conflict)?;
    let revision: i64 = sqlx::query_scalar(
        "INSERT INTO checklist.internal_receipts(id,family,revision,created_at,details)
             VALUES($1,$1,1,clock_timestamp(),$2)
             ON CONFLICT(id) DO UPDATE SET details=EXCLUDED.details,
                 revision=checklist.internal_receipts.revision+1
         RETURNING revision::bigint",
    )
    .bind(SWEEP)
    .bind(details)
    .fetch_one(db)
    .await?;
    Ok(revision)
}

pub async fn project_page(
    db: &mut sqlx::PgConnection,
    start: Option<&str>,
    inclusive: bool,
    limit: i64,
) -> Result<Vec<String>, Error> {
    if inclusive && let Some(first) = start {
        return Ok(sqlx::query_scalar(
            "SELECT id::text FROM checklist.projects
             WHERE id>=($1::text COLLATE \"C\")
             ORDER BY id COLLATE \"C\" LIMIT $2",
        )
        .bind(first)
        .bind(limit)
        .fetch_all(db)
        .await?);
    }
    Ok(sqlx::query_scalar(
        "SELECT id::text FROM checklist.projects
         WHERE $1::text IS NULL OR id>($1::text COLLATE \"C\")
         ORDER BY id COLLATE \"C\" LIMIT $2",
    )
    .bind(start)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

async fn next_project(
    db: &mut sqlx::PgConnection,
    after: Option<&str>,
) -> Result<Option<String>, Error> {
    Ok(project_page(db, after, false, 1).await?.into_iter().next())
}
