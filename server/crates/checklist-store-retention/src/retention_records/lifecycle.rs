mod previews;

pub use previews::{PreviewCheck, PreviewPage, preview_retire_candidates, retire_cleanup_previews};

use super::{bytes, passes, preview_refs, purge, safe_ticket, ticket};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::Fault;
use checklist_store_retention_effects::due_ticket;
use serde_json::{Value, json};
use sqlx::PgConnection;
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

/// The store-wide `preview_refs` and (for purges) receipt matches of a due
/// ticket, made at a snapshot before any fence. A closed turn under the fences
/// verifies unchanged rows and rereads only what can differ from this snapshot.
pub struct ClosedScan {
    pub done_evidence: bool,
    previews: Option<preview_refs::PreviewScan>,
    purge: Option<purge::PurgePrescan>,
}

/// Run at the caller's snapshot, before `closed_turn` takes any fence, so a
/// ticket that is not due takes none. `None` means the ticket is not due.
pub async fn closed_due(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<ClosedScan>, Error> {
    let Some(due) = due_ticket(db, project, task).await? else {
        return Ok(None);
    };
    if due.done_evidence {
        let previews = match prescan_done_evidence(db, project, task).await {
            Ok(scan) => scan,
            Err(Fault::Rule(..)) => None,
            Err(Fault::Store(error)) => return Err(error),
        };
        return Ok(Some(ClosedScan {
            done_evidence: true,
            previews,
            purge: None,
        }));
    }
    let purge = match purge::prescan(db, project, task).await {
        Ok(scan) => Some(scan),
        // Owned-row PURGE_LIMIT fails immediately under the fence before any
        // store-wide scan; receipt PURGE_LIMIT is returned as an overflow scan.
        Err(Fault::Rule(..)) => None,
        Err(Fault::Store(error)) => return Err(error),
    };
    Ok(Some(ClosedScan {
        done_evidence: false,
        previews: None,
        purge,
    }))
}

async fn prescan_done_evidence(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<preview_refs::PreviewScan>, Fault> {
    if !has_managed_available_objects(db, project, task).await? {
        return Ok(None);
    }
    Ok(Some(
        purge::prescan_ticket_previews(db, project, task, false).await?,
    ))
}

/// `scan` is what `closed_due` returned at the caller's earlier snapshot.
pub async fn closed_turn(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    incarnation: Uuid,
    inputs_ready: bool,
    scan: &ClosedScan,
) -> Result<ClosedTurn, Error> {
    let Some(due) = due_ticket(db, project, task).await? else {
        return Ok(ClosedTurn::Skip);
    };
    if scan.done_evidence && !due.done_evidence {
        return Ok(ClosedTurn::Skip);
    }
    if !inputs_ready {
        return record_refusal(db, project, task, "fenced_by_concurrent_write").await;
    }
    if due.done_evidence {
        close_done_evidence(db, project, task, scan.previews.as_ref()).await
    } else {
        purge_closed_ticket(db, project, task, incarnation, scan.purge.as_ref()).await
    }
}

async fn close_done_evidence(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    earlier: Option<&preview_refs::PreviewScan>,
) -> Result<ClosedTurn, Error> {
    let plan = match plan_done_evidence(db, project, task, earlier).await {
        Ok(plan) => plan,
        Err(Fault::Rule(code, _)) => return record_refusal(db, project, task, code).await,
        Err(Fault::Store(error)) => return Err(error),
    };
    let details = json!({"task_revision":plan.task.revision,"settings_revision":plan.settings_revision,"cleanup_policy_version":2});
    let (id, objects) = (&plan.task.id, &plan.objects);
    let result = match bytes::enqueue(db, project, id, "done_evidence", details, objects).await {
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
    earlier: Option<&purge::PurgePrescan>,
) -> Result<ClosedTurn, Error> {
    let sweep = purge::Caller::Sweep(earlier);
    let plan = match purge::plan(db, project, task, incarnation, sweep).await {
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

async fn has_managed_available_objects(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<bool, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.objects
          WHERE project_id=$1 AND ticket_id=$2 AND bucket_role='managed' AND state='available')",
    )
    .bind(project)
    .bind(task)
    .fetch_one(&mut *db)
    .await?)
}

async fn plan_done_evidence(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    earlier: Option<&preview_refs::PreviewScan>,
) -> Result<DonePlan, Fault> {
    let task = ticket(db, project, task).await?;
    safe_ticket(db, project, &task, true).await?;
    let settings_revision: i64 =
        sqlx::query_scalar("SELECT settings_revision::bigint FROM checklist.projects WHERE id=$1")
            .bind(project)
            .fetch_one(&mut *db)
            .await?;
    let objects = if has_managed_available_objects(db, project, &task.id).await? {
        let own = purge::exclusive(db, project, &task.id, earlier).await?;
        let scope = bytes::ByteScope::Ticket(Some(&own));
        bytes::inventory(db, project, &task.id, scope, (None, None), earlier).await?
    } else {
        Vec::new()
    };
    Ok(DonePlan {
        task,
        settings_revision,
        objects,
    })
}
