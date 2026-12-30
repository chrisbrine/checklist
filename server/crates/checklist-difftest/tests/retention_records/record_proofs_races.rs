//! CL-713 rework: the fenced READ COMMITTED pass with no prescan (the cleanup worker's
//! `recheck_ticket_item`) while another transaction saves or deletes stored proofs, as
//! unfenced prescans do. Each statement of that pass has its own snapshot, so the pass
//! must never use token hashes read from another snapshot than the proof it trusted,
//! and must never read a missing probe row as "no hits". A missed reference here would
//! admit a referenced original for deletion.

use super::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use super::marker_fixture::detached_payload;
use super::mock_s3::MockS3;
use super::recheck_fixture::{init_recheck_fixture, seed_done_ticket_with_backup};
use super::record_proofs::blocked_by;
use checklist_store_core::Error;
use checklist_store_retention::retention_records as retention;
use checklist_store_runtime::retention_records as store;
use serde_json::Value;
use uuid::Uuid;

/// The attachment the oversized bodies name in the race tests.
const ATTACHMENT: &str = "race-att";

struct Race {
    f: Fixture,
    s3: MockS3,
    job: String,
    object: Uuid,
    /// The oversized workflow records, in the order a pass pages their sources.
    records: Vec<String>,
}

/// `count` oversized workflow records of the other project share one body that names
/// nothing; each has a stored proof. The done ticket's backed-up original `attachment`
/// has a done-evidence job, and with no reference it is admitted.
async fn race(count: i32, attachment: &str) -> Race {
    let f = init_recheck_fixture().await;
    let s3 = MockS3::start(None).await;
    let object = seed_done_ticket_with_backup(&f, &s3, "done-race", attachment, 7).await;
    let filler = detached_payload(&f, &oversized(&[])).await;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details,payload_id)
         SELECT 'race-'||lpad(n::text,3,'0'),$1,'foreign-holder','source_capture',1,'historical','{}',$2
         FROM generate_series(1,$3) n",
    )
    .bind(OTHER_PROJECT)
    .bind(filler)
    .bind(count)
    .execute(&f.pool)
    .await
    .unwrap();
    let records = source_order(&f).await;
    for record in &records {
        store_proof(&f.pool, record, None).await;
    }
    let turn = store::closed_turn(&f.store, PROJECT, "done-race")
        .await
        .unwrap();
    let job = turn["id"].as_str().unwrap().to_owned();
    let race = Race {
        f,
        s3,
        job,
        object,
        records,
    };
    assert!(
        race.recheck().await.is_ok(),
        "an unreferenced original is admitted"
    );
    race
}

impl Race {
    /// The cleanup worker's exact recheck in its own READ COMMITTED transaction.
    async fn recheck(&self) -> Result<(), Error> {
        let mut tx = self.f.pool.begin().await.unwrap();
        let result =
            retention::recheck_ticket_item(&mut tx, PROJECT, &self.job, self.object, None).await;
        tx.rollback().await.unwrap();
        result.map(|_| ())
    }

    /// Point `record` at a new body naming `token`.
    async fn name(&self, record: &str, token: &str) {
        let payload = detached_payload(&self.f, &oversized(&[token])).await;
        sqlx::query(
            "UPDATE checklist.workflow_records SET revision=revision+1,payload_id=$2 WHERE id=$1",
        )
        .bind(record)
        .bind(payload)
        .execute(&self.f.pool)
        .await
        .unwrap();
    }
}

fn oversized(refs: &[&str]) -> String {
    let refs = Value::from(refs.to_vec());
    format!("{{\"pad\":\"{}\",\"refs\":{refs}}}", "x".repeat(2_000_100))
}

async fn source_order(f: &Fixture) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT w.id::text FROM checklist.epic_unproven_sources u
         JOIN checklist.workflow_records w ON w.project_id=u.source_project_id
          AND checklist.epic_reference_source_id('workflow_records','record',jsonb_build_object('id',w.id))
              =u.source_id
         WHERE u.source_kind='record' AND u.reason='payload_too_large'
         ORDER BY u.source_project_id,u.source_id",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap()
}

/// Store the proof of `record`'s current body that a concurrent prescan would commit:
/// its identity, part fingerprint and, when given, the hash of the one target it names.
/// The other strings of these bodies are never targets, so their hashes are left out.
async fn store_proof<'e>(db: impl sqlx::PgExecutor<'e>, record: &str, token: Option<&str>) {
    sqlx::query(
        "INSERT INTO checklist.retention_record_proofs(source_project_id,source_id,extraction_version,
             family,record_id,payload_id,payload_bytes,payload_sha256,payload_parts,parts_fingerprint,
             token_hashes,matched_tokens)
         SELECT w.project_id,checklist.epic_reference_source_id('workflow_records','record',
                    jsonb_build_object('id',w.id)),1,'workflow_records',w.id,b.id,b.bytes,b.sha256,b.part_count,
                (SELECT sha256(convert_to(string_agg(','||pp.ordinal::text||':'||pp.xmin::text,''
                                                     ORDER BY pp.ordinal),'UTF8'))
                 FROM checklist.payload_parts pp WHERE pp.payload_id=b.id),
                CASE WHEN $2::text IS NULL THEN '{}'::bigint[] ELSE
                     ARRAY[('x'||encode(substr(sha256(convert_to($2::text,'UTF8')),1,8),'hex'))::bit(64)::bigint]
                END,'{}'
         FROM checklist.workflow_records w JOIN checklist.payloads b ON b.id=w.payload_id
         WHERE w.id=$1
         ON CONFLICT (source_project_id,source_id) DO UPDATE SET
             extraction_version=1,payload_id=EXCLUDED.payload_id,payload_bytes=EXCLUDED.payload_bytes,
             payload_sha256=EXCLUDED.payload_sha256,payload_parts=EXCLUDED.payload_parts,
             parts_fingerprint=EXCLUDED.parts_fingerprint,token_hashes=EXCLUDED.token_hashes,
             matched_tokens='{}'",
    )
    .bind(record)
    .bind(token)
    .execute(db)
    .await
    .unwrap();
}

