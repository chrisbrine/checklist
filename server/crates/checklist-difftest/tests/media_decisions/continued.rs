use crate::{
    harness::{Harness, Pending},
    identity_fixture::{PROJECT, Signed},
};
use checklist_store_admission::{OperationState, ReceiptBody, Terminal};
use checklist_store_media_decisions::Method as M;
use checklist_store_media_service::media_decisions::DeletionProgress;
use checklist_store_runtime::base::fixture::admission;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) async fn resumes_from_the_committed_graph() {
    let h = Harness::new().await;
    h.seed_type().await;
    let round = seed_bounded_graph(&h).await;
    let id = round["id"].as_str().unwrap();
    let (bad, rejected, old) = prepare_stale_deletion(&h, id).await;
    let (args, command, run) = start_original_cleanup(&h, &round).await;
    let status = json!({"round_id":id});
    assert_committed_prefix(&h, &run, &round, &status).await;
    assert_redacted_conflict(&h, &old).await;
    let receipt = assert_interrupted(&h, id, &run, &args, &command).await;
    let erased_id = format!("{id}-row-1");
    let (late, control) = seed_post_interruption_history(&h, &run, &erased_id).await;
    let (before_publish, finish) = continue_graph(&h, &round, &erased_id).await;
    assert_cleanup_result(&finish, &receipt, &args);
    assert_cleanup_replay(&h, (&args, &command), (&bad, &rejected), &status, &receipt).await;
    assert_private_history_retired(&h, id, &receipt, [late, before_publish], control).await;
}

async fn seed_late_history(h: &Harness, source: Uuid, member: &str) -> Uuid {
    let db = &h.fixture.pool;
    let id = Uuid::new_v4();
    let event_and_command = id.to_string();
    sqlx::query(
        "WITH clock AS (
            UPDATE checklist.installation SET event_head=event_head+1
            RETURNING event_head,statement_timestamp() AS at
         ), keys AS (
            INSERT INTO checklist.event_ids(id,seq,occurred_at)
            SELECT $2,event_head,at FROM clock RETURNING *
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,entity_kind,visibility,payload)
         SELECT id,seq,occurred_at,$1,$3,'fixture','media_fixture','media_intake_row','project',
                '{\"fixture\":\"late content\"}' FROM keys",
    )
    .bind(PROJECT).bind(&event_and_command).bind(member).execute(db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,
            admitted_at,terminal_at,replay_until,state,result,semantic_committed)
         SELECT principal,$2,project_id,'media_round_publish',sha256('late fixture'::bytea),incarnation,
            clock_timestamp(),clock_timestamp(),clock_timestamp()+interval '1 day','succeeded',
            '{\"fixture\":\"late content\"}',true
         FROM checklist.operations WHERE id=$1",
    )
    .bind(source).bind(&event_and_command).execute(db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.operations(id,principal,command_id,project_id,revision,method,incarnation,
            intent_digest,state,removal_scope,intent,created_at,started_at,terminal_at)
         SELECT $2,principal,$3,project_id,1,'media_round_publish',incarnation,
            sha256('late fixture'::bytea),'succeeded','project',
            jsonb_build_object('args',jsonb_build_object('item_id',$4::text)),
            clock_timestamp(),clock_timestamp(),clock_timestamp()
         FROM checklist.operations WHERE id=$1",
    )
    .bind(source).bind(id).bind(event_and_command).bind(member).execute(db).await.unwrap();
    id
}

async fn late_history(h: &Harness, id: Uuid) -> (String, Option<Value>, Option<Value>) {
    sqlx::query_as(
        "SELECT e.kind,c.result::jsonb,o.intent::jsonb FROM checklist.operations o
         JOIN checklist.commands c USING(principal,command_id)
         JOIN checklist.events e ON e.id=o.command_id WHERE o.id=$1",
    )
    .bind(id)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap()
}

const RECORDS: i64 = 100_000;

