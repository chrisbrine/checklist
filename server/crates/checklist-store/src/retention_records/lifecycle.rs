use super::{
    bytes, lock_corpus, lock_plan_inputs, lock_removal, lock_work, passes, purge, safe_ticket,
    ticket,
};
use crate::{
    Error, Store,
    base::{Lane, mark_semantic},
    events::finish_transaction,
    projects::Fault,
};
use checklist_domain::retention_records::ClosedPolicy;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::HashSet;

pub async fn closed_policy(db: &mut PgConnection, project: &str) -> Result<ClosedPolicy, Error> {
    let (closed_days, closed_purge_enabled, done_evidence_enabled) = sqlx::query_as(
        "SELECT closed_days,closed_purge_enabled,done_evidence_enabled FROM checklist.projects WHERE id=$1",
    ).bind(project).fetch_optional(db).await?.ok_or(Error::NotFound)?;
    Ok(ClosedPolicy {
        closed_days,
        closed_purge_enabled,
        done_evidence_enabled,
    })
}

/// Invoke after the guarded settings revision write, with the project work
/// fence already held. Ordinary project edits retain the existing values.
pub async fn save_closed_policy(
    db: &mut PgConnection,
    project: &str,
    policy: ClosedPolicy,
) -> Result<(), Error> {
    if !policy.is_valid() {
        return Err(Error::InvalidInput);
    }
    sqlx::query(
        "UPDATE checklist.projects SET closed_days=$2,closed_purge_enabled=$3,done_evidence_enabled=$4 WHERE id=$1",
    ).bind(project).bind(policy.closed_days).bind(policy.closed_purge_enabled)
        .bind(policy.done_evidence_enabled).execute(&mut *db).await?;
    sqlx::query("UPDATE checklist.project_cleanup_heads SET planning='{}' WHERE project_id=$1")
        .bind(project)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "UPDATE checklist.objects o SET retain_until=t.closed_at+($2*interval '24 hours')
         FROM checklist.tickets t WHERE (t.project_id,t.id)=(o.project_id,o.ticket_id)
            AND t.project_id=$1 AND t.closed_at IS NOT NULL AND NOT t.purged
            AND o.bucket_role='managed' AND o.state='available'",
    )
    .bind(project)
    .bind(policy.closed_days)
    .execute(db)
    .await?;
    Ok(())
}

/// Recalculate recoverable object timing in the same transaction that closes
/// or reopens a ticket. 3I invokes this after status and closed_at are set.
pub async fn ticket_status_changed(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.objects o SET retain_until=t.closed_at+(p.closed_days*interval '24 hours')
         FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
         WHERE (t.project_id,t.id)=(o.project_id,o.ticket_id) AND t.project_id=$1 AND t.id=$2
           AND NOT t.purged AND o.bucket_role='managed' AND o.state='available'",
    ).bind(project).bind(task).execute(&mut *db).await?;
    // Preserve the ordinary sweep cursor. The durable queue carries the
    // latest exact wake, including when a prior wake is already leased.
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         SELECT gen_random_uuid(),'closed_evidence',gen_random_uuid()::text,$1,$2,'ready',clock_timestamp()
           FROM checklist.tickets t JOIN checklist.statuses s ON (t.project_id,t.status_id)=(s.project_id,s.id)
           JOIN checklist.projects p ON p.id=t.project_id
           WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged AND p.done_evidence_enabled
             AND s.category IN ('done','completed')",
    ).bind(project).bind(task).execute(db).await?;
    Ok(())
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
pub struct DueTicket {
    pub id: String,
    pub done_evidence: bool,
}

/// Cursor used by the existing project round. Failed or held tickets never
/// prevent the caller from scanning the next page.
pub async fn due_tickets(
    store: &Store,
    project: &str,
    after: Option<&str>,
) -> Result<Vec<DueTicket>, Error> {
    let (mut tx, _) = store.begin(Lane::Snapshot).await?;
    let found = sqlx::query_as::<_, DueTicket>(include_str!("due.sql"))
        .bind(project)
        .bind(after)
        .bind(Option::<&str>::None)
        .bind(32_i64)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(found)
}

