use crate::{
    harness::{Harness, Permit, scope},
    identity_fixture::{PROJECT, sign_command},
};
use checklist_store::{
    admission::{OperationState, ReceiptBody, Terminal},
    media_authoring::Method as A,
    media_decisions::{DeletionProgress, Method as M},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub async fn resumes_from_the_committed_graph() {
    let h = Harness::new().await;
    h.seed_type().await;
    let db = &h.fixture.pool;
    let round = h
        .author(
            A::RoundCreate,
            &json!({
                "type_id":"fixture-text","title":"Bounded deletion fixture"
            }),
        )
        .await;
    let id = round["id"].as_str().unwrap();
    let round = h
        .author(
            A::RoundCancel,
            &json!({
                "round_id":id,"expected_revision":round["revision"],"reason":"Fixture closed"
            }),
        )
        .await;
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

    let bad = json!({"round_id":id,"expected_revision":99,"reason":"Earlier stale command"});
    let rejected = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &bad).await;
    let accepted = h
        .signed_http(M::RoundDelete, &bad, &rejected)
        .await
        .unwrap();
    let old = h.start(operation_id(&accepted), false).await;
    let prepared = h
        .service
        .prepare_deletion(old.caller(), scope(), &old.run)
        .await
        .unwrap();
    h.service
        .finish_deletion(
            old.caller(),
            scope(),
            &old.run,
            &old.lease,
            &Permit,
            prepared,
        )
        .await
        .unwrap();

    let args = json!({"round_id":id,"expected_revision":round["revision"],"reason":"Original cleanup reason"});
    let command = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &args).await;
    let accepted = h
        .signed_http(M::RoundDelete, &args, &command)
        .await
        .unwrap();
    let run = h.start(operation_id(&accepted), false).await;
    let later = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &args).await;
    let queued = h.signed_http(M::RoundDelete, &args, &later).await.unwrap();
    assert_eq!(queued["data"]["state"], "queued");
    let mut prepared = h
        .service
        .prepare_deletion(run.caller(), scope(), &run.run)
        .await
        .unwrap();
    let status = json!({"round_id":id});
    let mut redacted = 0;
    let mut history_commits = 0;
    let mut interrupted = false;
    for _ in 0..40 {
        assert_eq!(
            h.service
                .advance_deletion(
                    run.caller(),
                    scope(),
                    &run.run,
                    &run.lease,
                    &Permit,
                    &mut prepared,
                )
                .await
                .unwrap(),
            DeletionProgress::Committed
        );
        let new_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.events WHERE id LIKE '3gc-continued-%' AND kind='media_history_redacted'",
        ).fetch_one(db).await.unwrap();
        if new_count != redacted {
            history_commits += 1;
            assert!(new_count > redacted && new_count - redacted < 1024);
            redacted = new_count;
        }
        if let Ok(current) = h.query(M::DeletionGet, &status, true).await
            && current["removed_records"].as_i64().is_some_and(|n| n >= 64)
        {
            assert_eq!(current["deletion_state"], "deleting");
            assert_eq!(current["total_records"], 132);
            assert_eq!(current["expected_revision"], round["revision"]);
            interrupted = true;
            break;
        }
    }
    assert!(
        interrupted,
        "the graph must be partly removed and committed"
    );
    assert_eq!(
        h.query(M::DecisionList, &status, true).await.unwrap_err(),
        "NOT_FOUND"
    );
    assert_eq!(redacted, 1029);
    assert!(history_commits >= 2);
    let projected = h
        .fixture
        .store
        .operation_get(old.caller(), scope(), old.id, &Permit)
        .await
        .unwrap();
    assert!(
        matches!(projected.state, OperationState::Failed(Terminal::Failure {
        code, body: Some(ReceiptBody::Inline(ref value))
    }) if code == "REVISION_CONFLICT" && value == &json!({"result_redacted":true}))
    );

    let receipt: String = sqlx::query_scalar(
        "SELECT id::text FROM checklist.storage_jobs WHERE project_id=$1 AND media_round_id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap();
    h.fixture.store.restart_operations().await.unwrap();
    let first = h
        .fixture
        .store
        .operation_get(run.caller(), scope(), run.id, &Permit)
        .await
        .unwrap();
    assert!(matches!(first.state, OperationState::Interrupted(_)));
    assert!(first.outcome_unknown && !first.recoverable);
    let retry = h.signed_http(M::RoundDelete, &args, &command).await;
    assert_eq!(retry.unwrap_err(), "OPERATION_INTERRUPTED");

    let erased_id = format!("{id}-row-1");
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM checklist.media_records WHERE id=$1)"
        )
        .bind(&erased_id)
        .fetch_one(db)
        .await
        .unwrap(),
        "late history must name a member already erased by a committed step"
    );
    let late = seed_late_history(&h, run.id, &erased_id).await;
    let control = seed_late_history(&h, run.id, "unrelated-media-fixture").await;

    let fresh_args = json!({"round_id":id,"expected_revision":round["revision"],"reason":"Continue the same graph"});
    let fresh = sign_command(
        &h.fixture,
        M::RoundDelete.name(),
        Some(PROJECT),
        &fresh_args,
    )
    .await;
    let accepted = h
        .signed_http(M::RoundDelete, &fresh_args, &fresh)
        .await
        .unwrap();
    let fresh_run = h.start(operation_id(&accepted), false).await;
    let mut prepared = h
        .service
        .prepare_deletion(fresh_run.caller(), scope(), &fresh_run.run)
        .await
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            h.service
                .advance_deletion(
                    fresh_run.caller(),
                    scope(),
                    &fresh_run.run,
                    &fresh_run.lease,
                    &Permit,
                    &mut prepared,
                )
                .await
                .unwrap(),
            DeletionProgress::Committed
        );
    }
    let before_publish = seed_late_history(&h, fresh_run.id, &erased_id).await;
    assert_eq!(
        h.service
            .finish_deletion(
                fresh_run.caller(),
                scope(),
                &fresh_run.run,
                &fresh_run.lease,
                &Permit,
                prepared,
            )
            .await
            .unwrap(),
        DeletionProgress::Finished
    );
    let canonical = h
        .fixture
        .store
        .operation_get(fresh_run.caller(), scope(), fresh_run.id, &Permit)
        .await
        .unwrap();
    assert!(
        matches!(canonical.state, OperationState::Succeeded(ReceiptBody::Inline(data))
        if data["deletion_receipt_projection"] == true && data.get("files").is_none())
    );
    let finish = h
        .signed_http(M::RoundDelete, &fresh_args, &fresh)
        .await
        .unwrap();
    assert_eq!(finish["data"]["deleted"], true);
    assert_eq!(finish["data"]["byte_deletion_receipt_id"], receipt);
    assert_eq!(finish["data"]["reason"], args["reason"]);
    assert_eq!(finish["data"]["counts"]["media_intake_row"], 130);
    assert_eq!(finish["data"]["files"], json!([]));
    assert_eq!(
        h.signed_http(M::RoundDelete, &args, &command)
            .await
            .unwrap_err(),
        "OPERATION_INTERRUPTED"
    );
    assert_eq!(
        h.signed_http(M::RoundDelete, &bad, &rejected)
            .await
            .unwrap_err(),
        "COMMAND_RESULT_EXPIRED"
    );
    assert_eq!(
        h.query(M::DeletionGet, &status, true).await.unwrap()["byte_deletion_receipt_id"],
        receipt
    );
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE project_id=$1 AND (id=$2 OR round_id=$2)
           AND state IS DISTINCT FROM 'tombstone'",
    ).bind(PROJECT).bind(id).fetch_one(db).await.unwrap();
    assert_eq!(left, 0);
    for history in [late, before_publish] {
        assert_eq!(
            late_history(&h, history).await,
            (
                "media_history_redacted".into(),
                Some(json!({"result_redacted":true})),
                None
            )
        );
    }
    assert_eq!(
        late_history(&h, control).await,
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
        .bind(&receipt)
        .fetch_one(db)
        .await
        .unwrap(),
        "the published receipt must not retain the private member pages"
    );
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

