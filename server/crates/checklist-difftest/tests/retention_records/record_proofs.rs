//! CL-713: stored proofs of oversized records (migration 070234). Every round runs fresh
//! closed-ticket turns (done evidence and a purge) and compares them with a full scan of
//! every current envelope and body. Between rounds the corpus changes the way the live
//! store can: body and envelope edits, deletion, a part rewritten in place, a wrong
//! digest, proofs of an older extraction version, broken bindings, missing proofs, a
//! record published between the prescan and the fence, and a restarted store.

use super::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use super::marker_fixture::detached_payload;
use super::record_proofs_fixture::{
    SOURCES, attachment, body, corpus, execute, expected, outcome, proof_key, proofs, replace_body,
    run_round, seed_round, slot_refs,
};
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::Identity;
use checklist_store_runtime::{Store, retention_records as store};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

type Proofs = BTreeMap<String, (String, i16)>;

async fn round(f: &Fixture, number: usize) -> Value {
    seed_round(f, number).await;
    let want = expected(f, number).await;
    let got = run_round(f, &f.store, number).await;
    assert_eq!(got, want, "round {number} differs from the full scan");
    got
}

fn reason(outcome: &Value, ticket: &str) -> Value {
    let found = &outcome[ticket];
    match found["originals"][0].as_str() {
        Some(reason) => Value::from(reason),
        None => found["kept"].clone(),
    }
}

/// The proofs an exact read stored since `before`, and the ones that disappeared.
fn rewritten(before: &Proofs, after: &Proofs) -> Vec<String> {
    let mut changed: Vec<String> = after
        .iter()
        .filter(|(key, row)| before.get(*key) != Some(row))
        .map(|(key, _)| key.clone())
        .collect();
    changed.extend(
        before
            .keys()
            .filter(|key| !after.contains_key(*key))
            .cloned(),
    );
    changed.sort();
    changed
}

fn all_current(rows: &Proofs) -> bool {
    rows.values().all(|(_, version)| *version == 1)
}

#[checklist_test_pg::pg_test]
async fn stored_proofs_follow_every_change_like_a_full_scan() {
    let f = corpus().await;
    cold_and_warm_rounds(&f).await;
    body_and_envelope_edits(&f).await;
    cross_project_identity(&f).await;
    stale_and_missing_proofs(&f).await;
    deletion_and_digest_mismatch(&f).await;
}

/// The first plans store every proof; the next round rewrites none.
async fn cold_and_warm_rounds(f: &Fixture) {
    let cold = round(f, 0).await;
    assert_cold(&cold);
    let first = proofs(f).await;
    assert_eq!(
        first.len(),
        SOURCES.len(),
        "the first plans store every proof"
    );
    assert!(all_current(&first));
    round(f, 1).await;
    assert_eq!(rewritten(&first, &proofs(f).await), Vec::<String>::new());
}

/// Every family and the escaped body name their slot; slot 5 stays exclusive.
fn assert_cold(cold: &Value) {
    for slot in 0..5 {
        assert_eq!(reason(cold, &format!("r0-d{slot}")), "shared_reference");
    }
    assert_eq!(reason(cold, "r0-d5"), "backup_required");
    assert_eq!(cold["r0-p"]["notes"], json!(["note-r0-a"]));
}

/// A new body moves the workflow record's references from slot 0 to slot 5 and
/// rewrites only its proof. An envelope edit then names slot 0 again; the body
/// and its proof stay as they are.
async fn body_and_envelope_edits(f: &Fixture) {
    let unchanged = proofs(f).await;
    let wf = ("workflow_records", PROJECT, "wf-big");
    let refs = slot_refs(PROJECT, "x", Some(5));
    replace_body(f, wf.0, wf.1, wf.2, &body(&refs, false)).await;
    round(f, 2).await;
    let after_body = proofs(f).await;
    assert_eq!(
        rewritten(&unchanged, &after_body),
        [proof_key(wf.0, wf.1, wf.2)]
    );
    execute(
        f,
        "UPDATE checklist.manifests SET details=jsonb_build_object('named',
             (SELECT jsonb_agg('att-r'||n||'-0') FROM generate_series(0,9) n))
         WHERE project_id=$1 AND id='m-big'",
        PROJECT,
    )
    .await;
    round(f, 3).await;
    assert_eq!(
        rewritten(&after_body, &proofs(f).await),
        Vec::<String>::new()
    );
}

