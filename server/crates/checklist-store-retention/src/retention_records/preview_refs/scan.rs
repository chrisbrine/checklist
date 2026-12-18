use super::large_scan::{ProvenLargeRecord, prescan_large_records};
use super::{PAGE, Preview, source_hash, token_limit, unproved};
use crate::retention_records::{LIMIT, snapshot_horizon};
use checklist_domain::identity::Digest;
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

const PREVIEW_LIMIT: usize = (LIMIT * 8) as usize;

/// Snapshot prescan of `cleanup_previews` and `epic_unproven_sources`
/// (`payload_too_large`) taken before acquiring `epic_reference_fence FOR UPDATE`.
/// Under the fence, `matches_since` and `large_records_since` verify unchanged
/// matches without rereading detached `payload_parts` and scan only rows written
/// or modified since this snapshot.
pub(in super::super) struct PreviewScan {
    horizon: String,
    targets: HashSet<String>,
    matched_previews: HashMap<(String, String), MatchedPreview>,
    unproved_previews: Vec<(String, String)>,
    seen_recent: Vec<(String, String, String)>,
    pub(super) large_records: HashMap<(String, String), ProvenLargeRecord>,
}

struct MatchedPreview {
    source: String,
    row_xmin: String,
    hash: Digest,
    matched: Vec<String>,
}

#[derive(sqlx::FromRow)]
struct PreviewCheckRow {
    project: String,
    id: String,
    changed: bool,
}

impl PreviewScan {
    pub(super) fn covers(&self, targets: &HashSet<&str>) -> bool {
        targets.iter().all(|target| self.targets.contains(*target))
    }
}

/// Scan `cleanup_previews` and `payload_too_large` records at the caller's
/// snapshot, before taking `epic_reference_fence FOR UPDATE`.
pub(in super::super) async fn prescan(
    db: &mut PgConnection,
    targets: HashSet<String>,
) -> Result<PreviewScan, Fault> {
    let horizon = snapshot_horizon(db).await?;
    if targets.is_empty() {
        return Ok(PreviewScan {
            horizon,
            targets,
            matched_previews: HashMap::new(),
            unproved_previews: Vec::new(),
            seen_recent: Vec::new(),
            large_records: HashMap::new(),
        });
    }
    let refs: HashSet<&str> = targets.iter().map(String::as_str).collect();
    let limit = token_limit(&refs);
    let previews = prescan_previews(db, &horizon, &refs, limit).await?;
    let large_records = prescan_large_records(db, &refs, limit).await?;
    Ok(PreviewScan {
        horizon,
        targets,
        matched_previews: previews.matched,
        unproved_previews: previews.unproved,
        seen_recent: previews.seen_recent,
        large_records,
    })
}

struct PreviewPrescanResult {
    matched: HashMap<(String, String), MatchedPreview>,
    unproved: Vec<(String, String)>,
    seen_recent: Vec<(String, String, String)>,
}

async fn prescan_previews(
    db: &mut PgConnection,
    horizon: &str,
    targets: &HashSet<&str>,
    limit: usize,
) -> Result<PreviewPrescanResult, Fault> {
    let mut out = PreviewPrescanResult {
        matched: HashMap::new(),
        unproved: Vec::new(),
        seen_recent: Vec::new(),
    };
    let mut cursor = (String::new(), String::new());
    loop {
        let page = sqlx::query_as::<_, Preview>(include_str!("../preview_refs_all.sql"))
            .bind(&cursor.0)
            .bind(&cursor.1)
            .bind(PAGE)
            .bind(Some(horizon))
            .fetch_all(&mut *db)
            .await?;
        let Some(last) = page.last() else {
            return Ok(out);
        };
        let done = page.len() < PAGE as usize;
        cursor = (last.project.clone(), last.id.clone());
        for row in page {
            record_prescanned_preview(db, row, targets, limit, &mut out).await?;
        }
        if done {
            return Ok(out);
        }
    }
}

