//! CL-713 opt-in measurement (`--ignored stored_proofs_measure --nocapture`). Seeds
//! production's record families (18 December 2026: 2,141 manifests, 356 with a detached
//! body; 5,636 workflow records, 304 with one; 60 project revisions; 128 media records) and
//! 76 oversized sources spread over all five families, sized like production's 76 bodies
//! over 2,000,000 bytes (63 of 2 to 3 MB, 11 of 3 to 4 MB, 2 of 4 to 5 MB). It then times
//! retention plans three ways: a replay of the pre-CL-713 large-record SQL (page statement,
//! a full stream of every body, and the fence's primary-key check), the first plan with no
//! stored proofs, and later plans that reuse them. Each phase starts with a
//! `cl713:phase:` marker statement so a counting proxy can attribute every SQL call.

use super::identity_fixture::{Fixture, PROJECT};
use super::marker_fixture::{aged_ticket, detached_payload, managed_original};
use super::record_proofs_fixture::corpus_policy;
use checklist_store_runtime::retention_records as store;
use futures_util::TryStreamExt;
use ring::digest::{Context, SHA256};
use serde_json::{Value, json};
use std::fmt::Write;
use std::time::Instant;
use uuid::Uuid;

/// One page row of the source scan: project, source, family, record and payload.
type PageRow = (String, String, Option<String>, Option<String>, Option<Uuid>);

const LEGACY_REFS: &str = include_str!("legacy_large_record_refs.sql");
const VERIFY: &str = include_str!(
    "../../../checklist-store-retention-effects/src/record_proofs/large_record_verify.sql"
);
const PAGE: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/large_record_refs.sql");
const HITS: &str = include_str!(
    "../../../checklist-store-retention-effects/src/record_proofs/large_record_proof_hits.sql"
);
const PLANS: usize = 6;
/// Plans run after clearing every proof, so each one reads every body exactly again.
const EXACT_PLANS: usize = 2;
/// Family of each oversized source, in seeding order.
const FAMILIES: [(&str, usize); 5] = [
    ("manifests", 30),
    ("workflow_records", 30),
    ("media_records", 8),
    ("project_revisions", 4),
    ("import_records", 4),
];

#[checklist_test_pg::pg_test]
#[ignore = "opt-in CL-713 measurement; run with --ignored stored_proofs_measure --nocapture"]
async fn stored_proofs_measure() {
    let f = corpus_policy().await;
    seed_families(&f).await;
    let oversized = seed_oversized(&f).await;
    seed_plans(&f).await;
    sqlx::query("ANALYZE").execute(&f.pool).await.unwrap();

    marker(&f, "legacy").await;
    let mut legacy = Vec::new();
    for _ in 0..PLANS {
        legacy.push(legacy_plan(&f).await);
    }
    marker(&f, "cold").await;
    let cold = timed_turn(&f, 0).await;
    let first_build = storage(&f).await;
    marker(&f, "warm").await;
    let mut warm = Vec::new();
    for plan in 1..PLANS {
        warm.push(timed_turn(&f, plan).await);
    }
    let plans = warm_plans(&f).await;
    marker(&f, "exact").await;
    let mut exact = Vec::new();
    for plan in PLANS..PLANS + EXACT_PLANS {
        sqlx::query("DELETE FROM checklist.retention_record_proofs")
            .execute(&f.pool)
            .await
            .unwrap();
        exact.push(timed_turn(&f, plan).await);
    }
    marker(&f, "done").await;
    let report = json!({
        "oversized_sources": oversized,
        "legacy_plans": legacy,
        "cold_plan": cold,
        "warm_plans": warm,
        "exact_plans": exact,
        "warm_statement_plans": plans,
        "storage_after_first_build": first_build,
        "storage_after_two_rebuilds_without_vacuum": storage(&f).await,
    });
    println!("CL-713 measure {report}");
    marker(&f, "report").await;
}

async fn marker(f: &Fixture, name: &str) {
    let sql = if name == "report" {
        "SELECT 'cl713:report'".to_owned()
    } else {
        format!("SELECT 'cl713:phase:{name}'")
    };
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(&f.pool)
        .await
        .unwrap();
}

/// Production-sized families with production's share of small detached bodies.
async fn seed_families(f: &Fixture) {
    let small = detached_payload(f, &json!({"note": "x".repeat(4000)}).to_string()).await;
    let statements = [
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,
             created_at,details,payload_id)
         SELECT $1,'m-'||n,1,'holder',sha256(n::text::bytea),1,clock_timestamp(),
                jsonb_build_object('pad',repeat('m',12000)),CASE WHEN n<=356 THEN $2 END
         FROM generate_series(1,2141) n",
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details,payload_id)
         SELECT 'wf-'||n,$1,'holder','source_capture',1,'historical',
                jsonb_build_object('pad',repeat('w',4800)),CASE WHEN n<=304 THEN $2 END
         FROM generate_series(1,5636) n",
        "INSERT INTO checklist.project_revisions(project_id,id,family,revision,version,created_at,details)
         SELECT $1,'pr-'||n,'taxonomy_revision',1,n,clock_timestamp(),jsonb_build_object('pad',repeat('p',3000))
         FROM generate_series(1,60) n WHERE $2::uuid IS NOT NULL",
        "INSERT INTO checklist.media_records(id,project_id,revision,family,details)
         SELECT 'mr-'||n,$1,1,'media_review_type',jsonb_build_object('pad',repeat('r',300))
         FROM generate_series(1,128) n WHERE $2::uuid IS NOT NULL",
    ];
    for sql in statements {
        sqlx::query(sql)
            .bind(PROJECT)
            .bind(small)
            .execute(&f.pool)
            .await
            .unwrap();
    }
}

