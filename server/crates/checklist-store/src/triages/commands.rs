//! Triage-specific dispatch. The shared project command pipeline owns admission and receipts.

use super::{
    TriageWrite, discover, group_id, lock_project, metadata, project_view,
    transition::{CompleteMember, MemberId},
};
use crate::projects::{CommandResult, Fault, project, string};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) enum ConditionScope<'a> {
    Fragment(&'a Value),
    Resource(&'a Value),
}

pub(crate) async fn prepare(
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
pub(crate) async fn apply(
    db: &mut PgConnection,
    method: &str,
    args: &Value,
    condition_scope: ConditionScope<'_>,
    work: &mut TriageWrite<'_>,
    discovered: &[MemberId],
    complete: Option<&dyn CompleteMember>,
) -> CommandResult {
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
            ConditionScope::Fragment(binding) => (binding, false),
            ConditionScope::Resource(binding) => (binding, work.actor.proof.is_some()),
        };
        if include_owner_destination && data["groups"][0]["id"] == triage {
            data["owner_note_destination"] = crate::communication::owner_note_destination(db, p, triage, false).await?;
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
        "group_membership" => work.membership(db, args).await?,
        "triage_transition" => return work.transition(db, args, discovered, complete).await,
        _ => return Err(Fault::code("INVALID_INPUT")),
    };
    project_view(db, p, &triage).await
}
