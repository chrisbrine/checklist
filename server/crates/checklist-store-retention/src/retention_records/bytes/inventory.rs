use super::super::{LIMIT, preview_refs};
use super::{ByteScope, CleanupTarget, InventoryRow, references};
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use uuid::Uuid;

const OBJECTS_ALL: &str = concat!(
    "WITH target_objects AS NOT MATERIALIZED (
        SELECT * FROM checklist.objects
        WHERE project_id=$1 AND ticket_id=$2 AND bucket_role='managed' AND state='available'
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
    let mut rows = fetch_inventory_rows(
        db,
        (project, task, archive),
        (ids, sources),
        (own_intent, object),
    )
    .await?;
    if rows.len() as i64 > LIMIT {
        return Err(Fault::code("CLEANUP_INVENTORY_LIMIT"));
    }
    let holds = references::holds(db, project, &scope, &rows, sources, earlier).await?;
    apply_reference_holds(&mut rows, &holds, archive);
    Ok(rows.into_iter().map(|row| row.target).collect())
}

async fn fetch_inventory_rows(
    db: &mut PgConnection,
    scope: (&str, &str, bool),
    owned: (&[String], &[String]),
    filter: (Option<Uuid>, Option<Uuid>),
) -> Result<Vec<InventoryRow>, sqlx::Error> {
    let (project, task, archive) = scope;
    let (ids, sources) = owned;
    let (own_intent, object) = filter;
    let sql = if object.is_some() {
        OBJECTS_ONE
    } else {
        OBJECTS_ALL
    };
    let mut query = sqlx::query_as::<_, InventoryRow>(sql)
        .bind(project)
        .bind(task)
        .bind(archive)
        .bind(ids)
        .bind(LIMIT + 1)
        .bind(own_intent)
        .bind(sources);
    if let Some(object_id) = object {
        query = query.bind(object_id);
    }
    query.fetch_all(db).await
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