/// 76 sources of 2.0 to 5.0 MB. The first two bodies name the originals of plans 2 and 4.
async fn seed_oversized(f: &Fixture) -> Value {
    let (mut index, mut total) = (0, 0);
    for (family, count) in FAMILIES {
        for _ in 0..count {
            let size = body_size(index);
            let names: Vec<String> = match index {
                0 => vec!["att-mp-2".into()],
                1 => vec!["att-mp-4".into()],
                _ => Vec::new(),
            };
            let text = oversized_body(index, size, &names);
            total += text.len();
            let payload = detached_payload(f, &text).await;
            insert_oversized(f, family, &format!("big-{index}"), payload).await;
            index += 1;
        }
    }
    json!({"count": index, "body_bytes": total})
}

/// Production's spread: two bodies of 4 to 5 MB, eleven of 3 to 4 MB, the rest 2 to 3 MB.
fn body_size(index: usize) -> usize {
    let base = match index {
        0..2 => 4_000_000,
        2..13 => 3_000_000,
        _ => 2_000_000,
    };
    base + (index * 97 % 10) * 100_000
}

/// A legacy job body shape: one object per removed item, each with its own ID, key and digest.
fn oversized_body(index: usize, size: usize, names: &[String]) -> String {
    let mut out = String::with_capacity(size + 512);
    out.push_str("{\"cause\":\"done_evidence\",\"items\":[");
    let mut item = 0_u64;
    while out.len() < size {
        if item > 0 {
            out.push(',');
        }
        let digest = (index as u128) << 64 | u128::from(item);
        write!(
            out,
            "{{\"object_id\":\"{index:08x}-0000-4000-8000-{item:012x}\",\"key\":\"projects/p/tickets/t-{index}/attachments/a-{item}/file-{item}.bin\",\"sha256\":\"{digest:064x}\",\"size\":{item},\"state\":\"removed\"}}"
        )
        .unwrap();
        item += 1;
    }
    write!(out, "],\"names\":{}}}", Value::from(names.to_vec())).unwrap();
    out
}

async fn insert_oversized(f: &Fixture, family: &str, id: &str, payload: Uuid) {
    let sql = match family {
        "manifests" => {
            "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,payload_id)
             VALUES ($1,$2,1,'holder',sha256($2::bytea),1,clock_timestamp(),$3)"
        }
        "workflow_records" => {
            "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details,payload_id)
             VALUES ($2,$1,'holder','source_capture',1,'historical','{}',$3)"
        }
        "media_records" => {
            "INSERT INTO checklist.media_records(id,project_id,revision,family,details,payload_id)
             VALUES ($2,$1,1,'media_review_type','{}',$3)"
        }
        "project_revisions" => {
            "INSERT INTO checklist.project_revisions(project_id,id,family,revision,version,created_at,details,payload_id)
             SELECT $1,$2,'policy_revision',1,1+count(*),clock_timestamp(),'{}',$3
             FROM checklist.project_revisions WHERE project_id=$1 AND family='policy_revision'"
        }
        _ => {
            "INSERT INTO checklist.import_records(project_id,id,revision,import_receipt_id,source_namespace,
                 source_family,details,payload_id)
             VALUES ($1,$2,1,'receipt-1','fixture','record','{}',$3)"
        }
    };
    sqlx::query(sql)
        .bind(PROJECT)
        .bind(id)
        .bind(payload)
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn seed_plans(f: &Fixture) {
    for plan in 0..PLANS + EXACT_PLANS {
        let ticket = format!("mp-{plan}");
        aged_ticket(f, PROJECT, &ticket, "done", 0).await;
        managed_original(f, &ticket, &format!("att-mp-{plan}")).await;
    }
}

async fn timed_turn(f: &Fixture, plan: usize) -> Value {
    let ticket = format!("mp-{plan}");
    let start = Instant::now();
    let result = store::closed_turn(&f.store, PROJECT, &ticket)
        .await
        .unwrap();
    let ms = start.elapsed().as_secs_f64() * 1e3;
    assert_eq!(result["cause"], "done_evidence", "{result}");
    json!({"ticket": ticket, "ms": ms})
}

