//! One pass over the oversized record sources with stored proofs (migration
//! 070234); see `docs/server/schema.md`. Envelopes are always scanned exactly.
//! Under READ COMMITTED each statement has its own snapshot and prescans save and
//! delete proofs without the corpus fence, so a page reuses a proof only if the
//! statement that reads its token hashes also confirms it is the proof the page read.

use super::proof_store::{self, ProofRow};
use super::{PAGE, Strings, read_body, token_limit};
use checklist_store_projects::Fault;
use checklist_store_retention_effects::record_proofs::{
    self as proofs, Body, EXTRACTION_VERSION, LargeRecord, NewProof, ReadProof, SourceKey,
    TargetHashes,
};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// A proved source and every target its envelope or body names.
pub(super) struct Proven<'a> {
    pub(super) key: SourceKey,
    pub(super) family: String,
    pub(super) record_id: String,
    pub(super) inline: Vec<u8>,
    pub(super) body: Body,
    pub(super) found: HashSet<&'a str>,
}

/// `None` is a source that cannot be proved (`PURGE_LIMIT`).
pub(super) type Outcome<'a> = Option<Proven<'a>>;

pub(super) struct Plan<'t, 'a> {
    targets: &'t HashSet<&'a str>,
    limit: usize,
    hashes: TargetHashes<'a>,
}

pub(super) fn plan<'t, 'a>(targets: &'t HashSet<&'a str>) -> Plan<'t, 'a> {
    Plan {
        targets,
        limit: token_limit(targets),
        hashes: TargetHashes::new(targets),
    }
}

/// Prove every oversized record source against `targets`, reusing current
/// proofs, and drop proofs whose source is gone.
pub(super) async fn pass<'a>(
    db: &mut PgConnection,
    targets: &HashSet<&'a str>,
    on: &mut impl FnMut(Outcome<'a>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    let plan = plan(targets);
    let mut cursor = SourceKey::default();
    let (mut bound, mut stored) = (0, None);
    loop {
        let rows = proof_store::page(db, &cursor).await?;
        let done = rows.len() < PAGE as usize;
        if let Some(last) = rows.last() {
            cursor = (last.record.project.clone(), last.record.source.clone());
            stored = Some(last.proofs);
        }
        bound += rows.iter().filter(|row| row.version.is_some()).count() as i64;
        page(&plan, db, rows, on).await?;
        if done {
            return Ok(proofs::collect_orphans(db, bound, stored).await?);
        }
    }
}

async fn page<'a>(
    plan: &Plan<'_, 'a>,
    db: &mut PgConnection,
    rows: Vec<ProofRow>,
    on: &mut impl FnMut(Outcome<'a>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    let fresh: Vec<Uuid> = rows
        .iter()
        .filter(|row| row.fresh)
        .filter_map(|row| row.record.body.payload)
        .collect();
    let current = proofs::fingerprints(db, &fresh).await?;
    let read: Vec<ReadProof<'_>> = rows
        .iter()
        .filter(|row| trusted(row, &current))
        .filter_map(read_proof)
        .collect();
    let confirmed = proofs::confirmed_hits(db, &read, &plan.hashes.hashes()).await?;
    drop(read);
    for row in rows {
        let key = (row.record.project.clone(), row.record.source.clone());
        let outcome = match confirmed.get(&key) {
            Some(hits) => reuse(plan, db, row, hits).await?,
            None => rebuild(plan, db, row.record).await?,
        };
        on(outcome)?;
    }
    Ok(())
}

/// The proof a trusted row read, to confirm in the same snapshot as its hashes.
fn read_proof(row: &ProofRow) -> Option<ReadProof<'_>> {
    Some(ReadProof {
        project: &row.record.project,
        source: &row.record.source,
        payload: row.record.body.payload?,
        sha: row.record.body.sha.as_deref()?,
        fingerprint: row.fingerprint.as_deref()?,
    })
}

