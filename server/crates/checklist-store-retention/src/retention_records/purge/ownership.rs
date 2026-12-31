//! What a ticket owns, and which of those rows no other record references.

use super::super::{LIMIT, bytes, failure, preview_refs, receipts};
use super::{Owned, graph, references};
use checklist_store_projects::Fault;
use futures_util::TryStreamExt;
use sqlx::PgConnection;
use std::collections::HashSet;
use std::sync::Arc;

pub(in super::super) struct Exclusive {
    pub ids: Vec<String>,
    pub sources: Vec<String>,
    pub previews: HashSet<String>,
}

pub(in super::super) struct PurgePrescan {
    pub(in super::super) previews: Option<Arc<preview_refs::PreviewScan>>,
    pub(in super::super) receipts: Option<receipts::ReceiptScan>,
}

pub enum PurgePrecheck {
    Blocked,
    Ready {
        keys: Vec<String>,
        preview_targets: HashSet<String>,
    },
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

pub(in super::super) async fn precheck_settled(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(String, Vec<Owned>), Fault> {
    let row = super::ticket(db, project, task).await?;
    super::safe_ticket(db, project, &row, true).await?;
    super::require_settled_work(db, project, &row.id).await?;
    Ok((row.id.clone(), owned_rows(db, project, &row.id).await?))
}

async fn ticket_targets(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
    owned: &[Owned],
) -> Result<(Vec<String>, HashSet<String>), Fault> {
    let mut preview_targets = graph::target_tokens(owned, Some(task_id));
    bytes::extend_ticket_object_targets(db, project, task_id, false, &mut preview_targets).await?;
    let mut keys: Vec<String> = owned.iter().map(|row| row.id.clone()).collect();
    keys.push(task_id.to_owned());
    Ok((keys, preview_targets))
}

pub(in super::super) async fn precheck(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<PurgePrecheck, Fault> {
    let (task_id, owned) = match precheck_settled(db, project, task).await {
        Ok(found) => found,
        Err(Fault::Rule(..)) => return Ok(PurgePrecheck::Blocked),
        Err(error) => return Err(error),
    };
    let (keys, preview_targets) = ticket_targets(db, project, &task_id, &owned).await?;
    Ok(PurgePrecheck::Ready {
        keys,
        preview_targets,
    })
}

pub(in super::super) async fn narrow_overflow(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    owned: Option<&[Owned]>,
    scan: &mut PurgePrescan,
) -> Result<(), Fault> {
    let (Some(previews), true) = (
        scan.previews.as_deref(),
        scan.receipts.as_ref().is_some_and(|r| r.overflowed),
    ) else {
        return Ok(());
    };
    let loaded;
    let owned = match owned {
        Some(rows) => rows,
        None => {
            loaded = owned_rows(db, project, task).await?;
            &loaded
        }
    };
    let ignored = ignored_sources(db, project, task).await?;
    let Ok(graph) = references(db, project, owned, Some(task), &ignored, Some(previews)).await
    else {
        return Ok(());
    };
    let mut exclusive_keys = Exclusive::from_rows(owned, &graph.shared).ids;
    exclusive_keys.push(task.to_owned());
    if exclusive_keys.len() < owned.len() + 1 {
        scan.receipts = Some(receipts::prescan(db, project, &exclusive_keys).await?);
    }
    Ok(())
}

pub(in super::super) async fn prescan(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<PurgePrescan, Fault> {
    let (task_id, owned) = precheck_settled(db, project, task).await?;
    let (keys, preview_targets) = ticket_targets(db, project, &task_id, &owned).await?;
    let previews = Arc::new(preview_refs::prescan(db, preview_targets).await?);
    let receipts = receipts::prescan(db, project, &keys).await?;
    let mut scan = PurgePrescan {
        previews: Some(previews),
        receipts: Some(receipts),
    };
    narrow_overflow(db, (project, &task_id), Some(&owned), &mut scan).await?;
    Ok(scan)
}

pub(in super::super) async fn owned_rows(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<Owned>, Fault> {
    let mut rows = sqlx::query_as::<_, Owned>(include_str!("../owned.sql"))
        .bind(project)
        .bind(task)
        .bind(LIMIT + 1)
        .fetch(&mut *db);
    // Attachments scale with the file inventory. Keep the separate work
    // record budget without truncating attachment IDs or their proofs.
    let mut remaining = LIMIT;
    let mut owned = Vec::new();
    while let Some(row) = rows.try_next().await? {
        remaining -= i64::from(row.family != "attachments");
        if remaining < 0 {
            return Err(failure("PURGE_LIMIT"));
        }
        owned.push(row);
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
    let mut sources = sqlx::query_scalar::<_, String>(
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
         ) pointers",
    ).bind(project).bind(task).fetch(db);
    let mut ignored = HashSet::new();
    while let Some(source) = sources.try_next().await? {
        ignored.insert(source);
    }
    Ok(ignored)
}
