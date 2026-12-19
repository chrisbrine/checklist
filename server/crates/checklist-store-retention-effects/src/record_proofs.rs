//! Oversized record reads and their stored reference proofs (migration 070234).
//! A write runs in a savepoint and a database refusal only skips it, so a
//! read-only, fenced or racing transaction keeps its plan and the next plan
//! reads exactly again.

mod tokens;

pub use tokens::{COLLECT_LIMIT, TargetHashes, collects, token_hash};

use sqlx::postgres::PgArguments;
use sqlx::query::Query;
use sqlx::{Connection, PgConnection, Postgres};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// One reread proof row: project, source, inline digest, payload, bytes, payload digest, parts.
type VerifyRow = (String, String, Vec<u8>, Uuid, i64, Vec<u8>, i32);

/// Bump whenever the decoded-string rules, the token bound or the token hash
/// change: every stored proof of another version is then read exactly again.
pub const EXTRACTION_VERSION: i16 = 1;

/// A source's project and source ID.
pub type SourceKey = (String, String);

/// A detached body's stored metadata.
#[derive(sqlx::FromRow)]
pub struct Body {
    pub payload: Option<Uuid>,
    pub bytes: Option<i64>,
    pub sha: Option<Vec<u8>>,
    pub parts: Option<i32>,
}

/// An oversized record source and its current record, or NULLs when unresolved.
#[derive(sqlx::FromRow)]
pub struct LargeRecord {
    pub project: String,
    pub source: String,
    pub family: Option<String>,
    pub record_id: Option<String>,
    pub inline: Option<Vec<u8>>,
    #[sqlx(flatten)]
    pub body: Body,
}

/// What a prescan's exact read of an oversized record proved: the record, and
/// the envelope digest and payload identity it read.
#[derive(PartialEq)]
pub struct ProvedLarge {
    pub family: String,
    pub record_id: String,
    pub inline_sha: Vec<u8>,
    pub payload: Uuid,
    pub bytes: i64,
    pub sha: Vec<u8>,
    pub parts: i32,
}

/// What one exact read of a body proved, to store for its source.
pub struct NewProof<'p> {
    pub key: &'p SourceKey,
    pub family: &'p str,
    pub record_id: &'p str,
    pub body: (Uuid, i64, &'p [u8], i32),
    pub fingerprint: &'p [u8],
    pub tokens: Vec<i64>,
    pub matched: Vec<String>,
}

/// One page of `payload_too_large` record source keys after `after`.
pub async fn unproven_keys(
    db: &mut PgConnection,
    after: &SourceKey,
    limit: i64,
) -> Result<Vec<SourceKey>, sqlx::Error> {
    sqlx::query_as(
        "SELECT source_project_id::text,source_id::text FROM checklist.epic_unproven_sources
         WHERE source_kind='record' AND reason='payload_too_large'
           AND (source_project_id,source_id)>($1::text COLLATE \"C\",$2::text COLLATE \"C\")
         ORDER BY source_project_id,source_id LIMIT $3",
    )
    .bind(&after.0)
    .bind(&after.1)
    .bind(limit)
    .fetch_all(db)
    .await
}

/// The proved records whose envelope digest and payload identity are still
/// current, read again by primary key under the corpus fence. It leaves out the
/// part fingerprint on purpose: it reads no `payload_parts` under the fence
/// (CL-680), and the prescan that proved these records compared it.
pub async fn unchanged(
    db: &mut PgConnection,
    proved: &HashMap<&SourceKey, &ProvedLarge>,
) -> Result<HashSet<SourceKey>, sqlx::Error> {
    let mut columns: [Vec<&str>; 4] = Default::default();
    for (key, row) in proved {
        let values = [row.family.as_str(), &key.0, &row.record_id, &key.1];
        columns
            .iter_mut()
            .zip(values)
            .for_each(|(column, value)| column.push(value));
    }
    let [families, projects, record_ids, sources] = columns;
    let rows: Vec<VerifyRow> =
        sqlx::query_as(include_str!("record_proofs/large_record_verify.sql"))
            .bind(families)
            .bind(projects)
            .bind(record_ids)
            .bind(sources)
            .fetch_all(db)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(
            |(project, source, inline_sha, payload, bytes, sha, parts)| {
                let key = (project, source);
                let current = proved.get(&key)?;
                let now = ProvedLarge {
                    family: current.family.clone(),
                    record_id: current.record_id.clone(),
                    inline_sha,
                    payload,
                    bytes,
                    sha,
                    parts,
                };
                (**current == now).then_some(key)
            },
        )
        .collect())
}

/// Resolve sources exactly from the payloads over 2,000,000 bytes.
pub async fn resolve(
    db: &mut PgConnection,
    keys: &[SourceKey],
) -> Result<Vec<LargeRecord>, sqlx::Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let (projects, sources): (Vec<&str>, Vec<&str>) = keys
        .iter()
        .map(|(project, source)| (project.as_str(), source.as_str()))
        .unzip();
    sqlx::query_as(include_str!("record_proofs/large_record_exact.sql"))
        .bind(&projects)
        .bind(&sources)
        .fetch_all(db)
        .await
}

