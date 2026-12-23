//! The production worker turn for rounds, and commands of an agent.

use crate::identity_fixture::{PROJECT, RECOVERY_TEST_KEY};
use crate::round_fixture::{RoundFixture, fault};
use checklist_domain::identity::Audience;
use checklist_store_admission::{Receipt, ReceiptOutcome};
use checklist_store_core::Error;
use checklist_store_media_decisions::Method;
use checklist_store_runtime::identity::Mutation;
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

pub(crate) fn services(h: &RoundFixture, slice: Duration) -> OperationServices {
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

/// One worker turn, with every waiting job due.
pub(crate) async fn turn(h: &RoundFixture, services: &OperationServices) -> Result<bool, Error> {
    let due = "UPDATE checklist.worker_jobs SET available_at=clock_timestamp() WHERE state='ready'";
    sqlx::query(due).execute(&h.fixture.pool).await.unwrap();
    let identity = &h.fixture.service;
    identity
        .production_operation_turn(Uuid::new_v4(), services)
        .await
}

/// Run turns until the operation ends. Its state and the code of its error receipt.
pub(crate) async fn finish(
    h: &RoundFixture,
    services: &OperationServices,
    operation: Uuid,
) -> (String, Option<String>) {
    let mut ended = outcome(&h.fixture.pool, operation).await;
    let mut turns = 0;
    while matches!(ended.0.as_str(), "queued" | "running") {
        assert!(turns < 60, "the operation never ended");
        turn(h, services).await.expect("worker turn");
        ended = outcome(&h.fixture.pool, operation).await;
        turns += 1;
    }
    ended
}

pub(crate) async fn outcome(db: &PgPool, operation: Uuid) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT o.state,COALESCE(c.outcome_code,o.interruption_code) FROM checklist.operations o
         LEFT JOIN checklist.commands c ON (c.principal,c.command_id)=(o.principal,o.error_command_id)
         WHERE o.id=$1",
    )
    .bind(operation)
    .fetch_one(db)
    .await
    .unwrap()
}

/// Send a command as the agent of the fixture.
pub(crate) async fn send(
    h: &RoundFixture,
    decisions: &MediaDecisions,
    method: Method,
    args: &Value,
) -> Receipt {
    let access = &h.worker.access_token;
    let admission = h.fixture.service.mint(access, Audience::Agent).await;
    let admission = admission.unwrap();
    let mutation = Mutation {
        command_id: &admission.command_id.to_string(),
        admission: Some(admission.proof()),
        signature: None,
    };
    let receipt = decisions.write(access, method, PROJECT, args, mutation);
    receipt.await.map_err(fault).unwrap()
}

/// Queue the agent's deletion of `round`, which always goes step by step, and give its operation.
pub(crate) async fn delete(h: &RoundFixture, services: &OperationServices, round: &Value) -> Uuid {
    let args = json!({"round_id":round["id"],"expected_revision":round["revision"],
        "reason":"Fixture deletion"});
    let receipt = send(h, &services.decisions, Method::RoundDelete, &args).await;
    let ReceiptOutcome::Operation(operation) = receipt.outcome else {
        panic!("a deletion is accepted as an operation");
    };
    operation.id
}
