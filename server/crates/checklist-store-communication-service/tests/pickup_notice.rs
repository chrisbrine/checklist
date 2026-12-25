use checklist_domain::identity::Audience;
use checklist_store_admission::{
    AdmissionStore, Command, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Terminal,
    authority::{Access, Authorize, Caller, IssuerKind, Scope},
    proof::{AdmissionKey, CommandDigest},
};
use checklist_store_communication_service::communication::{Author, apply, inbox};
use checklist_store_core::{Error, Identity, InitialMode, Primary, initialize, migrate};
use checklist_store_identity::CredentialIdentity;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;
use uuid::Uuid;

const PROJECT: &str = "notice-project";
const SENDER: &str = "notice-sender";
const RECIPIENT: &str = "notice-recipient";
const TICKET: &str = "notice-ticket";
const SEND: &str = "message_send";

struct FixturePolicy;
impl Authorize for FixturePolicy {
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

struct Fixture {
    db: PgPool,
    store: AdmissionStore,
}

impl Fixture {
    async fn new(db: PgPool) -> Self {
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        migrate(&db, checklist_store_migrations::migrator())
            .await
            .unwrap();
        initialize(&db, identity, InitialMode::Writable)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("pickup_notice/fixture.sql"))
            .execute(&db)
            .await
            .unwrap();
        let primary = Arc::new(Primary::for_verified_primary(db.clone(), identity));
        let key = Arc::new(AdmissionKey::new(&[7; 32]));
        Self {
            db,
            store: AdmissionStore::new(primary, key),
        }
    }

    async fn exchange(&self, target: &str, ticket: Option<&str>, replay: bool) -> Receipt {
        let caller = Caller::Issuer {
            id: SENDER,
            principal: SENDER,
            kind: IssuerKind::AgentSession,
            generation: 1,
            authority_epoch: 1,
        };
        let admission = self
            .store
            .mint_command(caller, &FixturePolicy)
            .await
            .unwrap();
        let mut args =
            json!({"body":"Original note","recipient":{"kind":"session","session_id":target}});
        if let Some(ticket) = ticket {
            args["task_id"] = json!(ticket);
        }
        let command_id = admission.command_id.to_string();
        let command = Command {
            caller,
            scope: Scope::Project {
                id: PROJECT,
                grant_generation: 1,
            },
            method: SEND,
            wire_id: &command_id,
            proof: Some(admission.proof()),
            digest: CommandDigest::from_normalized(SEND, Some(PROJECT), &args).unwrap(),
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: false,
        };
        let run = async |db: &mut PgConnection| {
            apply(db, SEND, PROJECT, &args, Author::Worker(SENDER)).await
        };
        let initial = self
            .store
            .submit(&command, &FixturePolicy, run)
            .await
            .unwrap();
        if replay {
            let replay = self
                .store
                .submit(&command, &FixturePolicy, run)
                .await
                .unwrap();
            assert_eq!(initial, replay);
        }
        initial
    }

