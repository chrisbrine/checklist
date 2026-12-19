//! CL-713 fixture: oversized records of all five record families in both projects,
//! fresh done-evidence and purge tickets for each round, and a full-scan oracle that
//! decodes every envelope and body itself.

use super::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use super::marker_fixture::{aged_ticket, detached_payload, fixture, managed_original};
use super::recheck_fixture::set_closed_policy;
use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_runtime::{Store, retention_records as store};
use serde_json::{Map, Value, json};
use sqlx::AssertSqlSafe;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

/// Rounds whose tickets the record bodies can name.
pub(crate) const ROUNDS: usize = 10;
/// Done tickets per round; ticket `k` owns attachment slot `k`.
pub(crate) const SLOTS: usize = 6;
const AGED_DAYS: i32 = 20;
const PAD: usize = 2_100_000;

/// Each oversized source: family, project, record ID and the slot its body names.
/// Both projects hold a manifest `m-big`, so its source ID is the same in each.
pub(crate) const SOURCES: [(&str, &str, &str, Option<usize>); 6] = [
    ("workflow_records", PROJECT, "wf-big", Some(0)),
    ("manifests", PROJECT, "m-big", Some(1)),
    ("manifests", OTHER_PROJECT, "m-big", Some(2)),
    ("project_revisions", PROJECT, "pr-big", Some(3)),
    ("import_records", PROJECT, "ir-big", None),
    ("media_records", PROJECT, "mr-big", Some(4)),
];

pub(crate) fn attachment(round: usize, slot: usize) -> String {
    format!("att-r{round}-{slot}")
}

/// A body over the index bound naming `refs` after the padding. With `escaped`, each
/// reference spells its first letter as a `\u` escape.
pub(crate) fn body(refs: &[String], escaped: bool) -> String {
    let refs: Vec<String> = refs
        .iter()
        .map(|token| match (escaped, token.split_at(1)) {
            (true, (first, rest)) => format!("\"\\u{:04x}{rest}\"", u32::from(first.as_bytes()[0])),
            (false, _) => Value::from(token.as_str()).to_string(),
        })
        .collect();
    format!(
        "{{\"pad\":\"{}\",\"refs\":[{}]}}",
        "x".repeat(PAD),
        refs.join(",")
    )
}

/// The references a source's body names in every round.
pub(crate) fn slot_refs(project: &str, id: &str, slot: Option<usize>) -> Vec<String> {
    let mut refs: Vec<String> = slot
        .map(|slot| (0..ROUNDS).map(|round| attachment(round, slot)).collect())
        .unwrap_or_default();
    if (project, id) == (PROJECT, "m-big") {
        refs.extend((0..ROUNDS).map(|round| format!("note-r{round}-a")));
    }
    refs
}

/// Two projects with an open holder ticket each, the closed policy, an import receipt
/// and the six oversized sources.
pub(crate) async fn corpus() -> Fixture {
    let f = corpus_policy().await;
    for (family, project, id, slot) in SOURCES {
        let text = body(&slot_refs(project, id, slot), family == "project_revisions");
        let payload = detached_payload(&f, &text).await;
        insert_record(&f, family, project, id, payload).await;
    }
    f
}

/// Two projects with an open holder ticket each, the closed policy and an import receipt.
pub(crate) async fn corpus_policy() -> Fixture {
    let f = fixture().await;
    let policy = ClosedPolicy {
        closed_days: 15,
        closed_purge_enabled: true,
        done_evidence_enabled: true,
    };
    set_closed_policy(&f, policy).await;
    for project in [PROJECT, OTHER_PROJECT] {
        aged_ticket(&f, project, "holder", "open", 0).await;
    }
    execute(
        &f,
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,details)
         VALUES ('receipt-1',$1,'holder','import_receipt',1,'{}')",
        PROJECT,
    )
    .await;
    f
}

