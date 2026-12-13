//! CL-626: a container route conflict (CL-606) becomes one owner notice.
//!
//! The notice reuses the human request record: a non-blocking `system` request
//! without a ticket appears on the owner's Needs You list, and the owner's
//! existing cancel action dismisses it. Its ID is the content hash of container,
//! directory and route set, so repeated reports keep one notice, also after the
//! owner dismissed it. Recording changes no route, grant or binding.

use checklist_domain::identity::{ConflictRoute, RouteConflictReport};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_identity::broker::machine_workspace;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// The open notices that `service_info` lists for one project.
const LISTED_NOTICES: i64 = 20;

/// Keep one notice for the report of `machine` (issuer ID and principal). The
/// notice goes to the project of the machine's own binding in the report. The reply
/// says whether this call recorded it; the event is present only then.
pub async fn record_route_conflict(
    db: &mut PgConnection,
    (machine, actor): (&str, &str),
    report: &RouteConflictReport,
) -> Result<(Value, Option<EventDraft>), Error> {
    report.validate()?;
    let binding = &report.binding;
    binding.validate()?;
    if !binding.is_container() || binding.subagent.is_some() {
        return Err(Error::Unauthorized);
    }
    let project = machine_workspace(db, machine, binding).await?.project_id;
    let id = report.notice_id()?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(&id)
        .execute(&mut *db)
        .await?;
    let kept: Option<(String, String)> = sqlx::query_as(
        "SELECT project_id::text,state FROM checklist.human_requests WHERE id=$1 LIMIT 1",
    )
    .bind(&id)
    .fetch_optional(&mut *db)
    .await?;
    if let Some((kept, state)) = kept {
        return Ok((json!({"notice_id":id,"project_id":kept,"state":state,"recorded":false}), None));
    }
    insert(db, &project, &id, report).await?;
    let event = EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.clone()),
        entity_id: Some(id.clone()),
        actor: actor.to_owned(),
        kind: "human_request_created".into(),
        entity_kind: Some("request".into()),
        entity_revision: Some(1),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({"request_id":id,"task_id":null,"form_revision":1}),
    };
    let reply = json!({"notice_id":id,"project_id":project,"state":"pending","recorded":true});
    Ok((reply, Some(event)))
}

async fn insert(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    report: &RouteConflictReport,
) -> Result<(), Error> {
    let explanation = format!(
        "In container {}, providers route {} to different approved workspaces: {}. Both routes \
         keep working (CL-606). To end the conflict, change one provider's approved workspaces \
         in the container host configuration. Cancel this request to dismiss it.",
        report.container,
        report.dir,
        ConflictRoute::summary(&report.routes),
    );
    let form = json!({"title":format!("Container route conflict: {}", report.dir),
        "explanation":explanation,"questions":[],"file_requests":[],"blocking":false});
    let details = json!({"host_diagnostic":{"kind":"route_conflict","container":report.container,
        "dir":report.dir,"routes":report.routes}});
    checklist_store_core::lock_record_order(db).await?;
    sqlx::query(
        "INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,
             requester_label,form_revision,blocking,state,created_at,form,details)
         VALUES($1,$2,1,NULL,'system','Checklist container host',1,false,'pending',
             clock_timestamp(),$3,$4)",
    )
    .bind(project)
    .bind(id)
    .bind(form)
    .bind(details)
    .execute(db)
    .await?;
    Ok(())
}

/// The open route conflict notices of `project`, newest first.
pub async fn open_route_conflicts(db: &mut PgConnection, project: &str) -> Result<Value, Error> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(jsonb_agg(jsonb_build_object('request_id',id,'created_at',created_at)
                    || (details->'host_diagnostic') ORDER BY created_at DESC,id),'[]'::jsonb)
         FROM (SELECT id,created_at,details FROM checklist.human_requests
               WHERE project_id=$1 AND state='pending' AND requester_kind='system'
                 AND task_id IS NULL AND details ? 'host_diagnostic'
               ORDER BY created_at DESC,id LIMIT $2) notices",
    )
    .bind(project)
    .bind(LISTED_NOTICES)
    .fetch_one(db)
    .await?)
}
