//! Owner-only pages of exact manifest inspection targets.

use super::{
    Error, PgConnection, ReadError, TicketHistory, Value, WorkspaceCursorKey, json, serialized_size,
};
use checklist_domain::identity::identifier_valid;
use checklist_store_owner::retained_inspection::{
    INSPECTION_PAGE_ROWS, manifest_page, project_manifest,
};

pub(super) async fn inline(
    db: &mut PgConnection,
    input: &TicketHistory<'_>,
    record: &mut Value,
    budget: usize,
) -> Result<(), ReadError> {
    let targets = project_manifest(db, input.project, input.task, record).await?;
    let fields = record.as_object_mut().ok_or(Error::Conflict)?;
    fields.remove("inspection_snapshots");
    if !targets.is_empty() {
        record["inspection_targets"] = json!(targets);
        if serialized_size(record)? > budget {
            record
                .as_object_mut()
                .ok_or(Error::Conflict)?
                .remove("inspection_targets");
        }
    }
    Ok(())
}

pub(super) async fn page(
    db: &mut PgConnection,
    key: &WorkspaceCursorKey,
    input: &TicketHistory<'_>,
    binding: &Value,
    result: &mut Value,
) -> Result<(), ReadError> {
    let manifest = input.args["inspection_manifest_id"]
        .as_str()
        .filter(|id| identifier_valid(id))
        .ok_or(Error::InvalidInput)?;
    let scope = key.scope(
        &json!([binding, manifest]),
        "owner-ticket-inspection",
        INSPECTION_PAGE_ROWS,
    )?;
    let boundary = input.args["history_cursor"]
        .as_str()
        .map(|cursor| key.open(&scope, cursor))
        .transpose()?;
    let offset = boundary.as_ref().map_or(Ok(0), |b| {
        usize::try_from(b.after.0).map_err(|_| Error::CursorReset)
    })?;
    let page = manifest_page(db, input.project, input.task, manifest, offset).await?;
    if boundary.is_some_and(|b| b.snapshot != page.basis) {
        return Err(Error::CursorReset.into());
    }
    let next = offset + page.targets.len();
    let cursor = if next < page.total {
        let ordinal = i32::try_from(next).map_err(|_| Error::Conflict)?;
        Some(key.seal(&scope, (ordinal, String::new(), String::new()), page.basis)?)
    } else {
        None
    };
    *result = json!({"project_id":input.project,
        "task":{"id":input.task,"revision":result["task"]["revision"]},
        "manifest_id":manifest,"inspection_targets":page.targets,
        "inspection_total":page.total,"inspection_offset":offset,
        "next_history_cursor":cursor});
    Ok(())
}
