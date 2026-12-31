use super::store_error;
use crate::retention_records::{lock_corpus, lock_work, preview_refs, purge};
use checklist_store_core::Error;
use checklist_store_retention_effects::retire_exclusive_previews;
use sqlx::PgConnection;
use std::collections::HashSet;

/// A stale-preview page checked at a snapshot before the corpus fence.
pub enum PreviewCheck {
    /// No candidate is left after the cursor.
    Done,
    /// Every candidate on the page is shared. Advance past this last ID.
    AllShared(String),
    /// Some candidates were exclusive. Retire them with
    /// `retire_cleanup_previews`, which proves them again under the fence.
    Retirable(Box<PreviewPage>),
}

/// The candidates of a page that were exclusive at the snapshot, together with
/// the `preview_refs` prescan that proved them before taking the corpus fence.
pub struct PreviewPage {
    ids: HashSet<String>,
    previews: preview_refs::PreviewScan,
}

async fn preview_candidates(
    db: &mut PgConnection,
    project: &str,
    after: Option<&str>,
) -> Result<Vec<purge::Owned>, Error> {
    Ok(sqlx::query_as::<_, purge::Owned>(
        "SELECT 'cleanup_preview'::text AS family,p.id::text,p.preview_id::text AS alias,
                checklist.epic_reference_source_id('cleanup_previews','record',jsonb_build_object('id',p.id))::text AS source_id,
                ''::text AS hash
         FROM checklist.cleanup_previews p
         LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(p.project_id,p.task_id)
         WHERE p.project_id=$1 AND p.id>($2::text COLLATE \"C\")
           AND NOT p.historical AND p.applied_job_id IS NULL
           AND (t.id IS NULL OR t.revision<>p.task_revision OR p.created_at<statement_timestamp()-interval '24 hours')
         ORDER BY p.id LIMIT 32",
    )
    .bind(project)
    .bind(after.unwrap_or_default())
    .fetch_all(&mut *db)
    .await?)
}

/// Prove a stale-preview page at the caller's snapshot, without the corpus
/// fence, so a page with nothing to retire never takes it.
pub async fn preview_retire_candidates(
    db: &mut PgConnection,
    project: &str,
    after: Option<&str>,
) -> Result<PreviewCheck, Error> {
    let candidates = preview_candidates(db, project, after).await?;
    let Some(last) = candidates.last() else {
        return Ok(PreviewCheck::Done);
    };
    let targets = purge::target_tokens(&candidates, None);
    let previews = preview_refs::prescan(db, targets)
        .await
        .map_err(store_error)?;
    let graph = purge::references(
        db,
        project,
        &candidates,
        None,
        &Default::default(),
        Some(&previews),
    )
    .await
    .map_err(store_error)?;
    let ids: HashSet<_> = candidates
        .iter()
        .filter(|row| row.is_exclusive(&graph.shared))
        .map(|row| row.id.clone())
        .collect();
    if ids.is_empty() {
        return Ok(PreviewCheck::AllShared(last.id.clone()));
    }
    Ok(PreviewCheck::Retirable(Box::new(PreviewPage {
        ids,
        previews,
    })))
}

/// Retire a page of unapplied native previews whose ticket revision changed or
/// whose one-day lifetime elapsed. A retained source can keep an expired row.
/// The caller advances with the returned last inspected ID, including on a
/// page where all candidates were shared. Only the `page` candidates that are
/// still on the page and still exclusive under the fence are retired.
pub async fn retire_cleanup_previews(
    db: &mut PgConnection,
    project: &str,
    after: Option<&str>,
    page: &PreviewPage,
) -> Result<(usize, Option<String>), Error> {
    // The corpus fence covers both preview writes and ticket revision changes.
    let ready = lock_corpus(db).await?;
    let mut candidates = preview_candidates(db, project, after).await?;
    let Some(last_id) = candidates.last().map(|row| row.id.clone()) else {
        return Ok((0, None));
    };
    if !ready {
        return Err(Error::Conflict);
    }
    candidates.retain(|row| page.ids.contains(&row.id));
    if candidates.is_empty() {
        return Ok((0, Some(last_id)));
    }
    lock_work(db, project).await?;
    let graph = purge::references(
        db,
        project,
        &candidates,
        None,
        &Default::default(),
        Some(&page.previews),
    )
    .await
    .map_err(store_error)?;

    let ids: Vec<_> = candidates
        .iter()
        .filter(|row| row.is_exclusive(&graph.shared))
        .map(|row| row.id.as_str())
        .collect();
    if !ids.is_empty() {
        retire_exclusive_previews(db, project, &ids).await?;
    }
    Ok((ids.len(), Some(last_id)))
}