async fn reuse<'a>(
    plan: &Plan<'_, 'a>,
    db: &mut PgConnection,
    row: ProofRow,
    hits: &[i64],
) -> Result<Outcome<'a>, Fault> {
    let record = row.record;
    let (Some(inline), Some(family), Some(record_id)) =
        (record.inline, record.family, record.record_id)
    else {
        return Ok(None);
    };
    let Some(mut found) = settled(envelope(&inline, plan.targets, plan.limit))? else {
        return Ok(None);
    };
    let key = (record.project, record.source);
    found.extend(
        row.matched
            .iter()
            .filter_map(|t| plan.targets.get(t.as_str()).copied()),
    );
    if plan
        .hashes
        .candidates(hits)
        .any(|target| !found.contains(target))
    {
        let Some(body) = read_matches(plan, db, &key, &record.body, &row.matched).await? else {
            return Ok(None);
        };
        found.extend(body);
    }
    Ok(Some(Proven {
        key,
        family,
        record_id,
        inline,
        body: record.body,
        found,
    }))
}

/// Read a reused proof's body exactly and keep the tokens it found.
async fn read_matches<'a>(
    plan: &Plan<'_, 'a>,
    db: &mut PgConnection,
    key: &SourceKey,
    body: &Body,
    known: &[String],
) -> Result<Option<HashSet<&'a str>>, Fault> {
    let mut finder = Strings::new(plan.targets, plan.limit);
    let Some(fingerprint) = settled(read_body(db, body, &mut finder, true).await)? else {
        return Ok(None);
    };
    let new: Vec<String> = finder
        .found
        .iter()
        .filter(|token| !known.iter().any(|seen| seen == *token))
        .map(|token| (*token).to_owned())
        .collect();
    if let (false, Some(payload)) = (new.is_empty(), body.payload) {
        proofs::add_matched(db, key, (payload, &fingerprint), new).await?;
    }
    Ok(Some(finder.found))
}

/// Read a resolved source exactly and store its proof.
pub(super) async fn rebuild<'a>(
    plan: &Plan<'_, 'a>,
    db: &mut PgConnection,
    record: LargeRecord,
) -> Result<Outcome<'a>, Fault> {
    let (Some(inline), Some(family), Some(record_id)) =
        (record.inline, record.family, record.record_id)
    else {
        return Ok(None);
    };
    let Some(identity) = identity(&record.body) else {
        return Ok(None);
    };
    let Some(mut found) = settled(envelope(&inline, plan.targets, plan.limit))? else {
        return Ok(None);
    };
    let mut finder = Strings::new(plan.targets, plan.limit);
    finder.collect_hashes();
    let Some(fingerprint) = settled(read_body(db, &record.body, &mut finder, true).await)? else {
        return Ok(None);
    };
    let key = (record.project, record.source);
    let mut tokens: Vec<i64> = finder
        .hashes
        .take()
        .unwrap_or_default()
        .into_iter()
        .collect();
    tokens.sort_unstable();
    let matched = finder
        .found
        .iter()
        .map(|token| (*token).to_owned())
        .collect();
    let proof = NewProof {
        key: &key,
        family: &family,
        record_id: &record_id,
        body: identity,
        fingerprint: &fingerprint,
        tokens,
        matched,
    };
    proofs::save(db, proof).await?;
    found.extend(finder.found);
    Ok(Some(Proven {
        key,
        family,
        record_id,
        inline,
        body: record.body,
        found,
    }))
}

/// A detached body's ID, size, digest and part count, when all are known.
pub(super) fn identity(body: &Body) -> Option<(Uuid, i64, &[u8], i32)> {
    Some((
        body.payload?,
        body.bytes?,
        body.sha.as_deref()?,
        body.parts?,
    ))
}

fn trusted(row: &ProofRow, current: &HashMap<Uuid, Vec<u8>>) -> bool {
    row.fresh
        && row.version == Some(EXTRACTION_VERSION)
        && row
            .record
            .body
            .payload
            .and_then(|payload| current.get(&payload))
            .is_some_and(|now| row.fingerprint.as_ref() == Some(now))
}

fn envelope<'a>(
    inline: &[u8],
    targets: &HashSet<&'a str>,
    limit: usize,
) -> Result<HashSet<&'a str>, Fault> {
    let mut finder = Strings::new(targets, limit);
    finder.read(inline)?;
    finder.end_document()?;
    Ok(finder.found)
}

/// A `PURGE_LIMIT` refusal becomes `None`; other faults stay errors.
fn settled<T>(result: Result<T, Fault>) -> Result<Option<T>, Fault> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Fault::Rule("PURGE_LIMIT", _)) => Ok(None),
        Err(error) => Err(error),
    }
}
