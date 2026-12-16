#[path = "wake_stream_case.rs"]
mod wake_stream_case;

use super::super::{Case, DesktopProvider, TASK, active_claim, case::receipt};
use crate::identity_fixture::{Key, PROJECT, native_binding, sign_command};
use checklist_api::communication;
use checklist_domain::communication::{ProtectedNotice, container_relay::WakeContext};
use checklist_store_communication::messages::{ProtectedMessage, append_protected, append_verdict};
use checklist_store_projects::Actor;
use checklist_store_runtime::desktop_observations::DeliveryHint;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const TRIAGE: &str = "wake-fixture-triage";

pub(super) async fn container_case() -> Case {
    Case::with_binding(DesktopProvider::Claude, true, true, Key::new(), |binding| {
        binding.binding_scope = "claude_container".into();
    })
    .await
}

pub(super) async fn owner_send(case: &Case, args: Value) -> Value {
    let args =
        communication::decode_command_args("message_send", &serde_json::to_vec(&args).unwrap())
            .unwrap();
    let signed = sign_command(
        &case.fixture,
        "message_send",
        Some(PROJECT),
        args.normalized(),
    )
    .await;
    receipt(
        communication::owner_write_composed(
            &case.fixture.service,
            &case.fixture.owner.access_token,
            Some(PROJECT),
            &args,
            signed.mutation(),
            None,
        )
        .await
        .unwrap(),
    )
}

pub(super) async fn seed_triage_and_orchestrator(case: &Case) {
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES ($1,$2,'D-T1',1,'Pass 30')",
    )
    .bind(PROJECT)
    .bind(TRIAGE)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,session_id,
            authorization_generation,state,started_at)
         VALUES ($1,'wake-orch',1,$2,$3,1,'active',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(TRIAGE)
    .bind(&case.target.session_id)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
}

async fn enroll_peer(case: &Case, label: &str) -> checklist_store_identity::Credentials {
    let key = Key::new();
    let mut binding = native_binding();
    binding.provider = "codex".into();
    binding.binding_scope = "codex_container".into();
    binding.workspace_id = "peer-container-root".into();
    binding.root_ref = "peer-root-ref".into();
    binding.conversation = Uuid::new_v4().to_string();
    binding.capabilities = ["session_inbox", "message_send", "message_ack"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let machine =
        super::super::case::approve_machine(&case.fixture, "peer-machine", &key, &binding).await;
    let peer = case.fixture.agent(&key, &machine, &binding).await;
    sqlx::query(
        "UPDATE checklist.sessions SET details=jsonb_build_object('label',$2::text) WHERE id=$1",
    )
    .bind(&peer.issuer_id)
    .bind(label)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    peer
}

async fn drain_hints(case: &Case, after: i64) -> (i64, Vec<DeliveryHint>) {
    let service = case.fixture.service.access_handle();
    let access = &case.machine.access_token;
    let (scope, _) = service.delivery_hint_page(access, None).await.unwrap();
    let mut cursor = after;
    let mut out = Vec::new();
    loop {
        let (_, page) = service
            .delivery_hint_page(access, Some((&scope, cursor)))
            .await
            .unwrap();
        out.extend(page.hints.into_iter().map(|(_, hint)| hint));
        cursor = page.checkpoint;
        if !page.more {
            return (cursor, out);
        }
    }
}

pub(super) fn assert_exact_legacy_keys(value: &Value) {
    let mut top: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    top.sort_unstable();
    assert_eq!(top, ["message_id", "recipient_session_id", "wake"]);
    let mut wake_keys: Vec<&str> = value["wake"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    wake_keys.sort_unstable();
    assert_eq!(
        wake_keys,
        [
            "created_at",
            "delivery_id",
            "recipient_generation",
            "ticket_key"
        ]
    );
}

fn decode_checked_context(hint: &DeliveryHint) -> WakeContext {
    assert_exact_legacy_keys(&hint.payload());
    let rich = hint.payload_with_context();
    serde_json::from_value(rich["wake"]["context"].clone()).unwrap()
}

async fn next_context(case: &Case, cursor: &mut i64, expected_id: &str) -> WakeContext {
    let (next, hints) = drain_hints(case, *cursor).await;
    *cursor = next;
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].message_id, expected_id);
    decode_checked_context(&hints[0])
}