async fn insert_record(f: &Fixture, family: &str, project: &str, id: &str, payload: Uuid) {
    let sql = match family {
        "workflow_records" => {
            "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details,payload_id)
             VALUES ($2,$1,'holder','source_capture',1,'historical','{}',$3)"
        }
        "manifests" => {
            "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,payload_id)
             VALUES ($1,$2,1,'holder',sha256($2::bytea),1,clock_timestamp(),$3)"
        }
        "project_revisions" => {
            "INSERT INTO checklist.project_revisions(project_id,id,family,revision,version,created_at,details,payload_id)
             VALUES ($1,$2,'policy_revision',1,1,clock_timestamp(),'{}',$3)"
        }
        "import_records" => {
            "INSERT INTO checklist.import_records(project_id,id,revision,import_receipt_id,source_namespace,
                 source_family,details,payload_id)
             VALUES ($1,$2,1,'receipt-1','fixture','record','{}',$3)"
        }
        _ => {
            "INSERT INTO checklist.media_records(id,project_id,revision,family,details,payload_id)
             VALUES ($2,$1,1,'media_review_type','{}',$3)"
        }
    };
    sqlx::query(sql)
        .bind(project)
        .bind(id)
        .bind(payload)
        .execute(&f.pool)
        .await
        .unwrap();
}

/// Point a source at a new detached body.
pub(crate) async fn replace_body(f: &Fixture, family: &str, project: &str, id: &str, text: &str) {
    let payload = detached_payload(f, text).await;
    let sql = format!(
        "UPDATE checklist.{family} SET revision=revision+1,payload_id=$3 WHERE project_id=$1 AND id=$2"
    );
    sqlx::query(AssertSqlSafe(sql))
        .bind(project)
        .bind(id)
        .bind(payload)
        .execute(&f.pool)
        .await
        .unwrap();
}

/// The fresh due tickets of `round`: done tickets with one managed original each, and
/// an aged canceled ticket with two aged notes.
pub(crate) async fn seed_round(f: &Fixture, round: usize) {
    for slot in 0..SLOTS {
        let ticket = format!("r{round}-d{slot}");
        aged_ticket(f, PROJECT, &ticket, "done", 0).await;
        managed_original(f, &ticket, &attachment(round, slot)).await;
    }
    let purge = format!("r{round}-p");
    aged_ticket(f, PROJECT, &purge, "canceled", AGED_DAYS).await;
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,
             effective_audience,body,created_at)
         SELECT $1,'note-r'||$2||'-'||n,1,$3,'fixture','system','historical','note','all','aged note',
                clock_timestamp()-make_interval(days=>$4)
         FROM unnest(ARRAY['a','b']) AS n",
    )
    .bind(PROJECT)
    .bind(round.to_string())
    .bind(&purge)
    .bind(AGED_DAYS)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// Run every due ticket of `round` once, in order, through `primary`.
pub(crate) async fn run_round(f: &Fixture, primary: &Store, round: usize) -> Value {
    let mut out = Map::new();
    for slot in 0..SLOTS {
        let ticket = format!("r{round}-d{slot}");
        let result = store::closed_turn(primary, PROJECT, &ticket).await.unwrap();
        out.insert(ticket.clone(), outcome(f, round, &ticket, &result).await);
    }
    let purge = format!("r{round}-p");
    let result = store::closed_turn(primary, PROJECT, &purge).await.unwrap();
    out.insert(purge.clone(), outcome(f, round, &purge, &result).await);
    Value::Object(out)
}

pub(crate) async fn outcome(f: &Fixture, round: usize, ticket: &str, result: &Value) -> Value {
    if let Some(reason) = result.get("reason") {
        return json!({ "kept": reason });
    }
    if result["cause"] == "done_evidence" {
        let originals: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT i.reason FROM checklist.storage_job_items i JOIN checklist.storage_jobs j ON j.id=i.job_id
             WHERE (j.project_id,j.task_id,j.cause)=($1,$2,'done_evidence') AND i.section='originals'
             ORDER BY i.ordinal",
        )
        .bind(PROJECT)
        .bind(ticket)
        .fetch_all(&f.pool)
        .await
        .unwrap();
        return json!({ "originals": originals });
    }
    let notes: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.messages WHERE project_id=$1 AND id LIKE $2 ORDER BY id",
    )
    .bind(PROJECT)
    .bind(format!("note-r{round}-%"))
    .fetch_all(&f.pool)
    .await
    .unwrap();
    json!({ "purged": result["task"]["purged"], "notes": notes })
}

