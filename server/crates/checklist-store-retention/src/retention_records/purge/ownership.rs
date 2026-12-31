//! What a ticket owns, and which of those rows no other record references.

use super::super::{LIMIT, bytes, failure, preview_refs, receipts};
use super::{Owned, graph, references};
use checklist_store_projects::Fault;
use checklist_store_retention_effects::TicketPointers;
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
    let pointers = ticket_pointers(db, project, task).await?;
    let graph = references(db, project, &owned, Some(task), &pointers, earlier).await?;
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
    let pointers = ticket_pointers(db, project, task).await?;
    let Ok(graph) = references(db, project, owned, Some(task), &pointers, Some(previews)).await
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

pub(super) async fn ticket_pointers(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<TicketPointers, Fault> {
    let mut rows =
        sqlx::query_as::<_, (String, bool, bool)>(include_str!("../ticket_pointers.sql"))
            .bind(project)
            .bind(task)
            .fetch(db);
    let mut pointers = TicketPointers::default();
    while let Some((source, file, ignored)) = rows.try_next().await? {
        pointers.insert(source, file, ignored);
    }
    Ok(pointers)
}