pub(crate) async fn measure_writer_at_admission_limit() {
    let h = Harness::new().await;
    h.seed_type().await;
    let round = seed_writer_limit(&h).await;
    let id = round["id"].as_str().unwrap();
    let args = json!({"round_id":id,"expected_revision":round["revision"],"reason":"Measure writer passes"});
    let (signed, _, mut pending) = h.start_owner_deletion(&args).await;
    time_writer_passes(&h, id, &args, &signed, &mut pending).await;
}

async fn seed_bounded_graph(h: &Harness) -> Value {
    let db = &h.fixture.pool;
    let round = h
        .canceled_round("Bounded deletion fixture", "Fixture closed")
        .await;
    let id = round["id"].as_str().unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
        SELECT $2||'-row-'||n,$1,1,'media_intake_row',$2,'{}' FROM generate_series(1,130) n",
    )
    .bind(PROJECT)
    .bind(id)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("WITH clock AS (
           UPDATE checklist.installation SET event_head=event_head+1029
           RETURNING event_head-1029 AS start,statement_timestamp() AS at
         ), keys AS (
           INSERT INTO checklist.event_ids(id,seq,occurred_at)
           SELECT '3gc-continued-'||n,clock.start+n,clock.at
           FROM clock CROSS JOIN generate_series(1,1029) n RETURNING *
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,entity_kind,visibility,payload)
         SELECT id,seq,occurred_at,$1,$2,'fixture','media_fixture','media_round','project',
                jsonb_build_object('fixture',repeat('x',17000)) FROM keys")
        .bind(PROJECT).bind(id).execute(db).await.unwrap();

    round
}

async fn prepare_stale_deletion(h: &Harness, id: &str) -> (Value, Signed, Pending) {
    let bad = json!({"round_id":id,"expected_revision":99,"reason":"Earlier stale command"});
    let (rejected, _, old) = h.start_owner_deletion(&bad).await;
    let prepared = old.prepare_deletion(h).await;
    old.finish_deletion(h, prepared).await.unwrap();

    (bad, rejected, old)
}

async fn assert_committed_prefix(h: &Harness, run: &Pending, round: &Value, status: &Value) {
    let mut prepared = run.prepare_deletion(h).await;
    let mut redacted = 0;
    let mut history_commits = 0;
    let mut interrupted = false;
    for _ in 0..40 {
        assert_eq!(
            run.advance_deletion(h, &mut prepared).await.unwrap(),
            DeletionProgress::Committed
        );
        let new_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.events WHERE id LIKE '3gc-continued-%' AND kind='media_history_redacted'",
        ).fetch_one(&h.fixture.pool).await.unwrap();
        if new_count != redacted {
            history_commits += 1;
            assert!(new_count > redacted && new_count - redacted < 1024);
            redacted = new_count;
        }
        if let Ok(current) = h.query(M::DeletionGet, status, true).await
            && current["removed_records"].as_i64().is_some_and(|n| n >= 64)
        {
            assert_partial_graph(&current, round);
            interrupted = true;
            break;
        }
    }
    assert!(
        interrupted,
        "the graph must be partly removed and committed"
    );
    assert_eq!(
        h.query(M::DecisionList, status, true).await.unwrap_err(),
        "NOT_FOUND"
    );
    assert_eq!(redacted, 1029);
    assert!(history_commits >= 2);
}

async fn assert_redacted_conflict(h: &Harness, old: &Pending) {
    let projected = old.operation(h).await;
    assert!(
        matches!(projected.state, OperationState::Failed(Terminal::Failure {
        code, body: Some(ReceiptBody::Inline(ref value))
    }) if code == "REVISION_CONFLICT" && value == &json!({"result_redacted":true}))
    );
}

