use crate::{
    harness::{Harness, Permit, scope},
    identity_fixture::{PROJECT, sign_command},
};
use checklist_store::{
    admission::{OperationState, ReceiptBody, Terminal},
    media_authoring::Method as Author,
    media_decisions::Method,
};
use serde_json::{Value, json};
use uuid::Uuid;

pub async fn scoped_retirement() {
    let h = Harness::new().await;
    h.seed_type().await;
    let selected = canceled_round(&h, "Retire this history").await;
    let unrelated = canceled_round(&h, "Keep this history").await;
    let selected_args = delete_args(&selected, 1);
    let unrelated_args = delete_args(&unrelated, 1);
    let selected_failure = sign_command(
        &h.fixture,
        Method::RoundDelete.name(),
        Some(PROJECT),
        &selected_args,
    )
    .await;
    let unrelated_failure = sign_command(
        &h.fixture,
        Method::RoundDelete.name(),
        Some(PROJECT),
        &unrelated_args,
    )
    .await;

    let accepted = h
        .signed_http(Method::RoundDelete, &selected_args, &selected_failure)
        .await
        .unwrap();
    let selected_op = uuid_field(&accepted, "operation_id");
    assert_eq!(finish(&h, selected_op).await, "REVISION_CONFLICT");
    let accepted = h
        .signed_http(Method::RoundDelete, &unrelated_args, &unrelated_failure)
        .await
        .unwrap();
    let unrelated_op = uuid_field(&accepted, "operation_id");
    assert_eq!(finish(&h, unrelated_op).await, "REVISION_CONFLICT");
    let original = sqlx::query_scalar::<_, Value>(
        "SELECT c.result::jsonb FROM checklist.operations o JOIN checklist.commands c
           ON (c.principal,c.command_id)=(o.principal,o.error_command_id) WHERE o.id=$1",
    )
    .bind(unrelated_op)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();

    // An earlier version treated any detached operation result over 4 MiB
    // as related by scope. Keep the fixture just below the payload cap, so
    // selecting it would also exceed the old aggregate history budget.
    let payload = Uuid::new_v4();
    let snapshot = Uuid::new_v4();
    let detached_command = Uuid::new_v4().to_string();
    let detached_operation = Uuid::new_v4();
    let pool = &h.fixture.pool;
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

    let args = delete_args(&selected, 0);
    let signed = sign_command(&h.fixture, Method::RoundDelete.name(), Some(PROJECT), &args).await;
    let accepted = h
        .signed_http(Method::RoundDelete, &args, &signed)
        .await
        .unwrap();
    assert_eq!(
        finish(&h, uuid_field(&accepted, "operation_id")).await,
        "deleted"
    );
    assert_eq!(
        h.signed_http(Method::RoundDelete, &selected_args, &selected_failure)
            .await
            .unwrap_err(),
        "COMMAND_RESULT_EXPIRED",
    );
    assert_eq!(
        h.signed_http(Method::RoundDelete, &unrelated_args, &unrelated_failure)
            .await
            .unwrap_err(),
        "REVISION_CONFLICT",
    );
    let kept = sqlx::query_scalar::<_, Value>(
        "SELECT c.result::jsonb FROM checklist.operations o JOIN checklist.commands c
           ON (c.principal,c.command_id)=(o.principal,o.error_command_id) WHERE o.id=$1",
    )
    .bind(unrelated_op)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(kept, original);
    let detached: (Option<Uuid>, Value, Uuid) = sqlx::query_as(
        "SELECT c.payload_id,o.intent::jsonb,s.payload_id FROM checklist.operations o
         JOIN checklist.commands c ON (c.principal,c.command_id)=(o.principal,o.command_id)
         CROSS JOIN checklist.query_snapshots s WHERE o.id=$1 AND s.id=$2",
    )
    .bind(detached_operation)
    .bind(snapshot)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        detached,
        (
            Some(payload),
            json!({"args":{"round_id":unrelated["id"]}}),
            payload
        )
    );
}

async fn canceled_round(h: &Harness, title: &str) -> Value {
    let round = h
        .author(
            Author::RoundCreate,
            &json!({"type_id":"fixture-text","title":title}),
        )
        .await;
    h.author(
        Author::RoundCancel,
        &json!({"round_id":round["id"],"expected_revision":round["revision"],
        "reason":"Synthetic history fixture"}),
    )
    .await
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
    let prepared = h
        .service
        .prepare_deletion(pending.caller(), scope(), &pending.run)
        .await
        .unwrap();
    h.service
        .finish_deletion(
            pending.caller(),
            scope(),
            &pending.run,
            &pending.lease,
            &Permit,
            prepared,
        )
        .await
        .unwrap();
    let op = h
        .fixture
        .store
        .operation_get(pending.caller(), scope(), pending.id, &Permit)
        .await
        .unwrap();
    match op.state {
        OperationState::Succeeded(ReceiptBody::Inline(result)) if result["deleted"] == true => {
            "deleted".into()
        }
        OperationState::Failed(Terminal::Failure { code, .. }) => code,
        state => panic!("Unexpected operation state: {state:?}"),
    }
}
