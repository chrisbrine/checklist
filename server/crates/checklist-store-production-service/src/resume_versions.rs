//! Shared sealed `context_versions` application for worker `work_resume` reads (CL-719).

use checklist_store_projects::ReadError;
use checklist_store_projects::context::array;
use checklist_store_projects::context_versions::{self, TicketScope, VersionScope};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn apply(
    binding: &Value,
    key: &[u8],
    project: &str,
    reply: &mut Value,
    known: Option<&Value>,
) -> Result<(), ReadError> {
    if reply.get("project").is_none() {
        return Ok(());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    let scope = VersionScope { binding, key, now };
    let (kind, tags) = if reply["mode"] == "ticket" {
        let task_kind = reply["target"]["task_kind"]
            .as_str()
            .unwrap_or("work")
            .to_owned();
        (task_kind, array(&reply["target"], "tag_ids")?.to_vec())
    } else {
        ("triage".to_owned(), Vec::new())
    };
    let pins = reply
        .as_object_mut()
        .and_then(|obj| obj.remove("relevant_decisions"))
        .unwrap_or_else(|| json!([]));
    reply["project"]["pinned_decisions"] = pins;
    let ticket = TicketScope {
        project,
        kind: &kind,
        tags: &tags,
    };
    context_versions::apply(&scope, &ticket, &mut reply["project"], known)?;
    if let Some(retained) = reply["project"]
        .as_object_mut()
        .and_then(|obj| obj.remove("pinned_decisions"))
    {
        reply["relevant_decisions"] = retained;
    }
    Ok(())
}