async fn assert_interrupted(
    h: &Harness,
    id: &str,
    run: &Pending,
    args: &Value,
    command: &Signed,
) -> String {
    let receipt: String = sqlx::query_scalar(
        "SELECT id::text FROM checklist.storage_jobs WHERE project_id=$1 AND media_round_id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    admission(&h.fixture.store)
        .restart_operations()
        .await
        .unwrap();
    let first = run.operation(h).await;
    assert!(matches!(first.state, OperationState::Interrupted(_)));
    assert!(first.outcome_unknown && !first.recoverable);
    let retry = h.deletion_receipt(args, command).await;
    assert_eq!(retry.unwrap_err(), "OPERATION_INTERRUPTED");

    receipt
}

async fn seed_post_interruption_history(
    h: &Harness,
    run: &Pending,
    erased_id: &str,
) -> (Uuid, Uuid) {
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM checklist.media_records WHERE id=$1)"
        )
        .bind(erased_id)
        .fetch_one(&h.fixture.pool)
        .await
        .unwrap(),
        "late history must name a member already erased by a committed step"
    );
    let late = seed_late_history(h, run.id, erased_id).await;
    let control = seed_late_history(h, run.id, "unrelated-media-fixture").await;

    (late, control)
}

async fn continue_graph(h: &Harness, round: &Value, erased_id: &str) -> (Uuid, Value) {
    let fresh_args = json!({"round_id":round["id"],"expected_revision":round["revision"],"reason":"Continue the same graph"});
    let (fresh, _, fresh_run) = h.start_owner_deletion(&fresh_args).await;
    let mut prepared = fresh_run.prepare_deletion(h).await;
    for _ in 0..2 {
        assert_eq!(
            fresh_run.advance_deletion(h, &mut prepared).await.unwrap(),
            DeletionProgress::Committed
        );
    }
    let before_publish = seed_late_history(h, fresh_run.id, erased_id).await;
    assert_eq!(
        fresh_run.finish_deletion(h, prepared).await.unwrap(),
        DeletionProgress::Finished
    );
    assert_canonical_receipt(&fresh_run, h).await;
    let finish = h.deletion_receipt(&fresh_args, &fresh).await.unwrap();
    (before_publish, finish)
}

async fn assert_private_history_retired(
    h: &Harness,
    id: &str,
    receipt: &str,
    late: [Uuid; 2],
    control: Uuid,
) {
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE project_id=$1 AND (id=$2 OR round_id=$2)
           AND state IS DISTINCT FROM 'tombstone'",
    ).bind(PROJECT).bind(id).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(left, 0);
    for history in late {
        assert_eq!(
            late_history(h, history).await,
            (
                "media_history_redacted".into(),
                Some(json!({"result_redacted":true})),
                None
            )
        );
    }
    assert_eq!(
        late_history(h, control).await,
        (
            "media_fixture".into(),
            Some(json!({"fixture":"late content"})),
            Some(json!({"args":{"item_id":"unrelated-media-fixture"}}))
        )
    );
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM checklist.storage_job_items WHERE job_id=$1 AND section='delete_members')"
        )
        .bind(receipt)
        .fetch_one(&h.fixture.pool)
        .await
        .unwrap(),
        "the published receipt must not retain the private member pages"
    );
}

async fn seed_writer_limit(h: &Harness) -> Value {
    let round = h
        .canceled_round("Writer limit", "Writer limit fixture")
        .await;
    let id = round["id"].as_str().unwrap();
    let db = &h.fixture.pool;
    let existing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE project_id=$1 AND (id=$2 OR round_id=$2)",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
         SELECT 'writer-limit-'||n,$1,1,'media_intake_row',$2,'{}'
         FROM generate_series(1::bigint,$3) n",
    )
    .bind(PROJECT)
    .bind(id)
    .bind(RECORDS - existing)
    .execute(db)
    .await
    .unwrap();
    round
}

async fn writer_phase(pool: &sqlx::PgPool, id: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT COALESCE(summary->>'phase',state)
                 FROM checklist.storage_jobs WHERE project_id=$1 AND media_round_id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_optional(pool)
    .await
    .unwrap()
    .flatten()
}

async fn assert_writer_limit_result(pool: &sqlx::PgPool, id: &str, result: &Value) {
    let count = result["data"]["counts"]
        .as_object()
        .unwrap()
        .values()
        .map(|count| count.as_i64().unwrap())
        .sum::<i64>();
    assert_eq!(count, RECORDS);
    let remaining: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE project_id=$1
         AND (id=$2 OR round_id=$2) AND state IS DISTINCT FROM 'tombstone'",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(remaining, 0);
}

