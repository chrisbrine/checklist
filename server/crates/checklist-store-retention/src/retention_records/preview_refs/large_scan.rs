use super::proof_pass::{self, Outcome, Proven, identity};
use super::scan::{PreviewScan, filter_targets};
use super::{PAGE, source_hash, unproved};
use checklist_domain::identity::Digest;
use checklist_store_projects::Fault;
use checklist_store_retention_effects::record_proofs::{self, ProvedLarge};
use ring::digest::{SHA256, digest};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

pub(super) struct ProvenLargeRecord {
    proved: ProvedLarge,
    hash: Digest,
    matched: Vec<String>,
}

/// Prove every oversized record source at the prescan snapshot, reusing and
/// storing proofs. A source that cannot be proved stays out of the result and
/// is proved again under the fence.
pub(super) async fn prescan_large_records(
    db: &mut PgConnection,
    targets: &HashSet<&str>,
) -> Result<HashMap<(String, String), ProvenLargeRecord>, Fault> {
    let mut proven = HashMap::new();
    proof_pass::pass(db, targets, &mut |outcome: Outcome<'_>| {
        if let Some(record) = outcome {
            let (key, record) = ProvenLargeRecord::from_proven(record)?;
            proven.insert(key, record);
        }
        Ok(())
    })
    .await?;
    Ok(proven)
}

/// Without a covering prescan, prove every oversized record source here.
pub(super) async fn large_records_direct<'a>(
    db: &mut PgConnection,
    targets: &HashSet<&'a str>,
    visit: &mut impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    proof_pass::pass(db, targets, &mut |outcome| {
        visit_proven(outcome.ok_or_else(|| unproved(()))?, visit)
    })
    .await
}

fn visit_proven<'a>(
    record: Proven<'a>,
    visit: &mut impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    if record.found.is_empty() {
        return Ok(());
    }
    let hash = source_hash(&record.inline, &record.body, "")?;
    visit(record.key.0, record.key.1, hash, record.found)
}

impl ProvenLargeRecord {
    fn from_proven(record: Proven<'_>) -> Result<((String, String), Self), Fault> {
        let hash = source_hash(&record.inline, &record.body, "")?;
        let (payload, bytes, sha, parts) = identity(&record.body).ok_or_else(|| unproved(()))?;
        let proved = ProvedLarge {
            family: record.family,
            record_id: record.record_id,
            inline_sha: digest(&SHA256, &record.inline).as_ref().to_vec(),
            payload,
            bytes,
            sha: sha.to_vec(),
            parts,
        };
        let matched = record.found.into_iter().map(str::to_owned).collect();
        let proven = Self {
            proved,
            hash,
            matched,
        };
        Ok((record.key, proven))
    }
}

pub(super) async fn large_records_since<'a>(
    db: &mut PgConnection,
    scan: &PreviewScan,
    targets: &HashSet<&'a str>,
    visit: &mut impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    let mut cursor = (String::new(), String::new());
    loop {
        let keys = record_proofs::unproven_keys(db, &cursor, PAGE).await?;
        let Some(last) = keys.last() else {
            return Ok(());
        };
        let done = keys.len() < PAGE as usize;
        cursor = (last.0.clone(), last.1.clone());
        let unknown = verify_known_large_page(db, scan, keys, targets, visit).await?;
        rescan_unknown_large_records(db, unknown, targets, visit).await?;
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
    let proved = known
        .iter()
        .map(|key| (key, &scan.large_records[key].proved))
        .collect();
    let unchanged = record_proofs::unchanged(db, &proved).await?;
    for key in known {
        if !unchanged.contains(&key) {
            unknown.push(key);
            continue;
        }
        let proven = &scan.large_records[&key];
        let hits = filter_targets(&proven.matched, targets);
        if !hits.is_empty() {
            visit(key.0, key.1, proven.hash, hits)?;
        }
    }
    Ok(unknown)
}

async fn rescan_unknown_large_records<'a>(
    db: &mut PgConnection,
    unknown: Vec<(String, String)>,
    targets: &HashSet<&'a str>,
    visit: &mut impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    let plan = proof_pass::plan(targets);
    for record in record_proofs::resolve(db, &unknown).await? {
        let proven = proof_pass::rebuild(&plan, db, record)
            .await?
            .ok_or_else(|| unproved(()))?;
        visit_proven(proven, visit)?;
    }
    Ok(())
}
