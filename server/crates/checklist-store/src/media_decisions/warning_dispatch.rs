use super::{
    Fault, Record, TerminalMediaNotes, array,
    terminal::{JOB_KIND, PAGE_SIZE, Trigger},
};
use crate::{
    Error, Store,
    base::Lane,
    communication::TerminalNotes,
    events::{EventDraft, finish_transaction},
    queues::{FailureDisposition, Lease, WorkerLane, finish_lease, lock_lease},
};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) struct Warning<'a> {
    pub project: &'a str,
    pub round: &'a str,
    pub task: &'a str,
    pub trigger: Option<&'a str>,
    pub body: &'a str,
    pub fence: Option<&'a Value>,
}

pub(super) async fn dispatch_recipient(
    db: &mut PgConnection,
    notes: &impl TerminalMediaNotes,
    warning: Warning<'_>,
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    let Warning {
        project,
        round,
        task,
        trigger,
        body,
        fence,
    } = warning;
    let id = Digest::canonical(&(round, trigger, task))
        .map_err(Error::from)?
        .to_string();
    let inserted = sqlx::query(
        "INSERT INTO checklist.internal_receipts
            (id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES($1,$2,'media_terminal_warning_recipient',1,$3,'pending',clock_timestamp(),
                jsonb_build_object('task_id',$4::text))
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(&id)
    .bind(project)
    .bind(round)
    .bind(task)
    .execute(&mut *db)
    .await?;
    if inserted.rows_affected() == 0 {
        return Ok(());
    }
    let retained: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.tickets WHERE project_id=$1 AND id=$2 AND NOT purged)",
    )
    .bind(project)
    .bind(task)
    .fetch_one(&mut *db)
    .await?;
    let message = if retained {
        let work = notes.append(db, project, task, body, fence).await?;
        events.extend(work.events);
        Some(work.outcome)
    } else {
        None
    };
    sqlx::query(
        "UPDATE checklist.internal_receipts SET state=$2,revision=revision+1,
           details=details::jsonb || jsonb_strip_nulls(jsonb_build_object('message_id',$3::text))
         WHERE id=$1",
    )
    .bind(id)
    .bind(if message.is_some() {
        "complete"
    } else {
        "retired"
    })
    .bind(message)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) fn legacy_warnings(round: &Record) -> &[Value] {
    let warnings = array(&round.body["done_task_warnings"]);
    if warnings.is_empty() {
        std::slice::from_ref(&round.body["done_task_warning"])
    } else {
        warnings
    }
}

fn media_error(error: Fault) -> Error {
    match error {
        Fault::Auth(error) => error.into(),
        Fault::Rule(..) => Error::Conflict,
    }
}

impl Store {
    pub async fn terminal_media_turn(&self, owner: Uuid) -> Result<(), Error> {
        self.terminal_media_turn_with(owner, &TerminalNotes).await
    }

    pub async fn terminal_media_turn_with(
        &self,
        owner: Uuid,
        notes: &impl TerminalMediaNotes,
    ) -> Result<(), Error> {
        let lane = WorkerLane {
            kind: JOB_KIND,
            machine_id: None,
            owner,
        };
        let Some(lease) = self.claim_jobs(&lane, 1).await?.into_iter().next() else {
            return Ok(());
        };
        let result = self.dispatch_terminal_media(&lease, notes).await;
        if let Err(error) = &result
            && !matches!(error, Error::LeaseLost)
        {
            self.fail_job(&lease, error.code(), FailureDisposition::SafeRetry)
                .await?;
        }
        result
    }

