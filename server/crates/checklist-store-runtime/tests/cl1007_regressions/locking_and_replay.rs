use super::{ALLOW_ISSUER, Fixture, ISSUER, OWNER_DEVICE, OWNER_PRINCIPAL, PROJECT, PROJECT_SCOPE};
use checklist_store_admission::{
    Access, Authorize, Caller, Command, CommandDigest, CommandOutcome, IssuerKind, ReceiptBody,
    ReceiptOutcome, RemovalScope, Scope, Terminal, TransactionWork,
};
use checklist_store_core::{Error, Lane};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_projects::Actor;
use checklist_store_runtime::events::{Wake, WakeListener};
use serde_json::json;
use sqlx::PgConnection;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use uuid::Uuid;

fn owner_caller() -> Caller<'static> {
    Caller::Issuer {
        principal: OWNER_PRINCIPAL,
        id: OWNER_DEVICE,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    }
}

fn agent_caller() -> Caller<'static> {
    Caller::Issuer {
        principal: super::ACTOR,
        id: ISSUER,
        kind: IssuerKind::AgentSession,
        generation: 1,
        authority_epoch: 1,
    }
}

fn build_command<'a>(
    caller: Caller<'a>,
    method: &'a str,
    wire_id: &'a str,
    proof: Option<&'a str>,
    step: i64,
) -> Command<'a> {
    Command {
        caller,
        scope: PROJECT_SCOPE,
        method,
        wire_id,
        proof,
        digest: CommandDigest::from_normalized(method, Some(PROJECT), &json!({"step": step}))
            .unwrap(),
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    }
}

fn sample_event(id: Uuid, kind: &str) -> EventDraft {
    EventDraft {
        id,
        project_id: Some(PROJECT.into()),
        entity_id: Some("ent-1".into()),
        actor: super::ACTOR.into(),
        kind: kind.into(),
        entity_kind: Some("task".into()),
        entity_revision: Some(1),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({"ok": true}),
    }
}

async fn expect_wake(listener: &mut WakeListener, expected: Wake) {
    let actual = tokio::time::timeout(Duration::from_secs(2), listener.next())
        .await
        .expect("timed out waiting for PG NOTIFY wake")
        .expect("wake listener returned error");
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn epic_delete_restores_statement_timeout_to_5s_never_zero() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    let actor = Actor {
        principal: super::ACTOR.into(),
        issuer: ISSUER.into(),
        generation: 1,
        proof: None,
        key_version: 0,
        command_id: String::new(),
    };
    let (mut tx, _) = fx.store.primary().begin(Lane::Write).await.unwrap();
    let mut create_events = Vec::new();
    let created = checklist_store_projects::epics::write(
        &mut tx,
        PROJECT,
        "epic_create",
        &json!({"name": "Disposable Epic"}),
        &actor,
        &mut create_events,
    )
    .await
    .unwrap();
    finish_transaction(tx, create_events, false).await.unwrap();
    let epic_id = created["id"].as_str().unwrap().to_owned();

    let (mut tx, _) = fx.store.primary().begin(Lane::Write).await.unwrap();
    sqlx::query(
        "SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let mut del_events = Vec::new();
    let deleted = checklist_store_projects::epics::delete(
        &mut tx,
        PROJECT,
        &json!({"epic_id": epic_id, "expected_revision": 1}),
        &actor,
        &mut del_events,
    )
    .await
    .unwrap();
    assert_eq!(deleted["deleted"], true);
    let timeout_setting: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(timeout_setting, "5s");
    finish_transaction(tx, del_events, false).await.unwrap();
}

#[tokio::test]
async fn owner_device_replay_retries_transient_lock_timeout_across_receipt_unavailable() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    let caller = owner_caller();
    let adm = fx.store.mint_command(caller, &ALLOW_ISSUER).await.unwrap();
    let wire_id = adm.command_id.to_string();
    let cmd = build_command(
        caller,
        "owner_replay_fixture",
        &wire_id,
        Some(adm.proof()),
        1,
    );
    let initial = fx
        .store
        .submit(&cmd, &ALLOW_ISSUER, async |_| {
            Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(json!({"queued": true})),
            }))
        })
        .await
        .unwrap();
    let ReceiptOutcome::Operation(op) = &initial.outcome else {
        panic!("expected queued operation");
    };
    let op_id = op.id;

    let locker_pool = fx.pool.clone();
    let holder = tokio::spawn(async move {
        let mut lock_tx = locker_pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM checklist.operations WHERE id = $1 FOR UPDATE")
            .bind(op_id)
            .fetch_one(&mut *lock_tx)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1520)).await;
        lock_tx.rollback().await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(60)).await;

    let replay_cmd = Command { proof: None, ..cmd };
    let replayed = fx
        .store
        .submit(&replay_cmd, &ALLOW_ISSUER, async |_| {
            panic!("replay must not re-apply")
        })
        .await
        .expect("OwnerDevice replay must retry transient 55P03 across ReceiptUnavailable");
    holder.await.unwrap();
    assert_eq!(replayed, initial);
}

