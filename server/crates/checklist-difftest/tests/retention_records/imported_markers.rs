//! CL-706: move import recorded each legacy storage job over 2,000,000 bytes as an
//! `epic_unproven_sources` row named by its raw ID. Storage jobs are outside the
//! structural index, so nothing resolves those rows, and `preview_refs::large_records`
//! kept every closed ticket with PURGE_LIMIT. Migration 070233 retires the rows whose
//! jobs name no Epic. This test seeds production's shape and compares every closed turn
//! after the repair with the same store seeded without the rows.

use super::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use super::marker_fixture::{
    aged_ticket, detached_payload, fixture, large_record, legacy_job, managed_original,
    marker_sources, repair,
};
use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_retention::retention_records as retention;
use checklist_store_runtime::retention_records as store;
use serde_json::{Map, Value, json};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

const LARGE_RECORD_REFS: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/large_record_refs.sql");
/// The tickets of the closed-ticket sweep: done-evidence turns, then aged purges.
const DUE: [&str; 7] = [
    "de-exclusive",
    "de-accounting",
    "de-job-named",
    "de-large-named",
    "de-owner-request",
    "purge-due",
    "purge-running",
];
const AGED_DAYS: i32 = 20;

pub(crate) async fn imported_job_markers_keep_every_closed_ticket_until_the_repair() {
    let marked = seeded(true).await;
    assert_production_failure(&marked).await;
    repair(&marked).await;
    assert_repaired_rows(&marked).await;
    let after = turns(&marked).await;
    let oracle = turns(&seeded(false).await).await;
    let same = "the repaired store proves like one that never had the rows";
    assert_eq!(after, oracle, "{same}");
    assert_kept_with_specific_reasons(&after);
}

/// Production on 18 December 2026: every turn that reaches the reference proof keeps its
/// ticket with PURGE_LIMIT. The two that stop earlier keep their own reason.
async fn assert_production_failure(marked: &Fixture) {
    let markers = marker_sources(marked).await;
    assert_eq!(
        markers.len(),
        8,
        "seven legacy jobs and one oversized record"
    );
    // The failing step: `large_records` reads these rows and finds no record for the
    // jobs, so its proof refuses (PURGE_LIMIT) whatever the ticket.
    assert_eq!(large_record_rows(marked).await, (8, 7));
    let before = turns(marked).await;
    for ticket in DUE {
        let expected = match ticket {
            "de-owner-request" => "OWNER_REQUEST_PENDING",
            "purge-running" => "SOURCE_EXECUTION_ACTIVE",
            _ => "PURGE_LIMIT",
        };
        assert_eq!(before[ticket], json!({"kept": expected}), "{ticket} before");
    }
}

/// Only the oversized record's own row is left, and `large_records` resolves it.
async fn assert_repaired_rows(marked: &Fixture) {
    let remaining = marker_sources(marked).await;
    assert_eq!(
        remaining.len(),
        1,
        "only the oversized record keeps its row"
    );
    assert!(remaining[0].starts_with("source:"), "{remaining:?}");
    assert_eq!(large_record_rows(marked).await, (1, 0));
}

/// Each ticket ends with its own reason: exclusive bytes wait for a backup, named bytes
/// stay shared, and the purge removes only the record no other record names.
fn assert_kept_with_specific_reasons(after: &Value) {
    let originals = |ticket: &str| after[ticket]["originals"].clone();
    assert_eq!(originals("de-exclusive"), json!(["backup_required"]));
    // A legacy accounting job is not a reference (`job_edges.sql`).
    assert_eq!(originals("de-accounting"), json!(["backup_required"]));
    assert_eq!(originals("de-job-named"), json!(["shared_reference"]));
    // The oversized record keeps its row, and `large_records` still proves its body.
    assert_eq!(originals("de-large-named"), json!(["shared_reference"]));
    let kept = |reason: &str| json!({ "kept": reason });
    assert_eq!(after["de-owner-request"], kept("OWNER_REQUEST_PENDING"));
    assert_eq!(after["purge-running"], kept("SOURCE_EXECUTION_ACTIVE"));
    let purge = &after["purge-due"];
    assert_eq!(purge["purged"], true);
    assert_eq!(purge["notes"], json!(["note-shared"]));
    assert_eq!(purge["counts"]["retained_shared_records"], 1);
    let byte_reasons = &purge["bytes"]["retained_reasons"];
    assert_eq!(byte_reasons["backup_required"]["count"], 1);
}