async fn start_original_cleanup(h: &Harness, round: &Value) -> (Value, Signed, Pending) {
    let args = json!({"round_id":round["id"],"expected_revision":round["revision"],"reason":"Original cleanup reason"});
    let (command, _, run) = h.start_owner_deletion(&args).await;
    let later = h.sign_delete(&args).await;
    let queued = h.deletion_receipt(&args, &later).await.unwrap();
    assert_eq!(queued["data"]["state"], "queued");
    (args, command, run)
}

fn assert_cleanup_result(finish: &Value, receipt: &str, args: &Value) {
    assert_eq!(finish["data"]["deleted"], true);
    assert_eq!(finish["data"]["byte_deletion_receipt_id"], receipt);
    assert_eq!(finish["data"]["reason"], args["reason"]);
    assert_eq!(finish["data"]["counts"]["media_intake_row"], 130);
    assert_eq!(finish["data"]["files"], json!([]));
}

async fn assert_cleanup_replay(
    h: &Harness,
    original: (&Value, &Signed),
    rejected: (&Value, &Signed),
    status: &Value,
    receipt: &str,
) {
    assert_eq!(
        h.deletion_receipt(original.0, original.1)
            .await
            .unwrap_err(),
        "OPERATION_INTERRUPTED"
    );
    assert_eq!(
        h.deletion_receipt(rejected.0, rejected.1)
            .await
            .unwrap_err(),
        "COMMAND_RESULT_EXPIRED"
    );
    assert_eq!(
        h.query(M::DeletionGet, status, true).await.unwrap()["byte_deletion_receipt_id"],
        receipt
    );
}

async fn time_writer_passes(
    h: &Harness,
    id: &str,
    args: &Value,
    signed: &Signed,
    pending: &mut Pending,
) {
    let start = Instant::now();
    let mut prepared = pending.prepare_deletion(h).await;
    println!("3Gc {RECORDS} records preparation: {:?}", start.elapsed());
    let mut renewed = Instant::now();
    let mut maximum = Duration::ZERO;
    for pass in 1..=5_000 {
        assert!(
            start.elapsed() < Duration::from_secs(600),
            "writer timing exceeded 600 s"
        );
        if renewed.elapsed() >= Duration::from_secs(10) {
            h.fixture.store.renew_job(&mut pending.lease).await.unwrap();
            renewed = Instant::now();
        }
        let before = Instant::now();
        let outcome = pending.advance_deletion(h, &mut prepared).await;
        // Each writer transaction opens and closes within this call. This
        // measures an upper bound that also includes dispatch and networking.
        let elapsed = before.elapsed();
        if elapsed > maximum || outcome.is_err() {
            maximum = elapsed;
            let phase = writer_phase(&h.fixture.pool, id).await;
            println!(
                "3Gc writer maximum so far: {maximum:?} at pass {pass} (phase after call: {phase:?})"
            );
        }
        let progress =
            outcome.unwrap_or_else(|error| panic!("writer pass {pass} failed: {error:?}"));
        if progress == DeletionProgress::Finished {
            let result = h.deletion_receipt(args, signed).await.unwrap();
            assert_writer_limit_result(&h.fixture.pool, id, &result).await;
            println!(
                "3Gc {RECORDS} records, {pass} passes, max writer hold <= {maximum:?}, wall {:?}",
                start.elapsed()
            );
            return;
        }
        assert_eq!(progress, DeletionProgress::Committed);
    }
    panic!("100,000-record deletion exceeded 5,000 passes");
}

fn assert_partial_graph(current: &Value, round: &Value) {
    assert_eq!(current["deletion_state"], "deleting");
    assert_eq!(current["total_records"], 132);
    assert_eq!(current["expected_revision"], round["revision"]);
}

async fn assert_canonical_receipt(fresh_run: &Pending, h: &Harness) {
    let canonical = fresh_run.operation(h).await;
    assert!(
        matches!(canonical.state, OperationState::Succeeded(ReceiptBody::Inline(data))
        if data["deletion_receipt_projection"] == true && data.get("files").is_none())
    );
}
