//! Meaningful change deltas for `work_checkpoint` (CL-644) and `work_resume` (CL-645).

use super::{MAX_RAW_FETCH, RAW_MULTIPLIER, classify, queries, scope};
use crate::activity::Window;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Baseline checkpoint/attempt anchor for excluding the caller's own baseline event.
#[derive(Clone, Copy, Debug)]
struct DeltaBaseline<'a> {
    since_at: &'a str,
    checkpoint_id: Option<&'a str>,
    attempt_id: Option<&'a str>,
}

/// Attach `meaningful_changes` to a `work_checkpoint` reply's `changes_since_prior` block.
pub async fn attach_checkpoint_changes(
    db: &mut PgConnection,
    project: &str,
    outcome: &mut Value,
    caller_session: &str,
    caller_generation: i64,
) -> Result<(), ReadError> {
    let Some(tid) = outcome["task_id"].as_str().map(str::to_owned) else {
        return Ok(());
    };
    let prior_at = outcome["changes_since_prior"]["prior_checkpoint_at"]
        .as_str()
        .map(str::to_owned);
    let prior_cp = outcome["changes_since_prior"]["prior_checkpoint_id"]
        .as_str()
        .map(str::to_owned);
    let attempt_id = outcome["attempt_id"].as_str().map(str::to_owned);
    let Some(since) = prior_at.as_deref() else {
        if let Some(changes) = outcome["changes_since_prior"].as_object_mut() {
            changes.insert("meaningful_changes".into(), json!([]));
        }
        return Ok(());
    };
    let baseline = DeltaBaseline {
        since_at: since,
        checkpoint_id: prior_cp.as_deref(),
        attempt_id: attempt_id.as_deref(),
    };
    let delta =
        summarize_task_changes_since(db, project, &tid, baseline, (caller_session, caller_generation), 15)
            .await?;
    if let Some(changes) = outcome["changes_since_prior"].as_object_mut() {
        if delta["has_changes"] == true {
            changes.insert("has_changes".into(), json!(true));
        }
        changes.insert("meaningful_changes".into(), delta["meaningful_changes"].clone());
    }
    Ok(())
}

/// Summarize meaningful changes for a ticket `work_resume` reply using its `changed_inputs` anchor.
pub async fn summarize_resume_changes(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
    resume_reply: &Value,
    caller: (&str, i64),
) -> Result<Value, ReadError> {
    let Some(since) = resume_reply["changed_inputs"]["since_at"].as_str() else {
        return Ok(classify::summarize_delta(&[]));
    };
    let baseline = DeltaBaseline {
        since_at: since,
        checkpoint_id: resume_reply["changed_inputs"]["since_checkpoint_id"].as_str(),
        attempt_id: resume_reply["holder"]["current"]["attempt_id"].as_str(),
    };
    summarize_task_changes_since(db, project, task_id, baseline, caller, 20).await
}

/// Summarize meaningful changes on one ticket since `baseline.since_at` (excluding baseline self-events).
async fn summarize_task_changes_since(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
    baseline: DeltaBaseline<'_>,
    (caller_session, caller_generation): (&str, i64),
    limit: i64,
) -> Result<Value, ReadError> {
    let window = Window::read(db).await?;
    let Some((min_bound, max_bound)) =
        checklist_store_events::event_time_bounds(db, 0, window.head).await?
    else {
        return Ok(classify::summarize_delta(&[]));
    };
    let min_at: String = sqlx::query_scalar("SELECT GREATEST($1::timestamptz, $2::timestamptz)::text")
        .bind(min_bound.as_str())
        .bind(baseline.since_at)
        .fetch_one(&mut *db)
        .await?;
    let limit = limit.clamp(1, 50);
    let subject = scope::resolve_single_task(db, project, task_id).await?;
    let targets = scope::collect_task_targets(db, project, task_id, &subject).await?;
    let raw: Vec<_> = queries::fetch_project_events(
        db,
        &queries::EventFetch {
            project,
            entity_ids: &targets.entity_ids,
            after_seq: 0,
            head_seq: window.head,
            min_at: min_at.as_str(),
            max_at: max_bound.as_str(),
            owner: false,
            session: caller_session,
            generation: caller_generation,
            limit: (limit * RAW_MULTIPLIER).min(MAX_RAW_FETCH),
        },
    )
    .await?
    .into_iter()
    .filter(|ev| !is_baseline_self_event(ev, baseline, caller_session))
    .collect();
    let hydrated = queries::hydrate_context(db, project, &raw).await?;
    let (items, _, _) = classify::build_page(
        raw,
        &targets.subjects,
        &hydrated,
        caller_session,
        false,
        limit as usize,
    );
    Ok(classify::summarize_delta(&items))
}

fn is_baseline_self_event(
    ev: &queries::RawEvent,
    baseline: DeltaBaseline<'_>,
    caller_session: &str,
) -> bool {
    if ev.kind == "work_checkpoint"
        && baseline
            .checkpoint_id
            .is_some_and(|cid| ev.payload["checkpoint_id"].as_str() == Some(cid))
    {
        return true;
    }
    baseline.checkpoint_id.is_none()
        && ev.kind == "work_claimed"
        && ev.actor == caller_session
        && baseline
            .attempt_id
            .is_some_and(|aid| ev.payload["attempt_id"].as_str() == Some(aid))
}
