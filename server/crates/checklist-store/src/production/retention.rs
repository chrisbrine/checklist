use crate::{
    Error, Store,
    base::Lane,
    queues::{FailureDisposition, Job, WorkerLane, enqueue_job, lock_lease},
    retention_records::{closed_turn, closed_turn_bound, due_tickets, retire_cleanup_previews},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const SWEEP: &str = "ticket-retention-sweep";
const CLOSED_EVIDENCE: &str = "closed_evidence";

pub fn recheck_retention_object<'db>(
    db: &'db mut sqlx::PgConnection,
    receipt: &'db str,
    item: &'db checklist_objects::cleanup::ExactItem,
    own: Option<Uuid>,
) -> futures_util::future::BoxFuture<
    'db,
    Result<Option<&'static str>, checklist_objects::cleanup::Error>,
> {
    Box::pin(async move {
        use checklist_objects::cleanup::Error as ObjectError;
        let project = &item.project_id;
        let object = item.object_id;
        let result = match item.cause.as_str() {
            "media_round_delete" => {
                crate::media_decisions::recheck_round_item(db, project, receipt, object, own).await
            }
            "archive" | "archive_cleanup" => {
                crate::retention_records::recheck_exact_item(
                    db, project, receipt, object, own, true,
                )
                .await
            }
            _ => {
                crate::retention_records::recheck_exact_item(
                    db, project, receipt, object, own, false,
                )
                .await
            }
        };
        match result {
            Ok(_) => Ok(None),
            Err(Error::CleanupBackupRequired) => Ok(Some("backup_required")),
            Err(Error::NotFound | Error::RetentionUnproved) => Ok(Some("eligibility_changed")),
            Err(_) => Err(ObjectError::Unproved),
        }
    })
}

#[derive(Default, Deserialize, Serialize)]
struct Sweep {
    project: Option<String>,
    ticket: Option<String>,
    preview: Option<String>,
    tickets_complete: bool,
}

impl Store {
    pub async fn automatic_clear_turn(
        &self,
        after: &mut Option<(String, String)>,
    ) -> Result<(), Error> {
        use checklist_objects::cleanup::{self, Filter};
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let bookmark = after
            .as_ref()
            .map(|(project, task)| (project.as_str(), task.as_str()));
        let candidate = cleanup::automatic_candidate(&mut tx, bookmark)
            .await
            .map_err(|_| Error::RetentionUnproved)?;
        let Some((project, task, at)) = candidate else {
            *after = None;
            return Ok(());
        };
        *after = Some((project.clone(), task.clone()));
        crate::projects::lock_project_work(&mut tx, &project).await?;
        let target = Uuid::new_v4();
        let filter = Filter {
            ticket_id: Some(task.clone()),
            kind: None,
            due_before: Some(at),
        };
        match cleanup::automatic(&mut tx, &project, &filter, target).await {
            Ok(_) => (),
            Err(cleanup::Error::ScheduleLimit) => return Ok(()),
            Err(_) => return Err(Error::RetentionUnproved),
        }
        let target = target.to_string();
        sqlx::query("UPDATE checklist.storage_jobs SET details=details || jsonb_build_object('automatic_ticket_id',$2::text)
                     WHERE id=$1 AND project_id=$3 AND kind='object_clear_schedule'")
            .bind(&target).bind(task).bind(&project).execute(&mut *tx).await?;
        enqueue_job(
            &mut tx,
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
        tx.commit().await?;
        Ok(())
    }

    pub async fn rearm_backup_waiters(&self) -> Result<(), Error> {
        let (mut db, _) = self.begin(Lane::Snapshot).await?;
        let newest: Option<i64> = sqlx::query_scalar(
            "SELECT max(cleanup_proof_order)::bigint FROM checklist.cleanup_backup_generations",
        )
        .fetch_one(&mut *db)
        .await?;
        db.commit().await?;
        if let Some(newest) = newest {
            crate::retention_records::requeue_backup_waiters(self, newest, 16).await?;
        }
        Ok(())
    }

    /// One exact close wake. Slow or held tickets leave room for other jobs.
    pub async fn closed_evidence_turn(&self, owner: Uuid) -> Result<(), Error> {
        let lane = WorkerLane {
            kind: CLOSED_EVIDENCE,
            machine_id: None,
            owner,
        };
        let Some(lease) = self.claim_jobs(&lane, 1).await?.into_iter().next() else {
            return Ok(());
        };
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let job = lock_lease(&mut tx, self.identity(), &lease).await?;
        tx.commit().await?;
        let project = job.project_id.ok_or(Error::Conflict)?;
        match closed_turn_bound(self, &project, &job.target_id, Some(&lease)).await {
            Ok(_) => self.complete_job(&lease).await,
            Err(Error::LeaseLost) => Err(Error::LeaseLost),
            Err(error) => {
                self.fail_job(&lease, error.code(), FailureDisposition::SafeRetry)
                    .await?;
                Err(error)
            }
        }
    }

    /// Run four due tickets or one stale-preview page. Persist the last
    /// inspected position so a retained item does not starve later projects.
    pub async fn retention_scan_turn(&self) -> Result<(), Error> {
        let (mut read, _) = self.begin(Lane::Snapshot).await?;
        let previous: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT details::jsonb FROM checklist.internal_receipts WHERE id=$1 AND family=$1",
        )
        .bind(SWEEP)
        .fetch_optional(&mut *read)
        .await?;
        let mut next: Sweep = previous
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| Error::Conflict)?
            .unwrap_or_default();
        if next.project.is_none() {
            next.project = next_project(&mut read, None).await?;
        }
        let Some(project) = next.project.clone() else {
            return Ok(());
        };
        read.commit().await?;
        let mut failure = None;
        let finished_project = if !next.tickets_complete {
            let due = due_tickets(self, &project, next.ticket.as_deref()).await?;
            next.tickets_complete = due.len() <= 4;
            for ticket in due.into_iter().take(4) {
                if let Err(error) = closed_turn(self, &project, &ticket.id).await {
                    failure = Some(error);
                }
                next.ticket = Some(ticket.id);
            }
            false
        } else {
            next.preview =
                match retire_cleanup_previews(self, &project, next.preview.as_deref()).await {
                    Ok((_, cursor)) => cursor,
                    Err(error) => {
                        failure = Some(error);
                        None
                    }
                };
            next.preview.is_none()
        };
        let (mut write, _) = self.begin(Lane::Write).await?;
        if finished_project {
            next = Sweep {
                project: next_project(&mut write, Some(&project)).await?,
                ..Sweep::default()
            };
        }
        let details = serde_json::to_value(next).map_err(|_| Error::Conflict)?;
        sqlx::query(
            "INSERT INTO checklist.internal_receipts(id,family,revision,created_at,details)
             VALUES($1,$1,1,clock_timestamp(),$2)
             ON CONFLICT(id) DO UPDATE SET details=EXCLUDED.details,
                 revision=checklist.internal_receipts.revision+1",
        )
        .bind(SWEEP)
        .bind(details)
        .execute(&mut *write)
        .await?;
        write.commit().await?;
        failure.map_or(Ok(()), Err)
    }
}

async fn next_project(
    db: &mut sqlx::PgConnection,
    after: Option<&str>,
) -> Result<Option<String>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT id::text FROM checklist.projects
         WHERE $1::text IS NULL OR id>($1::text COLLATE \"C\")
         ORDER BY id COLLATE \"C\" LIMIT 1",
    )
    .bind(after)
    .fetch_optional(db)
    .await?)
}
