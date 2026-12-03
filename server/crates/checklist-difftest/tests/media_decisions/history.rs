use crate::harness::Harness;
use checklist_store::admission::{OperationState, ReceiptBody, Terminal};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) async fn scoped_retirement() {
    let h = Harness::new().await;
    h.seed_type().await;
    let selected = h
        .canceled_round("Retire this history", "Synthetic history fixture")
        .await;
    let unrelated = h
        .canceled_round("Keep this history", "Synthetic history fixture")
        .await;
    let selected_args = delete_args(&selected, 1);
    let unrelated_args = delete_args(&unrelated, 1);
    let [selected_failure, unrelated_failure] =
        sign_failed_deletions(&h, [&selected_args, &unrelated_args]).await;

    record_conflict(&h, &selected_args, &selected_failure).await;
    let unrelated_op = record_conflict(&h, &unrelated_args, &unrelated_failure).await;
    let original = failure_result(&h.fixture.pool, unrelated_op).await;
    let detached = seed_detached_history(&h.fixture.pool, unrelated_op, &unrelated).await;

    retire_selected_round(&h, &selected).await;
    assert_failure_scope(
        &h,
        (&selected_args, &selected_failure),
        (&unrelated_args, &unrelated_failure),
    )
    .await;
    assert_eq!(
        failure_result(&h.fixture.pool, unrelated_op).await,
        original
    );
    detached.assert_preserved(&h.fixture.pool, &unrelated).await;
}

async fn failure_result(pool: &sqlx::PgPool, operation: Uuid) -> Value {
    sqlx::query_scalar::<_, Value>(
        "SELECT c.result::jsonb FROM checklist.operations o JOIN checklist.commands c
           ON (c.principal,c.command_id)=(o.principal,o.error_command_id) WHERE o.id=$1",
    )
    .bind(operation)
    .fetch_one(pool)
    .await
    .unwrap()
}

struct DetachedHistory {
    payload: Uuid,
    snapshot: Uuid,
    operation: Uuid,
}

async fn seed_detached_history(
    pool: &sqlx::PgPool,
    unrelated_op: Uuid,
    unrelated: &Value,
) -> DetachedHistory {
    // An earlier version treated any detached operation result over 4 MiB
    // as related by scope. Keep the fixture just below the payload cap, so
    // selecting it would also exceed the old aggregate history budget.
    let payload = Uuid::new_v4();
    let snapshot = Uuid::new_v4();
    let detached_command = Uuid::new_v4().to_string();
    let detached_operation = Uuid::new_v4();
    sqlx::query(
        "WITH blob AS (
            SELECT convert_to(jsonb_build_object('body',repeat('x',16777190))::text,'UTF8') AS bytes
         ), saved AS (
            INSERT INTO checklist.payloads(id,bytes,sha256,part_count)
            SELECT $1,octet_length(bytes),sha256(bytes),64 FROM blob RETURNING id
         )
         INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
         SELECT saved.id,i,substring(blob.bytes FROM i*262144+1 FOR 262144)
         FROM blob CROSS JOIN saved CROSS JOIN generate_series(0,63) i",
    )
    .bind(payload)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,
            admitted_at,terminal_at,replay_until,state,payload_id,semantic_committed)
         SELECT o.principal,$2,o.project_id,'media_round_publish',sha256('detached control'::bytea),o.incarnation,
            clock_timestamp(),clock_timestamp(),clock_timestamp()+interval '1 day','succeeded',$3,true
         FROM checklist.operations o WHERE o.id=$1",
    ).bind(unrelated_op).bind(&detached_command).bind(payload).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.operations(id,principal,command_id,project_id,revision,method,incarnation,
            intent_digest,state,removal_scope,intent,created_at,started_at,terminal_at)
         SELECT $2,o.principal,$3,o.project_id,3,'media_round_publish',o.incarnation,
            sha256('detached control'::bytea),'succeeded','project',
            jsonb_build_object('args',jsonb_build_object('round_id',$4::text)),
            clock_timestamp(),clock_timestamp(),clock_timestamp()
         FROM checklist.operations o WHERE o.id=$1",
    ).bind(unrelated_op).bind(detached_operation).bind(&detached_command)
    .bind(unrelated["id"].as_str().unwrap()).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.query_snapshots(id,scope_sha256,query_sha256,expires_at,payload_id)
         VALUES($1,sha256('scope'::bytea),sha256('query'::bytea),clock_timestamp()+interval '1 day',$2)",
    ).bind(snapshot).bind(payload).execute(pool).await.unwrap();

    DetachedHistory {
        payload,
        snapshot,
        operation: detached_operation,
    }
}