/// A store in production's shape: due done-evidence and aged tickets, legacy accounting
/// jobs, and when `markers` is set, the rows move import wrote for those jobs.
async fn seeded(markers: bool) -> Fixture {
    let f = fixture().await;
    let mut tx = f.pool.begin().await.unwrap();
    let policy = ClosedPolicy {
        closed_days: 15,
        closed_purge_enabled: true,
        done_evidence_enabled: true,
    };
    retention::save_closed_policy(&mut tx, PROJECT, policy)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    seed_tickets(&f).await;
    seed_notes(&f).await;
    seed_holds(&f).await;
    seed_legacy_jobs(&f).await;
    if markers {
        sqlx::query(
            "INSERT INTO checklist.epic_unproven_sources(source_kind,source_id,source_project_id,reason)
             SELECT 'record',id,project_id,'payload_too_large' FROM checklist.storage_jobs
             WHERE id LIKE 'legacy-job-%'",
        )
        .execute(&f.pool)
        .await
        .unwrap();
    }
    f
}

async fn seed_tickets(f: &Fixture) {
    aged_ticket(f, OTHER_PROJECT, "legacy-ticket", "open", 0).await;
    for (ticket, status, age) in [
        ("legacy-ticket", "open", 0),
        ("holder-ticket", "open", 0),
        ("de-exclusive", "done", 0),
        ("de-accounting", "done", 0),
        ("de-job-named", "done", 0),
        ("de-large-named", "done", 0),
        ("de-owner-request", "done", 0),
        ("purge-due", "canceled", AGED_DAYS),
        ("purge-running", "canceled", AGED_DAYS),
    ] {
        aged_ticket(f, PROJECT, ticket, status, age).await;
    }
    for ticket in &DUE[..4] {
        let attachment = ticket.replace("de-", "att-");
        managed_original(f, ticket, &attachment).await;
    }
    managed_original(f, "purge-due", "att-purge").await;
    // An aged ticket is due only while its newest attachment and link are old too.
    sqlx::raw_sql(
        "UPDATE checklist.attachments SET created_at=clock_timestamp()-interval '20 days'
         WHERE task_id='purge-due';
         UPDATE checklist.object_references SET linked_at=clock_timestamp()-interval '20 days'
         WHERE ticket_id='purge-due'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

/// Two aged notes of the purged ticket; an open ticket's note names one of them.
async fn seed_notes(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,
             effective_audience,body,created_at)
         SELECT $1,note.id,1,note.task,'fixture','system','historical','note','all',note.body,note.at
         FROM (SELECT clock_timestamp()-make_interval(days=>$2) AS aged) t
         CROSS JOIN LATERAL (VALUES ('note-exclusive','purge-due','aged note',t.aged),
                                    ('note-shared','purge-due','aged note',t.aged),
                                    ('holder-note','holder-ticket','note-shared',clock_timestamp()))
             AS note(id,task,body,at)",
    )
    .bind(PROJECT)
    .bind(AGED_DAYS)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// A retained foreign job and an oversized record that name attachments, an open owner
/// question and a running source execution.
async fn seed_holds(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
         VALUES ('import-job',$1,1,'attachment_import','completed','{\"attachment_id\":\"att-job-named\"}')",
    )
    .bind(OTHER_PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    large_record(f, "holder-ticket", "att-large-named").await;
    sqlx::query(
        "INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
             form_revision,blocking,state,created_at,form)
         VALUES ($1,'owner-question',1,'de-owner-request','system','Fixture',1,true,'pending',clock_timestamp(),
                 '{\"title\":\"Fixture\",\"questions\":[],\"file_requests\":[],\"blocking\":true}')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details)
         VALUES ('running-exec',$1,'purge-running','source_execution',1,'running','{}')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// Production's 76 rows name 57 completed and 6 quarantined done-evidence jobs and 13
/// task-purge jobs. Their items name the attachments and objects they removed. Like each
/// of them, the body is a detached legacy payload over 2 MB and `details` is empty.
async fn seed_legacy_jobs(f: &Fixture) {
    let jobs = [
        (PROJECT, "legacy-job-1", "done_evidence", "completed"),
        (PROJECT, "legacy-job-2", "done_evidence", "completed"),
        (PROJECT, "legacy-job-3", "done_evidence", "quarantined"),
        (PROJECT, "legacy-job-4", "task_purge", "completed"),
        (PROJECT, "legacy-job-5", "task_purge", "completed"),
        (PROJECT, "legacy-job-6", "done_evidence", "completed"),
        (OTHER_PROJECT, "legacy-job-7", "done_evidence", "completed"),
    ];
    for (n, job) in jobs.into_iter().enumerate() {
        let items: Vec<Value> = (0..40)
            .map(|i| {
                let attachment = match (n, i) {
                    (0, 0) => "att-accounting".to_owned(),
                    _ => format!("legacy-att-{n}-{i}"),
                };
                json!({"object_id": Uuid::new_v4().to_string(), "attachment_id": attachment,
                       "kind": "attachment_original", "state": "removed", "task_id": "legacy-ticket"})
            })
            .collect();
        let body = json!({"cause": job.2, "state": job.3, "objects": items,
                          "settings_revision": 1, "pad": "x".repeat(2_000_000)});
        let payload = detached_payload(f, &body.to_string()).await;
        legacy_job(f, job, &json!({}), &items, Some(payload)).await;
    }
}

/// The rows of `large_record_refs.sql`, and how many of them resolve to no record.
async fn large_record_rows(f: &Fixture) -> (usize, usize) {
    let page = format!("SELECT inline IS NULL FROM ({LARGE_RECORD_REFS}) page");
    let unresolved: Vec<bool> = sqlx::query_scalar(AssertSqlSafe(page))
        .bind("")
        .bind("")
        .bind(1_000_i64)
        .fetch_all(&f.pool)
        .await
        .unwrap();
    let missing = unresolved.iter().filter(|missing| **missing).count();
    (unresolved.len(), missing)
}

/// One closed turn per due ticket, without IDs or times.
async fn turns(f: &Fixture) -> Value {
    let mut outcomes = Map::new();
    for ticket in DUE {
        let result = store::closed_turn(&f.store, PROJECT, ticket).await.unwrap();
        outcomes.insert(ticket.into(), outcome(f, ticket, &result).await);
    }
    Value::Object(outcomes)
}

async fn outcome(f: &Fixture, ticket: &str, result: &Value) -> Value {
    if let Some(reason) = result.get("reason") {
        return json!({ "kept": reason });
    }
    if result["cause"] == "done_evidence" {
        // The item reasons of the ticket's newest done-evidence job.
        let originals: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT reason FROM checklist.storage_job_items WHERE section='originals' AND job_id=(
                 SELECT id FROM checklist.storage_jobs WHERE (project_id,task_id,cause)=($1,$2,'done_evidence')
                 ORDER BY storage_order DESC LIMIT 1)
             ORDER BY ordinal",
        )
        .bind(PROJECT)
        .bind(ticket)
        .fetch_all(&f.pool)
        .await
        .unwrap();
        return json!({"summary": result["summary"], "originals": originals});
    }
    let notes: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.messages WHERE project_id=$1 AND id LIKE 'note-%' ORDER BY id",
    )
    .bind(PROJECT)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    json!({"purged": result["task"]["purged"], "counts": result["counts"],
           "bytes": result["byte_deletion"]["summary"], "notes": notes})
}
