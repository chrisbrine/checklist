use super::{bytes, lock_corpus, lock_work, passes, purge, safe_ticket, ticket};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::Fault;
use checklist_store_retention_effects::{due_ticket, retire_exclusive_previews};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashSet;
use uuid::Uuid;

pub enum ClosedTurn {
    Skip,
    Keep(Value),
    Retained(Value),
    Applied {
        result: Value,
        events: Vec<EventDraft>,
        wake: bool,
    },
}

pub async fn closed_turn(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    incarnation: Uuid,
    inputs_ready: bool,
) -> Result<ClosedTurn, Error> {
    let Some(due) = due_ticket(db, project, task).await? else {
        return Ok(ClosedTurn::Skip);
    };
    if !inputs_ready {
        return record_refusal(db, project, task, "fenced_by_concurrent_write").await;
    }
    if due.done_evidence {
        close_done_evidence(db, project, task).await
    } else {
        purge_closed_ticket(db, project, task, incarnation).await
    }
}

async fn close_done_evidence(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<ClosedTurn, Error> {
    let DonePlan {
        task: current,
        settings_revision,
        objects,
    } = match plan_done_evidence(db, project, task).await {
        Ok(plan) => plan,
        Err(Fault::Rule(code, _)) => return record_refusal(db, project, task, code).await,
        Err(Fault::Store(error)) => return Err(error),
    };
    let details = json!({"task_revision":current.revision,"settings_revision":settings_revision,"cleanup_policy_version":2});
    let result =
        match bytes::enqueue(db, project, &current.id, "done_evidence", details, &objects).await {
            Ok(data) => data,
            Err(Fault::Store(error)) => return Err(error),
            Err(Fault::Rule(code, _)) => return Ok(ClosedTurn::Retained(retained(code))),
        };
    passes::record(db, project, task, "done_evidence", &result)
        .await
        .map_err(store_error)?;
    let wake = result["state"] == "queued";
    Ok(ClosedTurn::Applied {
        result,
        events: Vec::new(),
        wake,
    })
}

async fn purge_closed_ticket(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    incarnation: Uuid,
) -> Result<ClosedTurn, Error> {
    let plan = match purge::plan(db, project, task, incarnation, true, None).await {
        Ok(plan) => plan,
        Err(Fault::Rule(code, _)) => return record_refusal(db, project, task, code).await,
        Err(Fault::Store(error)) => return Err(error),
    };
    let (result, event, wake) =
        match purge::apply(db, project, &plan, "system:ticket_cleanup", None).await {
            Ok(outcome) => outcome,
            Err(Fault::Store(error)) => return Err(error),
            Err(Fault::Rule(code, _)) => return Ok(ClosedTurn::Retained(retained(code))),
        };
    passes::record(db, project, task, "purge", &result)
        .await
        .map_err(store_error)?;
    Ok(ClosedTurn::Applied {
        result,
        events: vec![event],
        wake,
    })
}

async fn record_refusal(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    reason: &'static str,
) -> Result<ClosedTurn, Error> {
    let outcome = retained(reason);
    passes::record(db, project, task, "keep", &outcome)
        .await
        .map_err(store_error)?;
    Ok(ClosedTurn::Keep(outcome))
}

fn retained(reason: &'static str) -> Value {
    json!({"state":"retained","reason":reason})
}

/// Retire a page of unapplied native previews whose ticket revision changed or
/// whose one-day lifetime elapsed. A retained source can keep an expired row.
/// The caller advances with the returned last inspected ID, including on a
/// page where all candidates were shared.
pub async fn retire_cleanup_previews(
    db: &mut PgConnection,
    project: &str,
    after: Option<&str>,
) -> Result<(usize, Option<String>), Error> {
    // The corpus fence covers both preview writes and ticket revision changes.
    let ready = lock_corpus(db).await?;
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
    .fetch_all(&mut *db)
    .await?;
    let Some(last) = candidates.last() else {
        return Ok((0, None));
    };
    if !ready {
        return Err(Error::Conflict);
    }
    lock_work(db, project).await?;
    let graph = purge::references(db, project, &candidates, None, &HashSet::new())
        .await
        .map_err(store_error)?;

    let ids: Vec<_> = candidates
        .iter()
        .filter(|row| row.is_exclusive(&graph.shared))
        .map(|row| row.id.as_str())
        .collect();
    if !ids.is_empty() {
        retire_exclusive_previews(db, project, &ids).await?;
    }
    Ok((ids.len(), Some(last.id.clone())))
}

struct DonePlan {
    task: super::Ticket,
    settings_revision: i64,
    objects: Vec<bytes::CleanupTarget>,
}

fn store_error(fault: Fault) -> Error {
    match fault {
        Fault::Store(error) => error,
        Fault::Rule(_, _) => Error::Conflict,
    }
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