/// What one plan cost before CL-713 for oversized records: the prescan's page statement
/// with a full stream and SHA-256 of every resolved body, then the fence's key page and
/// primary-key check. JSON validation and token matching are left out, so this is a
/// lower bound of the old cost.
async fn legacy_plan(f: &Fixture) -> Value {
    let start = Instant::now();
    let (mut calls, mut bytes) = (0, 0);
    let mut cursor = (String::new(), String::new());
    let mut resolved = Vec::new();
    loop {
        let page: Vec<PageRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT project,source,family,record_id,payload FROM ({LEGACY_REFS}) page"
        )))
        .bind(&cursor.0)
        .bind(&cursor.1)
        .bind(64_i64)
        .fetch_all(&f.pool)
        .await
        .unwrap();
        calls += 1;
        let done = page.len() < 64;
        for (project, source, family, record, payload) in page {
            cursor = (project.clone(), source.clone());
            bytes += stream(f, payload.unwrap()).await;
            calls += 1;
            resolved.push((family.unwrap(), project, record.unwrap(), source));
        }
        if done {
            break;
        }
    }
    calls += legacy_fence(f, &resolved).await;
    json!({"ms": start.elapsed().as_secs_f64() * 1e3, "sql_calls": calls, "payload_bytes": bytes})
}

async fn stream(f: &Fixture, payload: Uuid) -> usize {
    let mut parts = sqlx::query_as::<_, (i32, Vec<u8>)>(
        "SELECT ordinal,data FROM checklist.payload_parts WHERE payload_id=$1 ORDER BY ordinal",
    )
    .bind(payload)
    .fetch(&f.pool);
    let (mut hash, mut bytes) = (Context::new(&SHA256), 0);
    while let Some((_, data)) = parts.try_next().await.unwrap() {
        bytes += data.len();
        hash.update(&data);
    }
    std::hint::black_box(hash.finish());
    bytes
}

/// The fence's key pages and one primary-key check per page, as `large_records_since` runs them.
async fn legacy_fence(f: &Fixture, resolved: &[(String, String, String, String)]) -> usize {
    let mut calls = 0;
    for page in resolved.chunks(64) {
        let keys: Vec<(String, String)> = sqlx::query_as(
            "SELECT source_project_id::text,source_id::text FROM checklist.epic_unproven_sources
             WHERE source_kind='record' AND reason='payload_too_large' ORDER BY 1,2 LIMIT 64",
        )
        .fetch_all(&f.pool)
        .await
        .unwrap();
        let column = |at: fn(&(String, String, String, String)) -> &String| {
            page.iter().map(at).cloned().collect::<Vec<String>>()
        };
        let rows = sqlx::query(VERIFY)
            .bind(column(|row| &row.0))
            .bind(column(|row| &row.1))
            .bind(column(|row| &row.2))
            .bind(column(|row| &row.3))
            .fetch_all(&f.pool)
            .await
            .unwrap();
        assert_eq!(rows.len(), page.len());
        std::hint::black_box(keys);
        calls += 2;
    }
    calls
}

/// With every source bound, the page statement reads each record by primary key and
/// never runs the oversized-payload scan; the probe reads only the GIN index.
async fn warm_plans(f: &Fixture) -> Value {
    let page = PAGE
        .replace("$1::text", "''::text")
        .replace("$2::text", "''::text")
        .replace("$3", "64");
    let page = explain(
        f,
        &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {page}"),
    )
    .await;
    let oversized_scan = page
        .iter()
        .position(|line| {
            line.contains("payloads_oversized_idx") || line.contains("Seq Scan on payloads")
        })
        .map(|at| page[at].clone());
    assert!(
        oversized_scan
            .as_deref()
            .is_none_or(|line| line.contains("never executed")),
        "{page:#?}"
    );
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan=off; SET LOCAL enable_indexscan=off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let hits = HITS
        .replace("$1::bigint[]", "ARRAY[1,2,3]::bigint[]")
        .replace("$2", "1::smallint")
        .replace("$3::text[]", "ARRAY['project']")
        .replace("$4::text[]", "ARRAY['source']")
        .replace("$5::uuid[]", "ARRAY[gen_random_uuid()]")
        .replace("$6::bytea[]", "ARRAY[sha256('payload'::bytea)]")
        .replace("$7::bytea[]", "ARRAY[sha256('parts'::bytea)]");
    let probe: Vec<String> =
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN (COSTS OFF) {hits}")))
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    tx.rollback().await.unwrap();
    assert!(
        probe
            .iter()
            .any(|line| line.contains("retention_record_proofs_tokens_idx")),
        "{probe:#?}"
    );
    json!({"page_oversized_payload_scan": oversized_scan, "page": page, "probe": probe})
}

async fn explain(f: &Fixture, sql: &str) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_all(&f.pool)
        .await
        .unwrap()
}

async fn storage(f: &Fixture) -> Value {
    let (rows, hashes, total, tokens_idx, oversized_idx): (i64, i64, i64, i64, i64) =
        sqlx::query_as(
            "SELECT count(*),COALESCE(sum(cardinality(token_hashes)),0)::bigint,
                pg_total_relation_size('checklist.retention_record_proofs'),
                pg_relation_size('checklist.retention_record_proofs_tokens_idx'),
                pg_relation_size('checklist.payloads_oversized_idx')
         FROM checklist.retention_record_proofs",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
    json!({"proofs": rows, "token_hashes": hashes, "proofs_total_bytes": total,
           "gin_bytes": tokens_idx, "payloads_oversized_idx_bytes": oversized_idx})
}