/// Both projects hold manifest `m-big` under one source ID. Dropping the other
/// project's references changes only that project's proof and decisions.
async fn cross_project_identity(f: &Fixture) {
    let before = proofs(f).await;
    replace_body(f, "manifests", OTHER_PROJECT, "m-big", &body(&[], false)).await;
    round(f, 4).await;
    let after = proofs(f).await;
    assert_eq!(
        rewritten(&before, &after),
        [proof_key("manifests", OTHER_PROJECT, "m-big")]
    );
}

/// Proofs of another extraction version, a binding to another record and a missing
/// proof (as a backfill that stopped part way leaves them) are each proved again
/// exactly and stored at the current version.
async fn stale_and_missing_proofs(f: &Fixture) {
    let edits = [
        "UPDATE checklist.retention_record_proofs SET extraction_version=99
         WHERE source_project_id=$1 AND family='project_revisions'",
        "UPDATE checklist.retention_record_proofs SET record_id='another-record'
         WHERE source_project_id=$1 AND family='media_records'",
        "DELETE FROM checklist.retention_record_proofs WHERE source_project_id=$1 AND family='import_records'",
        "UPDATE checklist.retention_record_proofs SET parts_fingerprint=sha256('stale'::bytea)
         WHERE source_project_id=$1 AND family='workflow_records'",
    ];
    for sql in edits {
        execute(f, sql, PROJECT).await;
    }
    let malformed = sqlx::query(
        "UPDATE checklist.retention_record_proofs SET token_hashes=token_hashes||NULL::bigint
         WHERE source_project_id=$1 AND family='manifests'",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await;
    assert!(
        malformed.is_err(),
        "a proof with a NULL token hash is refused"
    );
    let before = proofs(f).await;
    round(f, 5).await;
    let after = proofs(f).await;
    assert_eq!(after.len(), SOURCES.len());
    assert!(all_current(&after), "{after:?}");
    let mut want = vec![
        proof_key("import_records", PROJECT, "ir-big"),
        proof_key("media_records", PROJECT, "another-record"),
        proof_key("media_records", PROJECT, "mr-big"),
        proof_key("project_revisions", PROJECT, "pr-big"),
        proof_key("workflow_records", PROJECT, "wf-big"),
    ];
    want.sort();
    assert_eq!(rewritten(&before, &after), want);
}

/// A deleted source loses its proof. A part rewritten in place, and a payload whose
/// stored digest no longer matches, refuse the proof until they are repaired.
async fn deletion_and_digest_mismatch(f: &Fixture) {
    execute(
        f,
        "DELETE FROM checklist.workflow_records WHERE project_id=$1 AND id='wf-big'",
        PROJECT,
    )
    .await;
    round(f, 6).await;
    let after_delete = proofs(f).await;
    assert_eq!(after_delete.len(), SOURCES.len() - 1);
    corrupt_and_repair(f).await;
    let healed = proofs(f).await;
    assert_eq!(healed.len(), SOURCES.len() - 1);
    assert!(all_current(&healed));
}

/// Rounds 7 to 9: a part rewritten in place, then a wrong stored digest, each
/// refused with `PURGE_LIMIT`; a new body then proves again.
async fn corrupt_and_repair(f: &Fixture) {
    let part = "UPDATE checklist.payload_parts SET data=set_byte(data,10,$2)
        WHERE ordinal=0 AND payload_id=(SELECT payload_id FROM checklist.manifests
                                        WHERE project_id=$1 AND id='m-big')";
    set_part(f, part, 121).await;
    assert_eq!(reason(&round(f, 7).await, "r7-d1"), "PURGE_LIMIT");
    // Repairing the byte rewrites the part again, so the proof is read anew.
    set_part(f, part, 120).await;
    let digest = "UPDATE checklist.payloads SET sha256=sha256(sha256)
        WHERE id=(SELECT payload_id FROM checklist.project_revisions WHERE project_id=$1 AND id='pr-big')";
    execute(f, digest, PROJECT).await;
    assert_eq!(reason(&round(f, 8).await, "r8-p"), "PURGE_LIMIT");
    let refs = slot_refs(PROJECT, "pr-big", Some(3));
    replace_body(
        f,
        "project_revisions",
        PROJECT,
        "pr-big",
        &body(&refs, true),
    )
    .await;
    round(f, 9).await;
}

async fn set_part(f: &Fixture, sql: &str, byte: i32) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(PROJECT)
        .bind(byte)
        .execute(&f.pool)
        .await
        .unwrap();
}