async fn append_protected_as(
    case: &Case,
    kind: ProtectedNotice,
    actor: Actor,
    details: Value,
    body: &str,
) -> String {
    let mut tx = case.fixture.pool.begin().await.unwrap();
    let recorded = append_verdict(
        &mut tx,
        ProtectedMessage {
            project: PROJECT,
            task: TASK,
            body,
            kind,
        },
        &actor,
        details,
        true,
    )
    .await
    .unwrap()
    .unwrap();
    let id = recorded.outcome["id"].as_str().unwrap().to_owned();
    checklist_store_events::finish_transaction(tx, recorded.events, false)
        .await
        .unwrap();
    id
}

async fn assert_owner_direction(case: &Case, cursor: &mut i64) {
    let dir = owner_send(
        case,
        json!({"task_id": TASK, "kind": "note", "requires_action": true, "body": "State note context."}),
    )
    .await;
    let ctx = next_context(case, cursor, dir["id"].as_str().unwrap()).await;
    assert_eq!(ctx.notice_kind.as_deref(), Some("owner_direction"));
    assert_eq!(ctx.origin.as_deref(), Some("human_ui"));
    assert_eq!(ctx.subject_kind.as_deref(), Some("ticket"));
    assert_eq!(ctx.subject_key.as_deref(), Some("D-1"));
    assert_eq!(ctx.subject_title.as_deref(), Some("Fixture ticket"));
    assert_eq!(ctx.author_display.as_deref(), Some("Owner"));
    assert_eq!(ctx.recipient_role.as_deref(), Some("handler"));
    assert_eq!(ctx.body_excerpt.as_deref(), Some("State note context."));
    assert!(!ctx.body_truncated);
}

async fn assert_owner_triage(case: &Case, cursor: &mut i64) {
    let triage = owner_send(
        case,
        json!({"triage_id": TRIAGE, "kind": "note", "body": "Hold batch 2."}),
    )
    .await;
    let ctx = next_context(case, cursor, triage["id"].as_str().unwrap()).await;
    assert_eq!(ctx.notice_kind.as_deref(), Some("owner_note"));
    assert_eq!(ctx.subject_kind.as_deref(), Some("triage"));
    assert_eq!(ctx.subject_key.as_deref(), Some("D-T1"));
    assert_eq!(ctx.subject_title.as_deref(), Some("Pass 30"));
    assert_eq!(ctx.recipient_role.as_deref(), Some("triage_orchestrator"));
    assert_eq!(
        ctx.recipient_label.as_deref(),
        Some("Triage note for Pass 30.")
    );
}

async fn assert_project_and_peer_notices(case: &Case, peer_id: &str, cursor: &mut i64) {
    let project = owner_send(
        case,
        json!({
            "kind": "note", "body": "Direct project note.",
            "recipient": {"kind": "session", "session_id": case.target.session_id},
            "expected_recipient_generation": "1"
        }),
    )
    .await;
    let ctx = next_context(case, cursor, project["id"].as_str().unwrap()).await;
    assert_eq!(ctx.subject_kind.as_deref(), Some("project"));
    assert_eq!(ctx.subject_title, ctx.project_name);
    assert_eq!(ctx.recipient_role.as_deref(), Some("recipient"));

    let peer_actor = Actor {
        principal: peer_id.to_owned(),
        issuer: peer_id.to_owned(),
        generation: 1,
        key_version: 1,
        proof: None,
        command_id: Uuid::new_v4().to_string(),
    };
    for (kind, expected_kind, body) in [
        (ProtectedNotice::Verdict, "review_verdict", "Review passed."),
        (ProtectedNotice::Takeover, "takeover", "Took over D-1."),
        (ProtectedNotice::Handoff, "handoff", "Offered handoff."),
    ] {
        let id = append_protected_as(case, kind, peer_actor.clone(), json!({}), body).await;
        let ctx = next_context(case, cursor, &id).await;
        assert_eq!(ctx.notice_kind.as_deref(), Some(expected_kind));
        assert_eq!(ctx.origin.as_deref(), Some("agent"));
        assert_eq!(ctx.author_display.as_deref(), Some("Codex Reviewer"));
        assert_eq!(ctx.body_excerpt.as_deref(), Some(body));
    }
}