/// Each payload's part-version fingerprint, as a full read of its parts computes it.
pub async fn fingerprints(
    db: &mut PgConnection,
    payloads: &[Uuid],
) -> Result<HashMap<Uuid, Vec<u8>>, sqlx::Error> {
    if payloads.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, Vec<u8>)> =
        sqlx::query_as(include_str!("record_proofs/large_record_parts.sql"))
            .bind(payloads)
            .fetch_all(db)
            .await?;
    Ok(rows.into_iter().collect())
}

/// A trusted proof as its page read it: source, payload identity and part fingerprint.
pub struct ReadProof<'p> {
    pub project: &'p str,
    pub source: &'p str,
    pub payload: Uuid,
    pub sha: &'p [u8],
    pub fingerprint: &'p [u8],
}

/// Each of `read` that is still the proof its page read, with its stored token hashes
/// among `hashes` (empty when it holds none). Proofs and hashes come from one statement,
/// so from one snapshot even under READ COMMITTED: a proof missing from the result
/// changed or disappeared since its page was read, and the caller reads that body
/// exactly. The probe runs in a savepoint whose rollback restores the planner settings.
pub async fn confirmed_hits(
    db: &mut PgConnection,
    read: &[ReadProof<'_>],
    hashes: &[i64],
) -> Result<HashMap<SourceKey, Vec<i64>>, sqlx::Error> {
    if read.is_empty() {
        return Ok(HashMap::new());
    }
    let projects: Vec<&str> = read.iter().map(|proof| proof.project).collect();
    let sources: Vec<&str> = read.iter().map(|proof| proof.source).collect();
    let payloads: Vec<Uuid> = read.iter().map(|proof| proof.payload).collect();
    let shas: Vec<&[u8]> = read.iter().map(|proof| proof.sha).collect();
    let fingerprints: Vec<&[u8]> = read.iter().map(|proof| proof.fingerprint).collect();
    let mut probe = db.begin().await?;
    sqlx::raw_sql("SET LOCAL enable_seqscan=off; SET LOCAL enable_indexscan=off")
        .execute(&mut *probe)
        .await?;
    let rows: Vec<(String, String, Vec<i64>)> =
        sqlx::query_as(include_str!("record_proofs/large_record_proof_hits.sql"))
            .bind(hashes)
            .bind(EXTRACTION_VERSION)
            .bind(&projects)
            .bind(&sources)
            .bind(&payloads)
            .bind(&shas)
            .bind(&fingerprints)
            .fetch_all(&mut *probe)
            .await?;
    probe.rollback().await?;
    Ok(rows
        .into_iter()
        .map(|(project, source, hits)| ((project, source), hits))
        .collect())
}

pub async fn save(db: &mut PgConnection, proof: NewProof<'_>) -> Result<(), sqlx::Error> {
    let (payload, bytes, sha, parts) = proof.body;
    let query = sqlx::query(include_str!("record_proofs/large_record_proof_save.sql"))
        .bind(&proof.key.0)
        .bind(&proof.key.1)
        .bind(EXTRACTION_VERSION)
        .bind(proof.family)
        .bind(proof.record_id)
        .bind(payload)
        .bind(bytes)
        .bind(sha)
        .bind(parts)
        .bind(proof.fingerprint)
        .bind(proof.tokens)
        .bind(proof.matched);
    best_effort(db, query).await
}

/// Record body tokens an exact read of the same proved body found.
pub async fn add_matched(
    db: &mut PgConnection,
    key: &SourceKey,
    body: (Uuid, &[u8]),
    matched: Vec<String>,
) -> Result<(), sqlx::Error> {
    let query = sqlx::query(include_str!("record_proofs/large_record_proof_matched.sql"))
        .bind(&key.0)
        .bind(&key.1)
        .bind(EXTRACTION_VERSION)
        .bind(body.0)
        .bind(matched)
        .bind(body.1);
    best_effort(db, query).await
}

/// After a pass that bound `bound` proofs, of `stored` in the table (unknown
/// when it saw no source), drop proofs whose source is no longer oversized.
pub async fn collect_orphans(
    db: &mut PgConnection,
    bound: i64,
    stored: Option<i64>,
) -> Result<(), sqlx::Error> {
    let orphaned = match stored {
        Some(stored) => stored > bound,
        None => {
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.retention_record_proofs)")
                .fetch_one(&mut *db)
                .await?
        }
    };
    if !orphaned {
        return Ok(());
    }
    let query = sqlx::query(include_str!("record_proofs/large_record_proof_gc.sql"));
    best_effort(db, query).await
}

async fn best_effort(
    db: &mut PgConnection,
    query: Query<'_, Postgres, PgArguments>,
) -> Result<(), sqlx::Error> {
    let mut savepoint = db.begin().await?;
    match query.execute(&mut *savepoint).await {
        Ok(_) => savepoint.commit().await,
        Err(sqlx::Error::Database(_)) => savepoint.rollback().await,
        Err(error) => Err(error),
    }
}
