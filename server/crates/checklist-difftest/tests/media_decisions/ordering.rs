use crate::{
    harness::{Harness, Permit, fault, scope, success},
    identity_fixture::PROJECT,
    scenarios::publication,
};
use checklist_store::{
    admission::{OperationState, ReceiptOutcome},
    media_authoring::Method as A,
    media_decisions::{DeletionProgress, Method as M},
};
use serde_json::{Value, json};
use std::{future::Future, time::Duration};

pub async fn competing_writers(h: &Harness) {
    for link_first in [false, true] {
        let (round, item, decision) = open(h).await;
        let changes = h.decide(M::Decide, &decision).await.unwrap();
        let item = read_item(h, &round["id"], &item).await;
        let mut withdraw = observation(&round);
        withdraw["items"] = json!([{"item_id":item["id"],"expected_revision":item["revision"],
            "decision_id":changes["decisions"][0]["id"]}]);
        let mut link = withdraw.clone();
        link["observed_context_token"] =
            h.header(&round["id"], true).await["observed_context_token"].clone();
        link["reason"] = json!("Competing exact follow-up");
        let owner = async { h.decide(M::Withdraw, &withdraw).await };
        let worker = async { success(h.worker_command(M::FollowUp, &link).await.unwrap()) };
        let (withdrawn, linked) = if link_first {
            let (linked, withdrawn) = ordered(h, "link first", worker, owner).await;
            (withdrawn, linked)
        } else {
            ordered(h, "withdrawal first", owner, worker).await
        };
        let (decisions, links) = counts(h, &round["id"]).await;
        if link_first {
            assert_eq!(withdrawn.unwrap_err(), "MEDIA_DECISION_IN_USE");
            assert!(linked.is_ok());
            assert_eq!((decisions, links), (1, 1));
        } else {
            assert!(withdrawn.is_ok());
            assert_eq!(linked.unwrap_err(), "REVISION_CONFLICT");
            assert_eq!((decisions, links), (2, 0));
        }
    }

    for decision_first in [false, true] {
        let (round, _, decision) = open(h).await;
        let cancel = json!({"round_id":round["id"],"expected_revision":round["revision"],
            "reason":"Competing exact cancellation"});
        let decide = async { h.decide(M::Decide, &decision).await };
        let close = async { h.author(A::RoundCancel, &cancel).await };
        let (outcome, closed) = if decision_first {
            ordered(h, "decision first", decide, close).await
        } else {
            let (closed, outcome) = ordered(h, "closure first", close, decide).await;
            (outcome, closed)
        };
        assert_eq!(closed["state"], "canceled");
        if decision_first {
            assert!(outcome.is_ok());
            assert_eq!(counts(h, &round["id"]).await, (1, 0));
        } else {
            assert!(matches!(
                outcome.unwrap_err().as_str(),
                "REVISION_CONFLICT" | "MEDIA_MANIFEST_CHANGED" | "MEDIA_CONTEXT_CHANGED"
            ));
            assert_eq!(counts(h, &round["id"]).await, (0, 0));
        }
        if decision_first {
            worker_delete(h, &closed, &decision).await;
        }
    }
}

async fn worker_delete(h: &Harness, closed: &Value, decision: &Value) {
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let args = json!({"round_id":closed["id"],"expected_revision":closed["revision"],"reason":"Worker deletion"});
    let receipt = h.worker_command(M::RoundDelete, &args).await.unwrap();
    let ReceiptOutcome::Operation(operation) = receipt.outcome else {
        panic!("worker deletion must be accepted");
    };
    let run = h.start(operation.id, true).await;
    let prepared = h
        .service
        .prepare_deletion(run.caller(), scope(), &run.run)
        .await
        .unwrap();
    let deletion = async {
        let result = h
            .service
            .finish_deletion(
                run.caller(),
                scope(),
                &run.run,
                &run.lease,
                &Permit,
                prepared,
            )
            .await;
        let state = h
            .fixture
            .store
            .operation_get(run.caller(), scope(), run.id, &Permit)
            .await
            .unwrap()
            .state;
        (result, state)
    };
    let competing_decision = async { h.decide(M::Decide, decision).await };
    let ((outcome, _), decision) =
        ordered(h, "worker deletion first", deletion, competing_decision).await;
    assert_eq!(outcome.unwrap(), DeletionProgress::Finished);
    assert!(decision.is_err());
    let replay = h
        .worker_write(M::RoundDelete, &args, &receipt.command_id, None)
        .await
        .unwrap();
    let ReceiptOutcome::Operation(replayed) = replay.outcome else {
        panic!("worker replay result");
    };
    assert_eq!(replayed.id, operation.id);
    assert!(matches!(replayed.state, OperationState::Succeeded(_)));
    assert_eq!(counts(h, &closed["id"]).await, (0, 0));
}

