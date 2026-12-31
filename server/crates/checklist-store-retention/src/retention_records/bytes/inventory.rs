use super::super::preview_refs;
use super::{ByteScope, CleanupTarget, InventoryRow, references};
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) const OBJECT_PAGE: i64 = 512;

const OBJECTS_PAGE: &str = concat!(
    "WITH target_objects AS MATERIALIZED (
        SELECT * FROM checklist.objects
        WHERE project_id=$1 AND ticket_id=$2 AND bucket_role='managed' AND state='available'
          AND ($8::uuid IS NULL OR id>$8)
        ORDER BY id LIMIT $5
    ) ",
    include_str!("../objects.sql")
);
const OBJECTS_ONE: &str = concat!(
    "WITH target_objects AS NOT MATERIALIZED (
        SELECT * FROM checklist.objects
        WHERE id=$8 AND project_id=$1 AND ticket_id=$2 AND bucket_role='managed' AND state='available'
    ) ",
    include_str!("../objects.sql")
);

/// Preserve any version whose attachment/byte ownership is ambiguous. A
/// retired original remains a logical version in the objects index.
pub(in super::super) async fn inventory(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    scope: ByteScope<'_>,
    filter: (Option<Uuid>, Option<Uuid>),
    earlier: Option<&preview_refs::PreviewScan>,
) -> Result<Vec<CleanupTarget>, Fault> {
    let (object, own_intent) = filter;
    let (archive, ids, sources): (bool, &[String], &[String]) = match scope {
        ByteScope::Archive => (true, &[], &[]),
        ByteScope::Ticket(None) => (false, &[], &[]),
        ByteScope::Ticket(Some(own)) => (false, &own.ids, &own.sources),
    };
    let sql = if object.is_some() {
        OBJECTS_ONE
    } else {
        OBJECTS_PAGE
    };
    let mut items = Vec::new();
    let mut after = None;
    loop {
        let mut rows = sqlx::query_as::<_, InventoryRow>(sql)
            .bind(project)
            .bind(task)
            .bind(archive)
            .bind(ids)
            .bind(OBJECT_PAGE)
            .bind(own_intent)
            .bind(sources)
            .bind(object.or(after))
            .fetch_all(&mut *db)
            .await?;
        let Some(last) = rows.last() else { break };
        // Advance on the raw page even when no archive originals qualify.
        after = Some(last.target.object_id);
        let finished = object.is_some() || rows.len() < OBJECT_PAGE as usize;
        rows.retain(|row| row.included);
        let holds = references::holds(db, project, &scope, &rows, sources, earlier).await?;
        apply_reference_holds(&mut rows, &holds, archive);
        items.extend(rows.into_iter().map(|row| row.target));
        if finished {
            break;
        }
    }
    Ok(items)
}

fn apply_reference_holds(
    rows: &mut [InventoryRow],
    holds: &references::ReferenceHolds,
    archive: bool,
) {
    for (row, object_id) in rows.iter_mut().zip(&holds.object_ids) {
        if row.target.reason.is_some() {
            continue;
        }
        let held_attachment = archive
            && row
                .target
                .attachment_id
                .as_ref()
                .is_some_and(|id| holds.held.contains(id));
        let reason = if holds.unproved {
            Some("reference_unproved")
        } else if held_attachment {
            Some("held")
        } else if holds.held.contains(object_id) || holds.held.contains(&row.object_key) {
            Some("shared_reference")
        } else {
            None
        };
        row.target.reason = reason.map(str::to_owned);
    }
}