pub async fn measure_writer_at_admission_limit() {
    const RECORDS: i64 = 100_000;
    let h = Harness::new().await;
    h.seed_type().await;
    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Writer limit"}),
        )
        .await;
    let id = round["id"].as_str().unwrap();
    let round = h
        .author(
            A::RoundCancel,
            &json!({
                "round_id":id,"expected_revision":round["revision"],"reason":"Writer limit fixture"
            }),
        )
        .await;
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
    let args = json!({"round_id":id,"expected_revision":round["revision"],"reason":"Measure writer passes"});
    let signed = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &args).await;
    let accepted = h.signed_http(M::RoundDelete, &args, &signed).await.unwrap();
    let mut pending = h.start(operation_id(&accepted), false).await;
    let start = Instant::now();
    let mut prepared = h
        .service
        .prepare_deletion(pending.caller(), scope(), &pending.run)
        .await
        .unwrap();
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
        let outcome = h
            .service
            .advance_deletion(
                pending.caller(),
                scope(),
                &pending.run,
                &pending.lease,
                &Permit,
                &mut prepared,
            )
            .await;
        // Each writer transaction opens and closes within this call. This
        // measures an upper bound that also includes dispatch and networking.
        let elapsed = before.elapsed();
        if elapsed > maximum || outcome.is_err() {
            maximum = elapsed;
            let phase: Option<String> = sqlx::query_scalar(
                "SELECT COALESCE(summary->>'phase',state)
                 FROM checklist.storage_jobs WHERE project_id=$1 AND media_round_id=$2",
            )
            .bind(PROJECT)
            .bind(id)
            .fetch_optional(db)
            .await
            .unwrap()
            .flatten();
            println!(
                "3Gc writer maximum so far: {maximum:?} at pass {pass} (phase after call: {phase:?})"
            );
        }
        let progress =
            outcome.unwrap_or_else(|error| panic!("writer pass {pass} failed: {error:?}"));
        if progress == DeletionProgress::Finished {
            let result = h.signed_http(M::RoundDelete, &args, &signed).await.unwrap();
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
            .fetch_one(db)
            .await
            .unwrap();
            assert_eq!(remaining, 0);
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

fn operation_id(value: &Value) -> Uuid {
    serde_json::from_value(value["operation_id"].clone()).unwrap()
}