    async fn dispatch_terminal_media(
        &self,
        lease: &Lease,
        notes: &impl TerminalMediaNotes,
    ) -> Result<(), Error> {
        let (mut db, _) = self.begin(Lane::Write).await?;
        let (project, family, cutoff, plan): (String, String, time::OffsetDateTime, Value) = sqlx::query_as(
            "SELECT project_id::text,family,created_at,details::jsonb FROM checklist.internal_receipts
             WHERE id=$1 AND family IN ('media_terminal_trigger','media_terminal_warning_page')",
        )
        .bind(&lease.target_id)
        .fetch_one(&mut *db)
        .await?;
        crate::projects::lock_project_work(&mut db, &project).await?;
        let job = lock_lease(&mut db, self.identity(), lease).await?;
        if job.project_id.as_deref() != Some(&project) || job.target_id != lease.target_id {
            return Err(Error::Conflict);
        }
        if family == "media_terminal_trigger" {
            let mut trigger: Trigger = serde_json::from_value(plan).map_err(|_| Error::Conflict)?;
            let (events, complete) = trigger
                .step(&mut db, &project, cutoff, notes, &lease.target_id)
                .await
                .map_err(media_error)?;
            sqlx::query(
                "UPDATE checklist.internal_receipts SET state=$2,revision=revision+1,details=$3
                 WHERE id=$1",
            )
            .bind(&lease.target_id)
            .bind(if complete { "complete" } else { "pending" })
            .bind(json!(trigger))
            .execute(&mut *db)
            .await?;
            if complete {
                finish_lease(&mut db, lease).await?;
            } else {
                let released = sqlx::query(
                    "UPDATE checklist.worker_jobs SET state='ready',lease_owner=NULL,lease_until=NULL,
                        available_at=clock_timestamp(),attempt_count=0,last_error_code=NULL
                     WHERE id=$1 AND lease_epoch=$2 AND lease_until>clock_timestamp()",
                ).bind(lease.id).bind(lease.epoch).execute(&mut *db).await?;
                if released.rows_affected() != 1 {
                    return Err(Error::LeaseLost);
                }
            }
            return finish_transaction(db, events, !complete).await;
        }
        let body = plan["body"].as_str().ok_or(Error::Conflict)?;
        let id = plan["recipients"]
            .as_array()
            .filter(|records| records.len() <= PAGE_SIZE as usize)
            .ok_or(Error::Conflict)?;
        let ids = id
            .iter()
            .map(|item| item.as_str().ok_or(Error::Conflict))
            .collect::<Result<Vec<_>, _>>()?;
        let pending: Vec<(String, Value)> = sqlx::query_as(
            "SELECT id::text,details::jsonb FROM checklist.internal_receipts
             WHERE project_id=$1 AND id=ANY($2::text[]) AND family='media_terminal_warning_recipient'
               AND state='pending' ORDER BY details->>'task_id' FOR UPDATE",
        ).bind(&project).bind(ids).fetch_all(&mut *db).await?;
        let mut events = Vec::new();
        for (record, target) in pending {
            let task = target["task_id"].as_str().ok_or(Error::Conflict)?;
            let retained: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.tickets WHERE project_id=$1 AND id=$2 AND NOT purged)",
            ).bind(&project).bind(task).fetch_one(&mut *db).await?;
            let message = if retained {
                let work = notes
                    .append(
                        &mut db,
                        &project,
                        task,
                        body,
                        target.get("fence").filter(|value| value.is_object()),
                    )
                    .await
                    .map_err(media_error)?;
                events.extend(work.events);
                Some(work.outcome)
            } else {
                None
            };
            sqlx::query(
                "UPDATE checklist.internal_receipts SET state=$2,revision=revision+1,
                    details=jsonb_strip_nulls((details::jsonb - 'fence') || jsonb_build_object('message_id',$3::text))
                 WHERE id=$1",
            ).bind(record).bind(if message.is_some() { "complete" } else { "retired" })
             .bind(message).execute(&mut *db).await?;
        }
        sqlx::query(
            "UPDATE checklist.internal_receipts SET state='complete',revision=revision+1,
                details=details::jsonb - 'body' WHERE id=$1",
        )
        .bind(&lease.target_id)
        .execute(&mut *db)
        .await?;
        finish_lease(&mut db, lease).await?;
        finish_transaction(db, events, true).await
    }
}