/// A gate transaction holding `lock` and its backend ID.
async fn gate(f: &Fixture, lock: &str) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut gate = f.pool.begin().await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(lock.to_owned()))
        .execute(&mut *gate)
        .await
        .unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *gate)
        .await
        .unwrap();
    (gate, pid)
}

/// One source, trusted when its page is read. A concurrent GC deletes its proof before
/// the pass reads the part fingerprints (its first `payload_parts` access), so the hash
/// probe that follows finds no row. The pass must read the body exactly, find the
/// attachment and keep the original.
#[checklist_test_pg::pg_test]
async fn a_proof_deleted_after_its_page_is_read_exactly() {
    let race = race(2, ATTACHMENT).await;
    let named = &race.records[0];
    race.name(named, ATTACHMENT).await;
    store_proof(&race.f.pool, named, Some(ATTACHMENT)).await;
    let (mut gate, pid) = gate(
        &race.f,
        "LOCK TABLE checklist.payload_parts IN ACCESS EXCLUSIVE MODE",
    )
    .await;
    let gc = async {
        blocked_by(&race.f.pool, pid).await;
        sqlx::query("DELETE FROM checklist.retention_record_proofs WHERE record_id=$1")
            .bind(named)
            .execute(&mut *gate)
            .await
            .unwrap();
        gate.commit().await.unwrap();
    };
    let (outcome, ()) = tokio::join!(race.recheck(), gc);
    assert!(
        matches!(outcome, Err(Error::RetentionUnproved)),
        "{outcome:?}"
    );
    assert!(matches!(
        race.recheck().await,
        Err(Error::RetentionUnproved)
    ));
}

/// 66 sources, so two pages. The first source is trusted, so page 1 probes the hashes;
/// the second must be read again and stored, and that write waits for a gate. The gate
/// then commits the proof of a page-2 source whose new body names the attachment, as a
/// concurrent prescan would. Page 2 must use hashes read with its own proofs.
#[checklist_test_pg::pg_test]
async fn a_proof_saved_after_the_first_page_is_probed_with_its_page() {
    let race = race(66, ATTACHMENT).await;
    let (stale, late) = (&race.records[1], &race.records[65]);
    sqlx::query(
        "UPDATE checklist.retention_record_proofs SET extraction_version=99 WHERE record_id=$1",
    )
    .bind(stale)
    .execute(&race.f.pool)
    .await
    .unwrap();
    race.name(late, ATTACHMENT).await;
    let (mut gate, pid) = gate(
        &race.f,
        "LOCK TABLE checklist.retention_record_proofs IN SHARE MODE",
    )
    .await;
    let save = async {
        blocked_by(&race.f.pool, pid).await;
        store_proof(&mut *gate, late, Some(ATTACHMENT)).await;
        gate.commit().await.unwrap();
    };
    let (outcome, ()) = tokio::join!(race.recheck(), save);
    assert!(
        matches!(outcome, Err(Error::RetentionUnproved)),
        "{outcome:?}"
    );
    assert!(matches!(
        race.recheck().await,
        Err(Error::RetentionUnproved)
    ));
}

/// A body whose stored SHA-256 is right but which is not JSON stores no proof and keeps
/// every closed ticket with PURGE_LIMIT, plan after plan.
#[checklist_test_pg::pg_test]
async fn an_invalid_body_with_a_valid_digest_stores_no_proof() {
    let race = race(1, ATTACHMENT).await;
    let record = &race.records[0];
    let broken = format!("{{\"pad\":\"{}\"", "x".repeat(2_000_100));
    let payload = detached_payload(&race.f, &broken).await;
    sqlx::query(
        "UPDATE checklist.workflow_records SET revision=revision+1,payload_id=$2 WHERE id=$1",
    )
    .bind(record)
    .bind(payload)
    .execute(&race.f.pool)
    .await
    .unwrap();
    for (ticket, number) in [("done-invalid-1", 81), ("done-invalid-2", 82)] {
        let attachment = format!("{ticket}-att");
        seed_done_ticket_with_backup(&race.f, &race.s3, ticket, &attachment, number).await;
        let turn = store::closed_turn(&race.f.store, PROJECT, ticket)
            .await
            .unwrap();
        assert_eq!(turn["reason"], "PURGE_LIMIT", "{turn}");
    }
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.retention_record_proofs WHERE payload_id=$1",
    )
    .bind(payload)
    .fetch_one(&race.f.pool)
    .await
    .unwrap();
    assert_eq!(stored, 0);
    assert!(matches!(
        race.recheck().await,
        Err(Error::RetentionUnproved)
    ));
}

/// The original's object key is over 512 bytes, so no stored hash can answer for it. A
/// warm proof of a body naming that key must still be read exactly.
#[checklist_test_pg::pg_test]
async fn a_target_outside_the_hashed_domain_reads_a_warm_proof_body() {
    let attachment = format!("long-{}", "k".repeat(470));
    let race = race(1, &attachment).await;
    let key: String = sqlx::query_scalar("SELECT object_key FROM checklist.objects WHERE id=$1")
        .bind(race.object)
        .fetch_one(&race.f.pool)
        .await
        .unwrap();
    assert!(key.len() > 512, "{}", key.len());
    let record = &race.records[0];
    race.name(record, &key).await;
    store_proof(&race.f.pool, record, None).await;
    assert!(matches!(
        race.recheck().await,
        Err(Error::RetentionUnproved)
    ));
}