async fn assert_human_answer_sanitized(case: &Case, cursor: &mut i64) {
    let proof: Uuid = sqlx::query_scalar("SELECT challenge_id FROM checklist.owner_proofs LIMIT 1")
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap();
    let owner_actor = Actor {
        principal: case.fixture.owner.issuer_id.clone(),
        issuer: case.fixture.owner.issuer_id.clone(),
        generation: 1,
        key_version: 1,
        proof: Some(proof),
        command_id: Uuid::new_v4().to_string(),
    };
    let raw_body = format!(
        "\x1b[31mOption A selected\x1b[0m\r\nLine 2\x01\x07\u{202e}\nLine 3\nLine 4\nLine 5\n{}",
        "z".repeat(600)
    );
    let id = append_protected_as(
        case,
        ProtectedNotice::HumanAnswer,
        owner_actor,
        json!({"human_request_id": Uuid::new_v4(), "human_response_id": Uuid::new_v4()}),
        &raw_body,
    )
    .await;
    let ctx = next_context(case, cursor, &id).await;
    assert_eq!(ctx.notice_kind.as_deref(), Some("human_request_answer"));
    assert_eq!(ctx.origin.as_deref(), Some("human_ui"));
    assert_eq!(ctx.author_display.as_deref(), Some("Owner"));
    assert_eq!(
        ctx.body_excerpt.as_deref(),
        Some("Option A selected\nLine 2\nLine 3\nLine 4")
    );
    assert!(ctx.body_truncated);
}

#[tokio::test]
async fn container_wake_context_covers_all_routed_note_types_and_sanitizes_body() {
    let case = container_case().await;
    active_claim(&case, "claude_container").await;
    seed_triage_and_orchestrator(&case).await;
    let peer = enroll_peer(&case, "Codex Reviewer").await;
    let (_, start) = case
        .fixture
        .service
        .access_handle()
        .delivery_hint_page(&case.machine.access_token, None)
        .await
        .unwrap();
    let mut cursor = start.checkpoint;

    assert_owner_direction(&case, &mut cursor).await;
    assert_owner_triage(&case, &mut cursor).await;
    assert_project_and_peer_notices(&case, &peer.issuer_id, &mut cursor).await;
    assert_human_answer_sanitized(&case, &mut cursor).await;

    let mut tx = case.fixture.pool.begin().await.unwrap();
    let health = append_protected(
        &mut tx,
        ProtectedMessage {
            project: PROJECT,
            task: TASK,
            body: "Work health check requested.",
            kind: ProtectedNotice::WorkHealth,
        },
    )
    .await
    .unwrap();
    checklist_store_events::finish_transaction(tx, health.events, false)
        .await
        .unwrap();
    assert!(drain_hints(&case, cursor).await.1.is_empty());

    let desktop = Case::new(DesktopProvider::Claude, true).await;
    let (_, desktop_start) = desktop
        .fixture
        .service
        .access_handle()
        .delivery_hint_page(&desktop.machine.access_token, None)
        .await
        .unwrap();
    let _ = desktop.note(false).await;
    let (_, desktop_hints) = drain_hints(&desktop, desktop_start.checkpoint).await;
    assert!(
        desktop_hints[0]
            .payload_with_context()
            .get("wake")
            .is_none()
    );
}