async fn open(h: &Harness) -> (Value, Value, Value) {
    let draft = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Concurrent review"}),
        )
        .await;
    let item = h
        .author(
            A::ItemCreate,
            &json!({"round_id":draft["id"],"title":"Fixture take",
        "candidates":[{"slots":[{"slot_id":"text","text":"Synthetic take"}]}]}),
        )
        .await;
    let published = success(
        h.publish(&publication(&h.preview(&draft["id"]).await), false)
            .await
            .0,
    )
    .unwrap();
    let mut round = h.header(&draft["id"], false).await;
    assert_eq!(round["state"], "open");
    round["manifest"] = published["manifest"].clone();
    let id = item["id"].clone();
    let item = read_item(h, &draft["id"], &id).await;
    let mut decision = observation(&round);
    decision["disposition"] = json!("changes_requested");
    decision["items"] = json!([{"item_id":id,"expected_revision":item["revision"],
        "target_id":item["target"]["id"],"review_basis_signature":item["target"]["review_basis_signature"]}]);
    (round, id, decision)
}

fn observation(round: &Value) -> Value {
    json!({"round_id":round["id"],"expected_revision":round["revision"],
        "observed_context_token":round["observed_context_token"],
        "manifest_id":round["manifest"]["id"],"manifest_digest":round["manifest"]["digest"]})
}

async fn read_item(h: &Harness, round: &Value, item: &Value) -> Value {
    h.fixture
        .service
        .read_media(
            &h.fixture.owner.access_token,
            A::ItemGet,
            PROJECT,
            &json!({"round_id":round,"item_id":item}),
        )
        .await
        .map_err(fault)
        .unwrap()
        .data
}

async fn counts(h: &Harness, round: &Value) -> (i64, i64) {
    sqlx::query_as(
        "SELECT count(*) FILTER (WHERE family='media_owner_decision'),
        count(*) FILTER (WHERE family='media_rework_link')
        FROM checklist.media_records WHERE project_id=$1 AND round_id=$2",
    )
    .bind(PROJECT)
    .bind(round.as_str())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap()
}

async fn hold_project(h: &Harness) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut tx = h.fixture.pool.begin().await.unwrap();
    sqlx::query(
        "SELECT project_id FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(PROJECT)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    (tx, pid)
}

async fn waiting_writers(h: &Harness, fence: i32, count: i64, case: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "WITH RECURSIVE blocked(pid) AS (
                    VALUES($1::integer)
                    UNION
                    SELECT active.pid FROM pg_stat_activity active JOIN blocked predecessor
                      ON predecessor.pid=ANY(pg_blocking_pids(active.pid))
                    WHERE active.datname=current_database() AND active.wait_event_type='Lock'
                 ) SELECT count(*)-1 FROM blocked",
            )
            .bind(fence)
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
            if waiting >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{case}: {count} writers reach the project-work fence"));
}

async fn ordered<A: std::fmt::Debug, B: std::fmt::Debug>(
    h: &Harness,
    case: &str,
    first: impl Future<Output = A>,
    second: impl Future<Output = B>,
) -> (A, B) {
    let (tx, fence) = hold_project(h).await;
    let mut first = std::pin::pin!(first);
    tokio::select! {
        value = &mut first => panic!("{case}: first writer completed before release: {value:?}"),
        () = waiting_writers(h, fence, 1, case) => {}
    }
    let mut second = std::pin::pin!(second);
    tokio::select! {
        value = &mut first => panic!("{case}: first writer completed before release: {value:?}"),
        value = &mut second => panic!("{case}: second writer completed before release: {value:?}"),
        () = waiting_writers(h, fence, 2, case) => {}
    }
    tx.commit().await.unwrap();
    tokio::join!(first, second)
}
