use super::scan::{PreviewScan, filter_targets};
use super::{
    Body, LargeRecord, PAGE, fetch_large_record_page, scan_document, source_hash, token_limit,
    unproved,
};
use crate::retention_records::purge::unproven_large_record_keys;
use checklist_domain::identity::Digest;
use checklist_store_projects::Fault;
use ring::digest::{SHA256, digest};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(super) struct ProvenLargeRecord {
    family: String,
    record_id: String,
    inline_sha: Vec<u8>,
    payload: Uuid,
    bytes: i64,
    sha: Vec<u8>,
    parts: i32,
    hash: Digest,
    matched: Vec<String>,
}

#[derive(sqlx::FromRow)]
struct VerifiedLargeRow {
    project: String,
    source: String,
    inline_sha: Vec<u8>,
    payload: Uuid,
    bytes: i64,
    sha: Vec<u8>,
    parts: i32,
}

impl VerifiedLargeRow {
    fn matches(&self, proven: &ProvenLargeRecord) -> bool {
        self.inline_sha == proven.inline_sha
            && self.payload == proven.payload
            && self.bytes == proven.bytes
            && self.sha == proven.sha
            && self.parts == proven.parts
    }
}

pub(super) async fn prescan_large_records(
    db: &mut PgConnection,
    targets: &HashSet<&str>,
    limit: usize,
) -> Result<HashMap<(String, String), ProvenLargeRecord>, Fault> {
    let mut proven = HashMap::new();
    let mut cursor = (String::new(), String::new());
    loop {
        let page = fetch_large_record_page(db, &cursor.0, &cursor.1).await?;
        let Some(last) = page.last() else {
            return Ok(proven);
        };
        let done = page.len() < PAGE as usize;
        cursor = (last.project.clone(), last.source.clone());
        for row in page {
            record_prescanned_large(db, row, targets, limit, &mut proven).await?;
        }
        if done {
            return Ok(proven);
        }
    }
}

async fn record_prescanned_large(
    db: &mut PgConnection,
    row: LargeRecord,
    targets: &HashSet<&str>,
    limit: usize,
    proven: &mut HashMap<(String, String), ProvenLargeRecord>,
) -> Result<(), Fault> {
    let (Some(inline), Some(family), Some(record_id)) = (row.inline, row.family, row.record_id)
    else {
        return Ok(());
    };
    let Body {
        payload: Some(payload),
        bytes: Some(bytes),
        sha: Some(sha),
        parts: Some(parts),
    } = row.body
    else {
        return Ok(());
    };
    let body = Body {
        payload: Some(payload),
        bytes: Some(bytes),
        sha: Some(sha.clone()),
        parts: Some(parts),
    };
    match scan_document(db, &inline, &body, targets, limit, true).await {
        Ok(found) => {
            let hash = source_hash(&inline, &body, "")?;
            let inline_sha = digest(&SHA256, &inline).as_ref().to_vec();
            let matched = found.into_iter().map(str::to_owned).collect();
            proven.insert(
                (row.project, row.source),
                ProvenLargeRecord {
                    family,
                    record_id,
                    inline_sha,
                    payload,
                    bytes,
                    sha,
                    parts,
                    hash,
                    matched,
                },
            );
            Ok(())
        }
        Err(Fault::Rule("PURGE_LIMIT", _)) => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) async fn large_records_since<'a>(
    db: &mut PgConnection,
    scan: &PreviewScan,
    targets: &HashSet<&'a str>,
    visit: &mut impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    let limit = token_limit(targets);
    let mut cursor = (String::new(), String::new());
    loop {
        let keys = unproven_large_record_keys(db, &cursor.0, &cursor.1, PAGE).await?;
        let Some(last) = keys.last() else {
            return Ok(());
        };
        let done = keys.len() < PAGE as usize;
        cursor = (last.0.clone(), last.1.clone());
        let unknown = verify_known_large_page(db, scan, keys, targets, visit).await?;
        rescan_unknown_large_records(db, unknown, targets, limit, visit).await?;
        if done {
            return Ok(());
        }
    }
}

async fn verify_known_large_page<'a>(
    db: &mut PgConnection,
    scan: &PreviewScan,
    keys: Vec<(String, String)>,
    targets: &HashSet<&'a str>,
    visit: &mut impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<Vec<(String, String)>, Fault> {
    let (mut known, mut unknown) = (Vec::new(), Vec::new());
    for key in keys {
        if scan.large_records.contains_key(&key) {
            known.push(key);
        } else {
            unknown.push(key);
        }
    }
    if known.is_empty() {
        return Ok(unknown);
    }
    let verified = fetch_verified_large(db, scan, &known).await?;
    for key in known {
        let proven = &scan.large_records[&key];
        if !verified.get(&key).is_some_and(|cur| cur.matches(proven)) {
            unknown.push(key);
            continue;
        }
        let hits = filter_targets(&proven.matched, targets);
        if !hits.is_empty() {
            visit(key.0, key.1, proven.hash, hits)?;
        }
    }
    Ok(unknown)
}

async fn fetch_verified_large(
    db: &mut PgConnection,
    scan: &PreviewScan,
    known: &[(String, String)],
) -> Result<HashMap<(String, String), VerifiedLargeRow>, Fault> {
    let mut families = Vec::with_capacity(known.len());
    let mut projects = Vec::with_capacity(known.len());
    let mut record_ids = Vec::with_capacity(known.len());
    let mut source_ids = Vec::with_capacity(known.len());
    for key in known {
        let proven = &scan.large_records[key];
        families.push(proven.family.as_str());
        projects.push(key.0.as_str());
        record_ids.push(proven.record_id.as_str());
        source_ids.push(key.1.as_str());
    }
    let rows = sqlx::query_as::<_, VerifiedLargeRow>(include_str!("../large_record_verify.sql"))
        .bind(&families)
        .bind(&projects)
        .bind(&record_ids)
        .bind(&source_ids)
        .fetch_all(&mut *db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| ((row.project.clone(), row.source.clone()), row))
        .collect())
}

async fn rescan_unknown_large_records<'a>(
    db: &mut PgConnection,
    unknown: Vec<(String, String)>,
    targets: &HashSet<&'a str>,
    limit: usize,
    visit: &mut impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    if unknown.is_empty() {
        return Ok(());
    }
    let (projects, sources): (Vec<&str>, Vec<&str>) = unknown
        .iter()
        .map(|(project, source)| (project.as_str(), source.as_str()))
        .unzip();
    let rows = sqlx::query_as::<_, LargeRecord>(include_str!("../large_record_exact.sql"))
        .bind(&projects)
        .bind(&sources)
        .fetch_all(&mut *db)
        .await?;
    for row in rows {
        let inline = row.inline.as_deref().ok_or_else(|| unproved(()))?;
        let found = scan_document(db, inline, &row.body, targets, limit, true).await?;
        if !found.is_empty() {
            let hash = source_hash(inline, &row.body, "")?;
            visit(row.project, row.source, hash, found)?;
        }
    }
    Ok(())
}