impl DetachedHistory {
    async fn assert_preserved(self, pool: &sqlx::PgPool, unrelated: &Value) {
        let detached: (Option<Uuid>, Value, Uuid) = sqlx::query_as(
            "SELECT c.payload_id,o.intent::jsonb,s.payload_id FROM checklist.operations o
             JOIN checklist.commands c ON (c.principal,c.command_id)=(o.principal,o.command_id)
             CROSS JOIN checklist.query_snapshots s WHERE o.id=$1 AND s.id=$2",
        )
        .bind(self.operation)
        .bind(self.snapshot)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(
            detached,
            (
                Some(self.payload),
                json!({"args":{"round_id":unrelated["id"]}}),
                self.payload
            )
        );
    }
}

fn delete_args(round: &Value, revision_delta: i64) -> Value {
    json!({"round_id":round["id"],"expected_revision":round["revision"].as_i64().unwrap()+revision_delta,
        "reason":"Synthetic history retirement"})
}

fn uuid_field(value: &Value, field: &str) -> Uuid {
    value[field].as_str().unwrap().parse().unwrap()
}

async fn finish(h: &Harness, id: Uuid) -> String {
    let pending = h.start(id, false).await;
    finish_pending(h, pending).await
}

async fn finish_pending(h: &Harness, pending: crate::harness::Pending) -> String {
    let prepared = pending.prepare_deletion(h).await;
    pending.finish_deletion(h, prepared).await.unwrap();
    let op = pending.operation(h).await;
    match op.state {
        OperationState::Succeeded(ReceiptBody::Inline(result)) if result["deleted"] == true => {
            "deleted".into()
        }
        OperationState::Failed(Terminal::Failure { code, .. }) => code,
        state => panic!("Unexpected operation state: {state:?}"),
    }
}

async fn record_conflict(
    h: &Harness,
    args: &Value,
    signed: &crate::identity_fixture::Signed,
) -> Uuid {
    let accepted = h.deletion_receipt(args, signed).await.unwrap();
    let op = uuid_field(&accepted, "operation_id");
    assert_eq!(finish(h, op).await, "REVISION_CONFLICT");
    op
}

async fn retire_selected_round(h: &Harness, selected: &Value) {
    let args = delete_args(selected, 0);
    let (_, _, pending) = h.start_owner_deletion(&args).await;
    assert_eq!(finish_pending(h, pending).await, "deleted");
}

async fn assert_failure_scope(
    h: &Harness,
    selected: (&Value, &crate::identity_fixture::Signed),
    unrelated: (&Value, &crate::identity_fixture::Signed),
) {
    assert_eq!(
        h.deletion_receipt(selected.0, selected.1)
            .await
            .unwrap_err(),
        "COMMAND_RESULT_EXPIRED",
    );
    assert_eq!(
        h.deletion_receipt(unrelated.0, unrelated.1)
            .await
            .unwrap_err(),
        "REVISION_CONFLICT",
    );
}

async fn sign_failed_deletions(
    h: &Harness,
    args: [&Value; 2],
) -> [crate::identity_fixture::Signed; 2] {
    [h.sign_delete(args[0]).await, h.sign_delete(args[1]).await]
}