#[tokio::test]
async fn allocate_events_inlines_pg_notify_single_and_multipage_and_rollback() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    let mut listener = WakeListener::connect(&fx.url).await.unwrap();

    let (tx, _) = fx.store.primary().begin(Lane::Write).await.unwrap();
    finish_transaction(tx, vec![sample_event(Uuid::new_v4(), "single_page")], true)
        .await
        .unwrap();
    expect_wake(&mut listener, Wake::Changes).await;
    expect_wake(&mut listener, Wake::Jobs).await;

    let (tx, _) = fx.store.primary().begin(Lane::Write).await.unwrap();
    let batch: Vec<_> = (0..205)
        .map(|_| sample_event(Uuid::new_v4(), "multi_page"))
        .collect();
    finish_transaction(tx, batch, false).await.unwrap();
    expect_wake(&mut listener, Wake::Changes).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.next())
            .await
            .is_err()
    );

    let (tx, _) = fx.store.primary().begin(Lane::Write).await.unwrap();
    finish_transaction(tx, Vec::new(), true).await.unwrap();
    expect_wake(&mut listener, Wake::Jobs).await;
}

struct CountingPrepPolicy(Arc<AtomicUsize>);

impl Authorize for CountingPrepPolicy {
    fn prepares_new(&self) -> bool {
        true
    }
    async fn prepare_new(&self, _: &mut PgConnection) -> Result<(), Error> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    async fn authorize(
        &self,
        _: &mut PgConnection,
        _: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        Ok(())
    }
}

async fn submit_ok(
    fx: &Fixture,
    cmd: &Command<'_>,
    policy: &impl Authorize,
    value: i64,
) -> checklist_store_admission::Receipt {
    fx.store
        .submit(cmd, policy, async move |_| {
            Ok(TransactionWork::new(CommandOutcome::Complete(
                Terminal::Success(ReceiptBody::Inline(json!({"ok": value}))),
            )))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn submit_once_combined_probes_handle_fresh_prep_replay_and_race() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    let caller = agent_caller();
    let prep_calls = Arc::new(AtomicUsize::new(0));
    let policy = CountingPrepPolicy(prep_calls.clone());

    let adm1 = fx.store.mint_command(caller, &policy).await.unwrap();
    let id1 = adm1.command_id.to_string();
    let cmd1 = build_command(caller, "prep_method", &id1, Some(adm1.proof()), 1);
    let r1 = submit_ok(&fx, &cmd1, &policy, 1).await;
    assert_eq!(prep_calls.load(Ordering::Relaxed), 1);
    let r1_replay = fx
        .store
        .submit(&cmd1, &policy, async |_| panic!("must replay"))
        .await
        .unwrap();
    assert_eq!(r1_replay, r1);
    assert_eq!(prep_calls.load(Ordering::Relaxed), 1);

    let adm2 = fx.store.mint_command(caller, &ALLOW_ISSUER).await.unwrap();
    let id2 = adm2.command_id.to_string();
    let cmd2 = build_command(caller, "fast_method", &id2, Some(adm2.proof()), 2);
    let (a, b) = tokio::join!(
        submit_ok(&fx, &cmd2, &ALLOW_ISSUER, 2),
        submit_ok(&fx, &cmd2, &ALLOW_ISSUER, 2),
    );
    assert_eq!(a, b);
}