/// Retire a page of unapplied native previews whose ticket revision changed or
/// whose one-day lifetime elapsed. A retained source can keep an expired row.
/// The caller advances with the returned last inspected ID, including on a
/// page where all candidates were shared.
pub async fn retire_cleanup_previews(
    store: &Store,
    project: &str,
    after: Option<&str>,
) -> Result<(usize, Option<String>), Error> {
    let (mut write, _) = store.begin(Lane::Write).await?;
    // The corpus fence covers both preview writes and ticket revision changes.
    let ready = lock_corpus(&mut write).await?;
    let candidates = sqlx::query_as::<_, purge::Owned>(
        "SELECT 'cleanup_preview'::text AS family,p.id::text,p.preview_id::text AS alias,
                checklist.epic_reference_source_id('cleanup_previews','record',jsonb_build_object('id',p.id))::text AS source_id,
                ''::text AS hash
         FROM checklist.cleanup_previews p
         LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(p.project_id,p.task_id)
         WHERE p.project_id=$1 AND p.id>($2::text COLLATE \"C\")
           AND NOT p.historical AND p.applied_job_id IS NULL
           AND (t.id IS NULL OR t.revision<>p.task_revision OR p.created_at<statement_timestamp()-interval '24 hours')
         ORDER BY p.id LIMIT 32",
    )
    .bind(project)
    .bind(after.unwrap_or_default())
    .fetch_all(&mut *write)
    .await?;
    let Some(last) = candidates.last() else {
        write.commit().await?;
        return Ok((0, None));
    };
    if !ready {
        return Err(Error::Conflict);
    }
    lock_work(&mut write, project).await?;
    let graph = purge::references(&mut write, project, &candidates, None, &HashSet::new())
        .await
        .map_err(store_error)?;

    let ids: Vec<_> = candidates
        .iter()
        .filter(|row| row.is_exclusive(&graph.shared))
        .map(|row| row.id.as_str())
        .collect();
    if !ids.is_empty() {
        let payloads = super::preview_payloads::remove_previews(&mut write, project, &ids).await?;
        super::preview_payloads::discard_unowned(&mut write, &payloads).await?;
        mark_semantic(&mut write).await?;
    }
    write.commit().await?;
    Ok((ids.len(), Some(last.id.clone())))
}

struct DonePlan {
    task: super::Ticket,
    settings_revision: i64,
    objects: Vec<bytes::CleanupTarget>,
}

/// Run one exact due ticket. Stale/no-longer-eligible and permanently held
/// tickets return a bounded outcome. No external effect occurs in this turn.
pub async fn closed_turn(store: &Store, project: &str, task: &str) -> Result<Value, Error> {
    closed_turn_bound(store, project, task, None).await
}

pub(crate) async fn closed_turn_bound(
    store: &Store, project: &str, task: &str, lease: Option<&crate::queues::Lease>,
) -> Result<Value, Error> {
    let (mut db, _) = store.begin(Lane::Write).await?;
    // Upload publication holds the shared project removal fence.
    lock_removal(&mut db, project).await?;
    let ready = lock_plan_inputs(&mut db, project).await?;
    if let Some(lease) = lease {
        let job = crate::queues::lock_lease(&mut db, store.identity(), lease).await?;
        if job.kind != "closed_evidence" || job.project_id.as_deref() != Some(project) || job.target_id != task {
            return Err(Error::LeaseLost);
        }
    }
    let Some(due) = due_ticket(&mut db, project, task).await? else {
        db.commit().await?;
        return Ok(json!({"state":"skipped"}));
    };
    if !ready {
        return record_refusal(db, project, task, "fenced_by_concurrent_write", lease).await;
    }
    let (action, result, events, wake) = if due.done_evidence {
        let DonePlan {
            task: current,
            settings_revision,
            objects,
        } = match plan_done_evidence(&mut db, project, task).await {
            Ok(plan) => plan,
            Err(Fault::Rule(code, _)) => return record_refusal(db, project, task, code, lease).await,
            Err(Fault::Store(error)) => return Err(error),
        };
        let details = json!({"task_revision":current.revision,"settings_revision":settings_revision,"cleanup_policy_version":2});
        let receipt = match bytes::enqueue(
            &mut db,
            project,
            &current.id,
            "done_evidence",
            details,
            &objects,
        )
        .await
        {
            Ok(data) => data,
            Err(Fault::Store(error)) => return Err(error),
            Err(Fault::Rule(code, _)) => return Ok(json!({"state":"retained","reason":code})),
        };
        let wake = receipt["state"] == "queued";
        ("done_evidence", receipt, Vec::new(), wake)
    } else {
        let plan = match purge::plan(
            &mut db,
            project,
            task,
            store.identity().incarnation,
            true,
            None,
        )
        .await
        {
            Ok(plan) => plan,
            Err(Fault::Rule(code, _)) => return record_refusal(db, project, task, code, lease).await,
            Err(Fault::Store(error)) => return Err(error),
        };
        match purge::apply(&mut db, project, &plan, "system:ticket_cleanup", None).await {
            Ok((data, event, wake)) => ("purge", data, vec![event], wake),
            Err(Fault::Store(error)) => return Err(error),
            Err(Fault::Rule(code, _)) => return Ok(json!({"state":"retained","reason":code})),
        }
    };
    passes::record(&mut db, project, task, action, &result)
        .await
        .map_err(store_error)?;
    mark_semantic(&mut db).await?;
    if let Some(lease) = lease {
        crate::queues::require_live_lease(&mut db, lease).await?;
    }
    finish_transaction(db, events, wake).await?;
    Ok(result)
}

async fn record_refusal(
    mut tx: Transaction<'_, Postgres>,
    project: &str,
    task: &str,
    reason: &str,
    lease: Option<&crate::queues::Lease>,
) -> Result<Value, Error> {
    let outcome = json!({"state":"retained","reason":reason});
    passes::record(&mut tx, project, task, "keep", &outcome)
        .await
        .map_err(store_error)?;
    if let Some(lease) = lease {
        crate::queues::require_live_lease(&mut tx, lease).await?;
    }
    tx.commit().await?;
    Ok(outcome)
}

fn store_error(fault: Fault) -> Error {
    match fault {
        Fault::Store(error) => error,
        Fault::Rule(_, _) => Error::Conflict,
    }
}

async fn due_ticket(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<DueTicket>, sqlx::Error> {
    sqlx::query_as::<_, DueTicket>(include_str!("due.sql"))
        .bind(project)
        .bind(Option::<&str>::None)
        .bind(Some(task))
        .bind(1_i64)
        .fetch_optional(db)
        .await
}

async fn plan_done_evidence(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<DonePlan, Fault> {
    let task = ticket(db, project, task).await?;
    safe_ticket(db, project, &task, true).await?;
    let settings_revision: i64 =
        sqlx::query_scalar("SELECT settings_revision::bigint FROM checklist.projects WHERE id=$1")
            .bind(project)
            .fetch_one(&mut *db)
            .await?;
    let own = purge::exclusive(db, project, &task.id).await?;
    let objects = bytes::inventory(
        db,
        project,
        &task.id,
        bytes::ByteScope::Ticket(Some(&own)),
        None,
        None,
    )
    .await?;
    Ok(DonePlan {
        task,
        settings_revision,
        objects,
    })
}
