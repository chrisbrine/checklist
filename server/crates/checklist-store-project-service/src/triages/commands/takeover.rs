use super::*;
use checklist_store_communication::messages::{TriageTakeover, triage_takeover_notice};
use checklist_store_core::Error;

pub(super) async fn project_orchestration(
    db: &mut PgConnection,
    work: &mut TriageWrite<'_>,
    args: &Value,
    project: &Value,
) -> CommandResult {
    let triage = work.orchestrate(db, args, project).await?;
    let mut view = project_view(db, work.project, &triage).await?;
    if args["action"] == "finish" {
        return Ok(view);
    }
    view["saved_notes_delivered"] = json!([]);
    view["saved_note_delivery_has_more"] = json!(false);
    view["missed_notes_delivered"] = json!([]);
    view["missed_note_delivery_has_more"] = json!(false);
    if args["action"] == "takeover" {
        notify(db, work, &mut view).await?;
    }
    Ok(view)
}

async fn notify(
    db: &mut PgConnection,
    work: &mut TriageWrite<'_>,
    view: &mut Value,
) -> Result<(), Fault> {
    let triage = view["id"].as_str().ok_or(Error::Conflict)?;
    let next = &view["orchestration"];
    let prior = next["takeover_from_orchestration_id"]
        .as_str()
        .ok_or(Error::Conflict)?;
    let (session, generation): (String, i64) = sqlx::query_as(
        "SELECT session_id::text, authorization_generation::bigint
           FROM checklist.triage_orchestrations
           WHERE project_id=$1 AND triage_id=$2 AND id=$3 AND state='taken_over'",
    )
    .bind(work.project)
    .bind(triage)
    .bind(prior)
    .fetch_one(&mut *db)
    .await?;
    let author = next["actor_display"].as_str().unwrap_or(&work.actor.issuer);
    let name = view["name"].as_str().unwrap_or_default();
    let key = view["key"].as_str().unwrap_or_default();
    let reason = next["takeover_reason"].as_str().ok_or(Error::Conflict)?;
    let body = format!(
        "{author} (session {}) took over Triage {key} {name:?}. Reason: {reason}",
        work.actor.issuer,
    );
    let notice = triage_takeover_notice(
        db,
        work.actor,
        TriageTakeover {
            project: work.project,
            triage,
            recipient: (&session, generation),
            body: &body,
            details: json!({
                "from_orchestration_id":prior,"to_orchestration_id":next["id"],
                "prior_orchestrator_session_id":session,"orchestrator_session_id":work.actor.issuer,
            }),
        },
    )
    .await?;
    work.events.extend(notice.events);
    view["takeover_notice"] = notice.outcome;
    Ok(())
}