/// Concurrent first plans both prove and store, a record published while a plan waits
/// for the fence is proved under the fence, and a restarted store reuses the proofs.
#[checklist_test_pg::pg_test]
async fn concurrent_plans_publication_and_restart_match_a_full_scan() {
    let f = corpus().await;
    concurrent_first_plans(&f).await;
    late_publication(&f).await;
    restart_reuses_proofs(&f).await;
}

async fn concurrent_first_plans(f: &Fixture) {
    seed_round(f, 0).await;
    let want = expected(f, 0).await;
    let (a, b) = two_turns(f, "r0-d0", "r0-d1").await;
    assert_eq!(outcome(f, 0, "r0-d0", &a).await, want["r0-d0"]);
    assert_eq!(outcome(f, 0, "r0-d1", &b).await, want["r0-d1"]);
    assert_eq!(proofs(f).await.len(), SOURCES.len());
}

/// Two closed turns run at once, before any proof exists.
async fn two_turns(f: &Fixture, first: &str, second: &str) -> (Value, Value) {
    let (a, b) = tokio::join!(
        store::closed_turn(&f.store, PROJECT, first),
        store::closed_turn(&f.store, PROJECT, second),
    );
    (a.unwrap(), b.unwrap())
}

async fn late_publication(f: &Fixture) {
    seed_round(f, 1).await;
    let turn = publish_behind_the_fence(f, "r1-d5", &attachment(1, 5)).await;
    assert_eq!(turn["cause"], "done_evidence");
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT i.reason FROM checklist.storage_job_items i JOIN checklist.storage_jobs j ON j.id=i.job_id
         WHERE (j.project_id,j.task_id,j.cause)=($1,'r1-d5','done_evidence') AND i.section='originals'",
    )
    .bind(PROJECT)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(reason.as_deref(), Some("shared_reference"));
    assert_eq!(proofs(f).await.len(), SOURCES.len() + 1);
}

async fn restart_reuses_proofs(f: &Fixture) {
    let before = proofs(f).await;
    let restarted = restarted(f).await;
    seed_round(f, 2).await;
    let want = expected(f, 2).await;
    let got = run_round(f, &restarted, 2).await;
    assert_eq!(got, want, "a restarted store decides like a full scan");
    assert_eq!(rewritten(&before, &proofs(f).await), Vec::<String>::new());
}

/// Publish a new oversized manifest naming `token` once `ticket`'s turn, past its
/// prescan, waits for the project removal fence that this session holds.
async fn publish_behind_the_fence(f: &Fixture, ticket: &str, token: &str) -> Value {
    let mut holder = f.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.project_removal_fences
         WHERE project_id=$1 FOR UPDATE",
    )
    .bind(PROJECT)
    .fetch_one(&mut *holder)
    .await
    .unwrap();
    let publish = async {
        blocked_by(&f.pool, pid).await;
        let payload: Uuid = detached_payload(f, &body(&[token.to_owned()], false)).await;
        sqlx::query(
            "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,
                 created_at,payload_id)
             VALUES ($1,'m-late',1,'holder',sha256('late'::bytea),1,clock_timestamp(),$2)",
        )
        .bind(PROJECT)
        .bind(payload)
        .execute(&f.pool)
        .await
        .unwrap();
        holder.commit().await.unwrap();
    };
    let (turn, ()) = tokio::join!(store::closed_turn(&f.store, PROJECT, ticket), publish);
    turn.unwrap()
}

/// Until another session waits for a lock that backend `pid` holds.
pub(crate) async fn blocked_by(pool: &sqlx::PgPool, pid: i32) {
    for _ in 0..2_000 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("no session waited for backend {pid}");
}

/// A second store on the same database, as after a service restart: new pool, no
/// state from the first store.
async fn restarted(f: &Fixture) -> Store {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(12)
        .connect_with(f.pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let (server_id, incarnation): (Uuid, Uuid) =
        sqlx::query_as("SELECT server_id,incarnation FROM checklist.installation")
            .fetch_one(&pool)
            .await
            .unwrap();
    let identity = Identity {
        server_id,
        incarnation,
    };
    Store::for_verified_primary(pool, identity, AdmissionKey::new(&[53; 32]))
}
