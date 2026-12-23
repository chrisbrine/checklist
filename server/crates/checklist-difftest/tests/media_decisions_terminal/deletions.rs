//! Round deletions through the production worker turn, on a disposable store (CL-828).

use crate::identity_fixture::{PROJECT, RECOVERY_TEST_KEY, sign_command};
use crate::round_fixture::{RoundFixture, fault};
use checklist_store_admission::ReceiptOutcome;
use checklist_store_core::Error;
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method;
use checklist_store_runtime::{
    media_decisions::MediaDecisions, media_intake::MediaIntake, production::OperationServices,
    project_transfer::ProjectTransfer, retention_records::Retention,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

/// The production slice. `Duration::ZERO` stops after each unit instead.
pub(crate) const SLICE: Duration = Duration::from_millis(750);

pub(crate) struct Deletions {
    pub(crate) h: RoundFixture,
    services: OperationServices,
}

impl Deletions {
    /// A store and its worker, which spends `slice` on one read of the receipts.
    pub(crate) async fn new(slice: Duration) -> Self {
        let h = RoundFixture::new().await;
        h.seed_type().await;
        let services = services(&h, slice);
        Self { h, services }
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.h.fixture.pool
    }

    /// Lose what the worker keeps in memory, as a restart does.
    pub(crate) fn restart(&mut self, slice: Duration) {
        self.services = services(&self.h, slice);
    }

    pub(crate) async fn canceled_round(&self, title: &str) -> Value {
        let round = json!({"type_id":"fixture-text","title":title});
        let round = self.h.author(A::RoundCreate, &round).await;
        let cancel = json!({"round_id":round["id"],"reason":"Fixture closed",
            "expected_revision":round["revision"]});
        self.h.author(A::RoundCancel, &cancel).await
    }

    /// Queue the owner's deletion of `round` and return its operation.
    pub(crate) async fn delete(&self, round: &Value) -> Uuid {
        let args = json!({"round_id":round["id"],"expected_revision":round["revision"],
            "reason":"Fixture deletion"});
        let fixture = &self.h.fixture;
        let method = Method::RoundDelete;
        let signed = sign_command(fixture, method.name(), Some(PROJECT), &args).await;
        let access = &fixture.owner.access_token;
        let decisions = &self.services.decisions;
        let receipt = decisions.write(access, method, PROJECT, &args, signed.mutation());
        let ReceiptOutcome::Operation(operation) = receipt.await.map_err(fault).unwrap().outcome
        else {
            panic!("a deletion is accepted as an operation");
        };
        operation.id
    }

    /// One worker turn, with every waiting job due.
    pub(crate) async fn turn(&self) -> Result<bool, Error> {
        sqlx::query(
            "UPDATE checklist.worker_jobs SET available_at=clock_timestamp() WHERE state='ready'",
        )
        .execute(self.pool())
        .await
        .unwrap();
        let identity = &self.h.fixture.service;
        identity
            .production_operation_turn(Uuid::new_v4(), &self.services)
            .await
    }

    /// Run turns until the operation ends. Its state and the code of its error receipt.
    pub(crate) async fn finish(&self, operation: Uuid) -> (String, Option<String>) {
        let mut ended = self.outcome(operation).await;
        let mut turns = 0;
        while matches!(ended.0.as_str(), "queued" | "running") {
            assert!(turns < 60, "the deletion never ended");
            self.turn().await.expect("worker turn");
            ended = self.outcome(operation).await;
            turns += 1;
        }
        ended
    }

    pub(crate) async fn outcome(&self, operation: Uuid) -> (String, Option<String>) {
        sqlx::query_as(
            "SELECT o.state,COALESCE(c.outcome_code,o.interruption_code) FROM checklist.operations o
             LEFT JOIN checklist.commands c ON (c.principal,c.command_id)=(o.principal,o.error_command_id)
             WHERE o.id=$1",
        )
        .bind(operation)
        .fetch_one(self.pool())
        .await
        .unwrap()
    }

    pub(crate) async fn round_state(&self, round: &Value) -> Option<String> {
        sqlx::query_scalar(
            "SELECT state FROM checklist.media_records WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(round["id"].as_str())
        .fetch_one(self.pool())
        .await
        .unwrap()
    }

    /// Run a turn. Once its statement that contains `text` waits for a lock, run `then` as well.
    pub(crate) async fn turn_blocked_at(
        &self,
        text: &str,
        then: impl Future<Output = ()>,
    ) -> Result<bool, Error> {
        let mut turn = std::pin::pin!(self.turn());
        tokio::select! {
            _ended = &mut turn => panic!("the turn ended before it waited: {_ended:?}"),
            () = blocked(self.pool(), text) => {}
        }
        then.await;
        turn.await
    }
}

/// Wait until the statement of some session that contains `text` waits for a lock.
async fn blocked(db: &PgPool, text: &str) {
    let mut waiting: Vec<String> = Vec::new();
    for _ in 0..400 {
        if waiting.iter().any(|query| query.contains(text)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        waiting = sqlx::query_scalar(
            "SELECT query FROM pg_stat_activity WHERE datname=current_database()
             AND wait_event_type='Lock' AND pid<>pg_backend_pid()",
        )
        .fetch_all(db)
        .await
        .unwrap();
    }
    panic!("no statement with {text} waited: {waiting:?}");
}

fn services(h: &RoundFixture, slice: Duration) -> OperationServices {
    let (store, identity) = (h.fixture.store.clone(), h.fixture.service.clone());
    let key = RECOVERY_TEST_KEY;
    OperationServices {
        intake: MediaIntake::new(identity.clone(), store.clone(), key, 1, None),
        decisions: MediaDecisions::new(store.clone(), identity.clone(), key, 1)
            .with_scan_slice(slice),
        retention: Retention::new(store.clone(), identity.clone(), key),
        transfer: ProjectTransfer::new(store, identity),
        stages: None,
        backup_schedule: None,
    }
}

/// Store a finished command of `project` whose answer is `result`.
pub(crate) async fn answer(
    db: impl sqlx::PgExecutor<'_>,
    project: Option<&str>,
    id: &str,
    result: &Value,
) {
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,
            admitted_at,terminal_at,replay_until,state,result,semantic_committed)
         SELECT 'receipt-fixture',$2,$1,'fixture',sha256('fixture'::bytea),incarnation,
            clock_timestamp(),clock_timestamp(),clock_timestamp()+interval '1 day','succeeded',$3,true
         FROM checklist.installation",
    )
    .bind(project)
    .bind(id)
    .bind(result)
    .execute(db)
    .await
    .unwrap();
}

/// The same with the answer in a payload of parts of at most `part` bytes.
pub(crate) async fn stored_answer(db: &PgPool, id: &str, raw: &str, part: i32) -> Uuid {
    let payload = Uuid::new_v4();
    sqlx::query(
        "WITH saved AS (
            INSERT INTO checklist.payloads(id,bytes,sha256,part_count)
            SELECT $1,octet_length(raw),sha256(raw),ceil(octet_length(raw)/$4::float8)::int
            FROM (SELECT convert_to($3,'UTF8') AS raw) body RETURNING id,part_count
         ), parts AS (
            INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
            SELECT id,n,substring(convert_to($3,'UTF8') FROM n*$4+1 FOR $4)
            FROM saved CROSS JOIN generate_series(0,part_count-1) n RETURNING payload_id
         )
         INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,
            admitted_at,terminal_at,replay_until,state,payload_id,semantic_committed)
         SELECT 'receipt-fixture',$2,$5,'fixture',sha256('fixture'::bytea),incarnation,
            clock_timestamp(),clock_timestamp(),clock_timestamp()+interval '1 day','succeeded',$1,true
         FROM checklist.installation WHERE EXISTS (SELECT FROM parts)",
    )
    .bind(payload)
    .bind(id)
    .bind(raw)
    .bind(part)
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    payload
}

/// Fill several pages of the receipt walk with answers that name nothing.
pub(crate) async fn unrelated_answers(db: &PgPool, count: i32) {
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,
            admitted_at,terminal_at,replay_until,state,result,semantic_committed)
         SELECT 'receipt-fixture','m-'||lpad(n::text,8,'0'),$1,'fixture',sha256('fixture'::bytea),
            incarnation,clock_timestamp(),clock_timestamp(),clock_timestamp()+interval '1 day',
            'succeeded',jsonb_build_object('n',n),true
         FROM checklist.installation CROSS JOIN generate_series(1,$2) n",
    )
    .bind(PROJECT)
    .bind(count)
    .execute(db)
    .await
    .unwrap();
}

pub(crate) async fn state(db: &PgPool, id: &str) -> (String, bool) {
    sqlx::query_as(
        "SELECT state,result IS NOT NULL OR payload_id IS NOT NULL FROM checklist.commands
         WHERE principal='receipt-fixture' AND command_id=$1",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap()
}
