use super::{MAX_ARCHIVE_ITEMS, Plan};
use crate::retention_records::{Ticket, bytes, digest, failure};
use checklist_domain::retention_records::{ArchivePolicy, Original, Selection, select};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

pub(super) fn build_plan(
    project: &str,
    incarnation: Uuid,
    ticket: Ticket,
    settings_revision: i64,
    policy: ArchivePolicy,
    objects: Vec<bytes::CleanupTarget>,
) -> Result<Plan, Fault> {
    let facts = objects
        .iter()
        .map(|row| Original {
            id: row.attachment_id.as_deref().unwrap_or_default(),
            bytes: row.size,
            held: row.reason.is_some(),
        })
        .collect();
    let chosen = select(policy, facts).ok_or_else(|| failure("STORAGE_SETTINGS_INVALID"))?;
    if chosen.ids.len() > MAX_ARCHIVE_ITEMS {
        return Err(failure("CLEANUP_JOB_TOO_LARGE"));
    }
    let by_attachment: HashMap<_, _> = objects
        .iter()
        .filter(|object| object.reason.is_none())
        .filter_map(|object| object.attachment_id.as_deref().map(|id| (id, object)))
        .collect();
    let items = chosen
        .ids
        .iter()
        .map(|id| by_attachment.get(id).copied().cloned())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| failure("CLEANUP_INVENTORY_LIMIT"))?;
    let fingerprint = digest(&(
        incarnation,
        project,
        &ticket.data,
        settings_revision,
        policy,
        &objects,
    ))?;
    let summary = archive_summary(
        project,
        &ticket,
        settings_revision,
        policy,
        &chosen,
        &objects,
    );
    Ok(Plan {
        ticket,
        items,
        settings_revision,
        fingerprint,
        summary,
    })
}

fn archive_summary(
    project: &str,
    ticket: &Ticket,
    settings_revision: i64,
    policy: ArchivePolicy,
    chosen: &Selection,
    objects: &[bytes::CleanupTarget],
) -> Value {
    let holds: Vec<_> = objects
        .iter()
        .filter_map(|o| {
            o.reason.as_ref().map(
                |r| json!({"attachment_id":o.attachment_id,"logical_bytes":o.size,"reasons":[r]}),
            )
        })
        .collect();
    json!({
        "project_id":project,"task_id":ticket.id,"task_revision":ticket.revision,
        "settings_revision":settings_revision,"archive_storage":policy,
        "attachment_ids":chosen.ids,"clean_bytes":chosen.selected_bytes,"retained_bytes":chosen.retained_bytes,
        "held_bytes":chosen.held_bytes,"budget_excess_bytes":chosen.budget_excess_bytes,
        "holds":holds,"grace_seconds":30,"physical_reclamation":"unmeasured","backup_retained_physical_bytes":null,
    })
}
