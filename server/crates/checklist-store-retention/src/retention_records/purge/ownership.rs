//! What a ticket owns, and which of those rows no other record references.

use super::super::{LIMIT, bytes, failure, preview_refs, receipts};
use super::{Owned, graph, references};
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use std::collections::HashSet;

pub(in super::super) struct Exclusive {
    pub ids: Vec<String>,
    pub sources: Vec<String>,
    pub previews: HashSet<String>,
}

/// Snapshot prescan of `preview_refs` and (for purges) `commands` receipts
/// prepared before acquiring `epic_reference_fence FOR UPDATE`.
pub(in super::super) struct PurgePrescan {
    pub(super) previews: Option<preview_refs::PreviewScan>,
    pub(super) receipts: Option<receipts::ReceiptScan>,
}

impl Exclusive {
    pub(super) fn from_rows(owned: &[Owned], shared: &HashSet<String>) -> Self {
        let (ids, sources) = owned
            .iter()
            .filter(|item| item.is_exclusive(shared))
            .map(|item| (item.id.clone(), item.source_id.clone()))
            .unzip();
        let previews = owned
            .iter()
            .filter(|item| item.family == "cleanup_preview" && item.is_exclusive(shared))
            .map(|item| item.source_id.clone())
            .collect();
        Self {
            ids,
            sources,
            previews,
        }
    }
}

pub(in super::super) async fn exclusive(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    earlier: Option<&preview_refs::PreviewScan>,
) -> Result<Exclusive, Fault> {
    let owned = owned_rows(db, project, task).await?;
    let ignored = ignored_sources(db, project, task).await?;
    let graph = references(db, project, &owned, Some(task), &ignored, earlier).await?;
    Ok(Exclusive::from_rows(&owned, &graph.shared))
}

/// Prescan `cleanup_previews` and `payload_too_large` records for a ticket's
/// owned rows and available managed objects before acquiring the corpus fence.
pub(in super::super) async fn prescan_ticket_previews(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    archive: bool,
) -> Result<preview_refs::PreviewScan, Fault> {
    let mut targets = if archive {
        HashSet::new()
    } else {
        let owned = owned_rows(db, project, task).await?;
        graph::target_tokens(&owned, Some(task))
    };
    bytes::extend_ticket_object_targets(db, project, task, archive, &mut targets).await?;
    preview_refs::prescan(db, targets).await
}

/// The store-wide `preview_refs` and receipt matches of a ticket's purge, made
/// at the caller's snapshot before the corpus fence. If the all-owned receipt
/// match hits `PURGE_LIMIT`, narrow to the snapshot's exclusive keys while
/// still unlocked so shared rows do not trigger a false overflow.
pub(in super::super) async fn prescan(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<PurgePrescan, Fault> {
    let owned = owned_rows(db, project, task).await?;
    let mut preview_targets = graph::target_tokens(&owned, Some(task));
    bytes::extend_ticket_object_targets(db, project, task, false, &mut preview_targets).await?;
    let previews = preview_refs::prescan(db, preview_targets).await?;
    let mut keys: Vec<String> = owned.iter().map(|row| row.id.clone()).collect();
    keys.push(task.to_owned());
    let mut receipts = receipts::prescan(db, project, &keys).await?;
    if receipts.overflowed
        && let Some(narrowed) =
            narrow_overflow_receipts(db, (project, task), &owned, &previews, keys.len()).await?
    {
        receipts = narrowed;
    }
    Ok(PurgePrescan {
        previews: Some(previews),
        receipts: Some(receipts),
    })
}

async fn narrow_overflow_receipts(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    owned: &[Owned],
    previews: &preview_refs::PreviewScan,
    all_keys: usize,
) -> Result<Option<receipts::ReceiptScan>, Fault> {
    let ignored = ignored_sources(db, project, task).await?;
    let Ok(graph) = references(db, project, owned, Some(task), &ignored, Some(previews)).await
    else {
        return Ok(None);
    };
    let mut exclusive_keys = Exclusive::from_rows(owned, &graph.shared).ids;
    exclusive_keys.push(task.to_owned());
    if exclusive_keys.len() >= all_keys {
        return Ok(None);
    }
    Ok(Some(receipts::prescan(db, project, &exclusive_keys).await?))
}

pub(in super::super) async fn owned_rows(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<Owned>, Fault> {
    let owned = sqlx::query_as::<_, Owned>(include_str!("../owned.sql"))
        .bind(project)
        .bind(task)
        .bind(LIMIT + 1)
        .fetch_all(&mut *db)
        .await?;
    if owned.len() as i64 > LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok(owned)
}

/// These normalized membership and object pointers either leave with the
/// ticket or retain the exact indexed byte version separately. They are not
/// shared content owners. Other references, including foreign ones, count.
pub(super) async fn ignored_sources(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<HashSet<String>, Fault> {
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT checklist.epic_reference_source_id(family,'record',doc)::text
         FROM (
           SELECT 'tickets' AS family,to_jsonb(t) AS doc FROM checklist.tickets t WHERE project_id=$1 AND id=$2
           UNION ALL SELECT 'ticket_tags',to_jsonb(t) FROM checklist.ticket_tags t WHERE project_id=$1 AND ticket_id=$2
           UNION ALL SELECT 'triage_memberships',to_jsonb(t) FROM checklist.triage_memberships t WHERE project_id=$1 AND task_id=$2
           UNION ALL SELECT 'batch_members',to_jsonb(t) FROM checklist.batch_members t WHERE project_id=$1 AND task_id=$2
           UNION ALL SELECT 'objects',to_jsonb(o) FROM checklist.objects o WHERE project_id=$1 AND ticket_id=$2
           UNION ALL SELECT 'object_references',to_jsonb(r) FROM checklist.object_references r
               WHERE project_id=$1 AND ticket_id=$2 AND
                   (NOT active OR (ref_kind='attachment' AND EXISTS (
                       SELECT FROM checklist.objects own WHERE own.id=r.object_id
                         AND own.project_id=$1 AND own.ticket_id=$2 AND own.bucket_role='managed')))
         ) pointers LIMIT $3",
    ).bind(project).bind(task).bind(LIMIT + 1).fetch_all(db).await?;
    if sources.len() as i64 > LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok(sources.into_iter().collect())
}