    async fn desktop(&self, session: &str, provider: &str) {
        let scope = format!("{provider}_desktop");
        sqlx::query(
            "UPDATE checklist.identity_broker_sessions
            SET attestation=attestation || jsonb_build_object('binding_scope',$2::text)
            WHERE session_id=$1",
        )
        .bind(session)
        .bind(&scope)
        .execute(&self.db)
        .await
        .unwrap();
        sqlx::query("UPDATE checklist.sessions SET provider=$2 WHERE id=$1")
            .bind(session)
            .bind(provider)
            .execute(&self.db)
            .await
            .unwrap();
        sqlx::query("UPDATE checklist.workspace_grants w SET binding_scope=$2
            FROM checklist.identity_broker_sessions b WHERE b.session_id=$1 AND w.id=b.workspace_id")
            .bind(session)
            .bind(scope)
            .execute(&self.db)
            .await
            .unwrap();
    }

    async fn messages(&self, session: &str) -> Vec<Value> {
        let caller = CredentialIdentity {
            audience: Audience::Agent,
            id: session.into(),
            principal: session.into(),
            generation: 1,
            epoch: 1,
        };
        let raw = inbox(
            &mut self.db.acquire().await.unwrap(),
            &caller,
            Some(PROJECT),
            &[PROJECT.into()],
            false,
            Vec::new(),
        )
        .await
        .unwrap();
        serde_json::from_str::<Value>(raw.get()).unwrap()["messages"]
            .as_array()
            .unwrap()
            .clone()
    }
}

fn original(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(message))) => message,
        other => panic!("expected a committed message, got {other:?}"),
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn pickup_only_recipient_preserves_original_and_notifies_sender(db: PgPool) {
    let fixture = Fixture::new(db).await;
    fixture.desktop(SENDER, "codex").await;
    let original = original(fixture.exchange(RECIPIENT, None, false).await);
    assert_eq!(original["delivery_status"], "queued");
    assert_eq!(original["deliveries"][0]["state"], "queued");
    assert_eq!(original["deliveries"][0]["recipient_session_id"], RECIPIENT);
    let notices = fixture.messages(SENDER).await;
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["origin"], "system");
    assert_eq!(
        notices[0]["delivery_notice"],
        json!({
            "message_id": original["id"],
            "recipient_session_id": RECIPIENT,
            "reason": "not_connected",
            "delivery_status": "saved_for_pickup"
        })
    );
    let received = fixture.messages(RECIPIENT).await;
    assert_eq!(received.len(), 1);
    assert_eq!(received[0]["id"], original["id"]);
    let scoped_events: Vec<(String, String)> = sqlx::query_as(
        "SELECT visibility, visibility_key::text FROM checklist.events
        WHERE project_id=$1 AND (entity_id=$2 OR payload->>'message_id'=$2)",
    )
    .bind(PROJECT)
    .bind(notices[0]["id"].as_str().unwrap())
    .fetch_all(&fixture.db)
    .await
    .unwrap();
    assert_eq!(scoped_events, vec![("session".into(), SENDER.into()); 2]);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn desktop_enrollments_await_machine_dispatch_without_a_notice(db: PgPool) {
    let fixture = Fixture::new(db).await;
    for provider in ["codex", "claude"] {
        fixture.desktop(RECIPIENT, provider).await;
        original(fixture.exchange(RECIPIENT, Some(TICKET), false).await);
    }
    assert!(fixture.messages(SENDER).await.is_empty());
    assert_eq!(fixture.messages(RECIPIENT).await.len(), 2);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn pickup_only_sender_gets_one_notice_after_command_replay(db: PgPool) {
    let fixture = Fixture::new(db).await;
    let original = original(fixture.exchange(RECIPIENT, Some(TICKET), true).await);
    let notices = fixture.messages(SENDER).await;
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["delivery_notice"]["message_id"], original["id"]);
    assert_eq!(fixture.messages(RECIPIENT).await.len(), 1);
    assert_eq!(fixture.messages(SENDER).await, notices);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn unknown_and_closed_recipients_keep_the_existing_authority_fence(db: PgPool) {
    let fixture = Fixture::new(db).await;
    sqlx::query(
        "UPDATE checklist.sessions SET state='ended', ended_at=clock_timestamp(),
        details=jsonb_build_object('native_closure_ref','fixture-closure') WHERE id=$1",
    )
    .bind(RECIPIENT)
    .execute(&fixture.db)
    .await
    .unwrap();
    for target in [RECIPIENT, "unknown-session"] {
        let receipt = fixture.exchange(target, None, false).await;
        assert!(
            matches!(receipt.outcome, ReceiptOutcome::Terminal(Terminal::Failure { code, .. })
            if code == "FORBIDDEN")
        );
    }
    assert!(fixture.messages(SENDER).await.is_empty());
}