async fn record_prescanned_preview(
    db: &mut PgConnection,
    row: Preview,
    targets: &HashSet<&str>,
    limit: usize,
    out: &mut PreviewPrescanResult,
) -> Result<(), Fault> {
    let found = match super::scan_document(db, &row.inline, &row.body, targets, limit, false).await
    {
        Ok(found) => found,
        Err(Fault::Rule("PURGE_LIMIT", _)) => {
            ensure_preview_budget(out)?;
            out.unproved.push((row.project, row.id));
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if row.is_recent && out.seen_recent.len() < PREVIEW_LIMIT {
        out.seen_recent
            .push((row.project.clone(), row.id.clone(), row.row_xmin.clone()));
    }
    if found.is_empty() {
        return Ok(());
    }
    ensure_preview_budget(out)?;
    let hash = source_hash(&row.inline, &row.body, &row.alias)?;
    let matched = found.into_iter().map(str::to_owned).collect();
    out.matched.insert(
        (row.project, row.id),
        MatchedPreview {
            source: row.source,
            row_xmin: row.row_xmin,
            hash,
            matched,
        },
    );
    Ok(())
}

fn ensure_preview_budget(out: &PreviewPrescanResult) -> Result<(), Fault> {
    if out.matched.len() + out.unproved.len() >= PREVIEW_LIMIT {
        return Err(unproved(()));
    }
    Ok(())
}

pub(super) async fn matches_since<'a>(
    db: &mut PgConnection,
    scan: &PreviewScan,
    targets: &HashSet<&'a str>,
    skip: &impl Fn(&str, &str) -> bool,
    visit: &mut impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    for row in verify_matched_previews(db, scan).await? {
        let Some(entry) = (!row.changed)
            .then(|| scan.matched_previews.get(&(row.project.clone(), row.id)))
            .flatten()
        else {
            continue;
        };
        if skip(&row.project, &entry.source) {
            continue;
        }
        let hits = filter_targets(&entry.matched, targets);
        if !hits.is_empty() {
            visit(row.project, entry.source.clone(), entry.hash, hits)?;
        }
    }
    let limit = token_limit(targets);
    let mut cursor = (String::new(), String::new());
    loop {
        let page = fetch_recent_previews(db, scan, &cursor).await?;
        let Some(last) = page.last() else {
            return Ok(());
        };
        let done = page.len() < PAGE as usize;
        cursor = (last.project.clone(), last.id.clone());
        scan_preview_page(db, page, targets, limit, skip, visit).await?;
        if done {
            return Ok(());
        }
    }
}

async fn scan_preview_page<'a>(
    db: &mut PgConnection,
    page: Vec<Preview>,
    targets: &HashSet<&'a str>,
    limit: usize,
    skip: &impl Fn(&str, &str) -> bool,
    visit: &mut impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    for row in page {
        if skip(&row.project, &row.source) {
            continue;
        }
        let found = super::scan_document(db, &row.inline, &row.body, targets, limit, false).await?;
        if !found.is_empty() {
            let hash = source_hash(&row.inline, &row.body, &row.alias)?;
            visit(row.project, row.source, hash, found)?;
        }
    }
    Ok(())
}

async fn fetch_recent_previews(
    db: &mut PgConnection,
    scan: &PreviewScan,
    cursor: &(String, String),
) -> Result<Vec<Preview>, Fault> {
    let (unproved_projects, unproved_ids): (Vec<&str>, Vec<&str>) = scan
        .unproved_previews
        .iter()
        .map(|(project, id)| (project.as_str(), id.as_str()))
        .unzip();
    let seen_projects: Vec<&str> = scan.seen_recent.iter().map(|r| r.0.as_str()).collect();
    let seen_ids: Vec<&str> = scan.seen_recent.iter().map(|r| r.1.as_str()).collect();
    let seen_xmins: Vec<&str> = scan.seen_recent.iter().map(|r| r.2.as_str()).collect();
    Ok(
        sqlx::query_as::<_, Preview>(include_str!("../preview_refs_since.sql"))
            .bind(&scan.horizon)
            .bind(&unproved_projects)
            .bind(&unproved_ids)
            .bind(&seen_projects)
            .bind(&seen_ids)
            .bind(&seen_xmins)
            .bind(&cursor.0)
            .bind(&cursor.1)
            .bind(PAGE)
            .fetch_all(&mut *db)
            .await?,
    )
}

async fn verify_matched_previews(
    db: &mut PgConnection,
    scan: &PreviewScan,
) -> Result<Vec<PreviewCheckRow>, Fault> {
    if scan.matched_previews.is_empty() {
        return Ok(Vec::new());
    }
    let mut projects = Vec::with_capacity(scan.matched_previews.len());
    let mut ids = Vec::with_capacity(scan.matched_previews.len());
    let mut xmins = Vec::with_capacity(scan.matched_previews.len());
    for ((project, id), entry) in &scan.matched_previews {
        projects.push(project.as_str());
        ids.push(id.as_str());
        xmins.push(entry.row_xmin.as_str());
    }
    Ok(
        sqlx::query_as::<_, PreviewCheckRow>(include_str!("../preview_refs_verify.sql"))
            .bind(&scan.horizon)
            .bind(&projects)
            .bind(&ids)
            .bind(&xmins)
            .fetch_all(&mut *db)
            .await?,
    )
}

pub(super) fn filter_targets<'a>(
    matched: &[String],
    targets: &HashSet<&'a str>,
) -> HashSet<&'a str> {
    matched
        .iter()
        .filter_map(|token| targets.get(token.as_str()).copied())
        .collect()
}