/// What a full scan of every current oversized envelope and body decides for `round`.
pub(crate) async fn expected(f: &Fixture, round: usize) -> Value {
    let (tokens, intact) = oracle(f).await;
    let mut out = Map::new();
    for slot in 0..SLOTS {
        let reason = if tokens.contains(&attachment(round, slot)) {
            "shared_reference"
        } else {
            "backup_required"
        };
        let value = match intact {
            true => json!({ "originals": [reason] }),
            false => json!({ "kept": "PURGE_LIMIT" }),
        };
        out.insert(format!("r{round}-d{slot}"), value);
    }
    let shared = format!("note-r{round}-a");
    let notes: Vec<&String> = [&shared]
        .into_iter()
        .filter(|n| tokens.contains(*n))
        .collect();
    let purge = match intact {
        true => json!({ "purged": true, "notes": notes }),
        false => json!({ "kept": "PURGE_LIMIT" }),
    };
    out.insert(format!("r{round}-p"), purge);
    Value::Object(out)
}

/// Every decoded string of the current oversized envelopes and bodies, and whether
/// every body matches its stored size, digest and part count and parses as JSON.
pub(crate) async fn oracle(f: &Fixture) -> (HashSet<String>, bool) {
    let rows: Vec<(String, Vec<u8>, bool)> = sqlx::query_as(
        "WITH docs AS (
             SELECT to_jsonb(r)::text AS envelope,r.payload_id FROM checklist.manifests r
             UNION ALL SELECT to_jsonb(r)::text,r.payload_id FROM checklist.project_revisions r
             UNION ALL SELECT to_jsonb(r)::text,r.payload_id FROM checklist.workflow_records r
             UNION ALL SELECT to_jsonb(r)::text,r.payload_id FROM checklist.import_records r
             UNION ALL SELECT to_jsonb(r)::text,r.payload_id FROM checklist.media_records r)
         SELECT d.envelope,string_agg(pp.data,''::bytea ORDER BY pp.ordinal),
                sha256(string_agg(pp.data,''::bytea ORDER BY pp.ordinal))=b.sha256
                AND count(*)=b.part_count AND sum(octet_length(pp.data))=b.bytes
         FROM docs d JOIN checklist.payloads b ON b.id=d.payload_id AND b.bytes>2000000
         JOIN checklist.payload_parts pp ON pp.payload_id=b.id
         GROUP BY d.envelope,b.id,b.sha256,b.part_count,b.bytes",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    let mut tokens = HashSet::new();
    let mut intact = true;
    for (envelope, body, matches) in rows {
        walk(&serde_json::from_str(&envelope).unwrap(), &mut tokens);
        match serde_json::from_slice::<Value>(&body) {
            Ok(doc) if matches => walk(&doc, &mut tokens),
            _ => intact = false,
        }
    }
    (tokens, intact)
}

fn walk(value: &Value, tokens: &mut HashSet<String>) {
    match value {
        Value::String(text) => {
            tokens.insert(text.clone());
        }
        Value::Array(items) => items.iter().for_each(|item| walk(item, tokens)),
        Value::Object(map) => map.iter().for_each(|(key, item)| {
            tokens.insert(key.clone());
            walk(item, tokens);
        }),
        _ => {}
    }
}

/// Each stored proof by project, family and record: when an exact read last stored it,
/// and its extraction version. Recording newly matched tokens keeps `verified_at`.
pub(crate) async fn proofs(f: &Fixture) -> BTreeMap<String, (String, i16)> {
    let rows: Vec<(String, String, i16)> = sqlx::query_as(
        "SELECT source_project_id||'/'||family||'/'||record_id,verified_at::text,extraction_version
         FROM checklist.retention_record_proofs",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(key, verified, version)| (key, (verified, version)))
        .collect()
}

pub(crate) fn proof_key(family: &str, project: &str, id: &str) -> String {
    format!("{project}/{family}/{id}")
}

pub(crate) async fn execute(f: &Fixture, sql: &str, project: &str) {
    sqlx::query(AssertSqlSafe(sql.to_owned()))
        .bind(project)
        .execute(&f.pool)
        .await
        .unwrap();
}
