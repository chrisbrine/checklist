//! Triage-specific dispatch. The shared project command pipeline owns admission and receipts.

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
    let ApplyContext {
        condition_scope,
        discovered,
        complete,
    } = context;
    let p = work.project;
    let project = project(db, p).await?;
    if project["archived"] == true {
        return Err(Fault::code("PROJECT_ARCHIVED"));
    }
    if let Some(tag) = args.get("if_match") {
        let tag = tag.as_str().ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        let triage = group_id(args)?;
        let selector = json!({"triage_id":triage});
        let mut data = super::projection::list(db, p, &selector).await?;
        let (binding, include_owner_destination) = match condition_scope {
            #[cfg(feature = "difftest-fixture")]
            ConditionScope::Fragment(binding) => (binding, false),
            ConditionScope::Resource(binding) => (binding, work.actor.proof.is_some()),
        };
        if include_owner_destination && data["groups"][0]["id"] == triage {
            data["owner_note_destination"] =
                checklist_store_communication::destination::owner_note_destination(
                    db, p, triage, false,
                )
                .await?;
        }
        if tag != super::etag(binding, p, &selector, &data)? {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
    }
    let triage = match method {
        "triage_create" => {
            let mut details = metadata(args)?;
            let map = details
                .as_object_mut()
                .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
            map.entry("purpose").or_insert(json!(""));
            work.create(db, string(&args["name"], 200, false)?, details)
                .await?
        }
        "triage_edit" => work.edit(db, args).await?,
        "triage_orchestrate" => work.orchestrate(db, args, &project).await?,
        "group_membership" => return membership(db, args, work).await,
        "triage_transition" => {
            return super::transition::transition(work, db, args, discovered, complete).await;
        }
        _ => return Err(Fault::code("INVALID_INPUT")),
    };
    project_view(db, p, &triage).await
}

/// The Triage view plus each named ticket's revision after the change (CL-608).
async fn membership(
    db: &mut PgConnection,
    args: &Value,
    work: &mut TriageWrite<'_>,
) -> CommandResult {
    let (triage, revisions) = work.membership(db, args).await?;
    let mut view = project_view(db, work.project, &triage).await?;
    view["task_revisions"] = revisions;
    Ok(view)
}
