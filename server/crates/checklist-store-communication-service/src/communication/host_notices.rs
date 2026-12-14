//! CL-626: a container route conflict (CL-606) becomes one project-scoped owner notice.
//!
//! The notice reuses the human request record: a non-blocking `system` request
//! without a ticket appears on the owner's Needs You list, and the owner's
//! existing cancel action dismisses it. Its ID hashes the target project,
//! container, directory and sorted route set, so repeated reports for the same
//! project keep one notice, also after the owner dismissed it, while two-project
//! conflicts record independently with no cross-project leak or suppression.
//! Recording changes no route, grant or binding.

use checklist_domain::identity::{Audience, ConflictRoute, RouteConflictReport};
use checklist_store_core::{AuthError, Error, Lane, Primary};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_identity::{CredentialsStore, broker::machine_workspace};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// The open notices that `service_info` lists for one project.
const LISTED_NOTICES: i64 = 20;
/// Maximum open route-conflict notices retained per project to prevent flooding.
const MAX_OPEN_NOTICES: i64 = 64;

/// Authenticate the reporting machine and keep one project-scoped owner notice.
pub async fn admit_route_conflict(
    primary: &Primary,
    credentials: &CredentialsStore,
    access: &str,
    report: &RouteConflictReport,
) -> Result<Value, AuthError> {
    let (mut db, state) = primary.begin(Lane::Write).await?;
    let machine = credentials
        .check_access(&mut db, access, Audience::Machine, state.authority_epoch)
        .await?;
    let reporter = (machine.id.as_str(), machine.principal.as_str());
    let (reply, event) = record_route_conflict(&mut db, reporter, report).await?;
    finish_transaction(db, event.into_iter().collect(), false).await?;
    Ok(reply)
}

/// The caller's native recovery and the project's open host notices for `service_info`.
pub async fn service_project_reads(
    db: &mut PgConnection,
    project: &str,
    caller: (&str, i64),
    triage: &Value,
) -> Result<(Value, Value), Error> {
    let recovery = json!(super::reads::native_recovery(db, project, caller, triage).await?);
    let conflicts = open_route_conflicts(db, project).await?;
    Ok((recovery, json!({"route_conflicts": conflicts})))
}

async fn record_route_conflict(
    db: &mut PgConnection,
    (machine, actor): (&str, &str),
    report: &RouteConflictReport,
) -> Result<(Value, Option<EventDraft>), Error> {
    validate_report(machine, report)?;
    let project = active_project(db, machine, &report.binding).await?;
    let id = report.notice_id(&project)?;
    let lock_key = format!("checklist-route-conflict:{project}");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(&lock_key)
        .execute(&mut *db)
        .await?;
    if let Some(state) = existing_state(db, &project, &id).await? {
        return Ok((notice_reply(&id, &project, &state, false), None));
    }
    if open_notice_count(db, &project).await? >= MAX_OPEN_NOTICES {
        return Ok((notice_reply(&id, &project, "capped", false), None));
    }
    insert(db, &project, &id, report).await?;
    let event = created_event(&project, &id, actor);
    Ok((notice_reply(&id, &project, "pending", true), Some(event)))
}

fn validate_report(machine: &str, report: &RouteConflictReport) -> Result<(), Error> {
    report.validate()?;
    let binding = &report.binding;
    binding.validate()?;
    if !binding.is_container()
        || binding.subagent.is_some()
        || !report.routes.iter().any(|route| route.issuer == machine)
    {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

fn created_event(project: &str, id: &str, actor: &str) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.to_owned()),
        entity_id: Some(id.to_owned()),
        actor: actor.to_owned(),
        kind: "human_request_created".into(),
        entity_kind: Some("request".into()),
        entity_revision: Some(1),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({"request_id":id,"task_id":null,"form_revision":1}),
    }
}

async fn active_project(
    db: &mut PgConnection,
    machine: &str,
    binding: &checklist_domain::identity::BrokerBinding,
) -> Result<String, Error> {
    let project = machine_workspace(db, machine, binding).await?.project_id;
    let active: bool =
        sqlx::query_scalar("SELECT NOT archived FROM checklist.projects WHERE id=$1")
            .bind(&project)
            .fetch_one(&mut *db)
            .await?;
    if !active {
        return Err(Error::Unauthorized);
    }
    Ok(project)
}

async fn existing_state(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<Option<String>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT state FROM checklist.human_requests WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(db)
    .await?)
}

async fn open_notice_count(db: &mut PgConnection, project: &str) -> Result<i64, Error> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM checklist.human_requests
         WHERE project_id=$1 AND state='pending' AND requester_kind='system'
           AND task_id IS NULL AND details ? 'host_diagnostic'",
    )
    .bind(project)
    .fetch_one(db)
    .await?)
}

fn notice_reply(id: &str, project: &str, state: &str, recorded: bool) -> Value {
    json!({"notice_id":id,"project_id":project,"state":state,"recorded":recorded})
}

async fn insert(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    report: &RouteConflictReport,
) -> Result<(), Error> {
    let mut routes = report.routes.clone();
    routes.sort();
    let explanation = format!(
        "In container {}, providers route {} to different approved workspaces: {}. Both routes \
         keep working (CL-606). To end the conflict, change one provider's approved workspaces \
         in the container host configuration. Cancel this request to dismiss it.",
        report.container,
        report.dir,
        ConflictRoute::summary(&routes),
    );
    let form = json!({"title":format!("Container route conflict: {}", report.dir),
        "explanation":explanation,"questions":[],"file_requests":[],"blocking":false});
    let details = json!({"host_diagnostic":{"kind":"route_conflict","container":report.container,
        "dir":report.dir,"routes":routes}});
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
async fn open_route_conflicts(db: &mut PgConnection, project: &str) -> Result<Value, Error> {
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
