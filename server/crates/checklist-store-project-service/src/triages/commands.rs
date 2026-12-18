//! Triage-specific dispatch. The shared project command pipeline owns admission and receipts.

mod takeover;

use super::{
    TriageWrite, discover, group_id, lock_project, metadata, project_view,
    transition::{CompleteMember, MemberId},
};
use checklist_store_projects::{CommandResult, Fault, project, string};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub enum ConditionScope<'a> {
    #[cfg(feature = "difftest-fixture")]
    Fragment(&'a Value),
    Resource(&'a Value),
}

pub struct ApplyContext<'a> {
    pub condition_scope: ConditionScope<'a>,
    pub discovered: &'a [MemberId],
    pub complete: Option<&'a dyn CompleteMember>,
}
pub async fn prepare(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
) -> Result<Vec<MemberId>, Fault> {
    // Snapshot before taking the project fence. Interval IDs also catch leave/rejoin.
    let discovered = if method == "triage_transition" {
        discover(db, project, group_id(args)?).await?
    } else {
        Vec::new()
    };
    lock_project(db, project).await?;
    Ok(discovered)
}

/// Apply a command already resolved to a Triage, under the prepared project fence.
pub async fn apply(
    db: &mut PgConnection,
    method: &str,
    args: &Value,
    context: ApplyContext<'_>,
    work: &mut TriageWrite<'_>,
) -> CommandResult {
    let ApplyContext { condition_scope, discovered, complete } = context;
    let p = work.project;
    let project = project(db, p).await?;
    if project["archived"] == true {
        return Err(Fault::code("PROJECT_ARCHIVED"));
    }
    check_if_match(db, p, args, condition_scope, work.actor.proof.is_some()).await?;
    let triage = match method {
        "triage_create" => create_triage(db, work, args).await?,
        "triage_edit" => work.edit(db, args).await?,
        "triage_orchestrate" => return takeover::project_orchestration(db, work, args, &project).await,
        "group_membership" => work.membership(db, args).await?,
        "triage_transition" => return super::transition::transition(work, db, args, discovered, complete).await,
        "work_wait_record" => return checklist_store_triage::waits::apply_wait_record(db, work, args).await,
        _ => return Err(Fault::code("INVALID_INPUT")),
    };
    project_view(db, p, &triage).await
}

async fn create_triage(db: &mut PgConnection, work: &mut TriageWrite<'_>, args: &Value) -> Result<String, Fault> {
    let mut details = metadata(args)?;
    let map = details.as_object_mut().ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    map.entry("purpose").or_insert(json!(""));
    work.create(db, string(&args["name"], 200, false)?, details).await
}

async fn check_if_match(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    condition_scope: ConditionScope<'_>,
    has_proof: bool,
) -> Result<(), Fault> {
    let Some(tag) = args.get("if_match") else { return Ok(()); };
    let tag = tag.as_str().ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    let triage = group_id(args)?;
    let selector = json!({"triage_id":triage});
    let mut data = super::projection::list(db, p, &selector).await?;
    let (binding, include_owner_destination) = match condition_scope {
        #[cfg(feature = "difftest-fixture")]
        ConditionScope::Fragment(binding) => (binding, false),
        ConditionScope::Resource(binding) => (binding, has_proof),
    };
    if include_owner_destination && data["groups"][0]["id"] == triage {
        data["owner_note_destination"] =
            checklist_store_communication::destination::owner_note_destination(db, p, triage, false).await?;
    }
    if tag != super::etag(binding, p, &selector, &data)? {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    Ok(())
}
