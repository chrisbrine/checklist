//! CL-410 pending-note observation for Claude and container sessions. All
//! sessions, messages and deliveries are fixture data.

use super::fixtures::{Fixture, Key, MACHINE_ID, PROJECT, machine_approval, native_binding};
use checklist_domain::identity::{BrokerBinding, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use uuid::Uuid;

const CAPABILITIES: [&str; 2] = ["session_inbox", "message_ack"];
const BODY: &str = "fixture body that must not appear";

struct Case {
    f: Fixture,
    holder: Credentials,
    other: Credentials,
}

impl Case {
    async fn new(provider: &str, scope: &str) -> Self {
        let f = Fixture::new().await;
        f.store.prepare_event_window().await.unwrap();
        let capabilities = CAPABILITIES.map(str::to_owned);
        let mut approval = machine_approval(Permission::Write);
        approval.providers = [provider.to_owned()].into();
        approval.workspaces[0].binding_scope = scope.to_owned();
        approval.workspaces[0].capabilities = capabilities.clone().into();
        let key = Key::new();
        let machine = f.enroll_approved_machine(MACHINE_ID, &key, approval).await;
        let binding = |conversation: Uuid| BrokerBinding {
            provider: provider.to_owned(),
            binding_scope: scope.to_owned(),
            conversation: conversation.to_string(),
            capabilities: capabilities.clone().into(),
            ..native_binding()
        };
        let holder = f.agent(&key, &machine, &binding(Uuid::new_v4())).await;
        let other = f.agent(&key, &machine, &binding(Uuid::new_v4())).await;
        Self { f, holder, other }
    }

    async fn generation(&self, session: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT generation FROM checklist.session_projects WHERE project_id=$1 AND session_id=$2",
        )
        .bind(PROJECT)
        .bind(session)
        .fetch_one(&self.f.pool)
        .await
        .unwrap()
    }

    async fn seed_notes(&self, name: &str, sender: &str, origin: &str, count: i32) {
        sqlx::query(
            "INSERT INTO checklist.messages(project_id,id,revision,author,author_session_id,
               author_kind,origin,kind,effective_audience,body,created_at)
             SELECT $1,$2||n,1,
               CASE WHEN $4='system' THEN 'system' ELSE s.principal END,
               CASE WHEN $4='agent' THEN s.id END,
               CASE WHEN $4='system' THEN 'system' ELSE 'worker' END,
               $4,'note','all',$5,clock_timestamp()+n*interval '1 millisecond'
             FROM checklist.sessions s CROSS JOIN generate_series(1,$6) n WHERE s.id=$3",
        )
        .bind(PROJECT)
        .bind(name)
        .bind(sender)
        .bind(origin)
        .bind(BODY)
        .bind(count)
        .execute(&self.f.pool)
        .await
        .unwrap();
    }

    /// Queues deterministic copies, including the stale generation used by the read test.
    async fn queue(&self, name: &str, to: (&str, i64), origin: &str, count: i32) -> Vec<String> {
        let sender = if to.0 == self.holder.issuer_id {
            &self.other.issuer_id
        } else {
            &self.holder.issuer_id
        };
        self.seed_notes(name, sender, origin, count).await;
        sqlx::query_scalar(
            "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
               recipient_generation,state,external_outcome,created_at)
             SELECT m.project_id,'copy-'||m.id,1,m.id,$3,$4,'queued','never_dispatched',m.created_at
             FROM checklist.messages m WHERE m.project_id=$1 AND m.id LIKE $2||'%'
             ORDER BY m.created_at RETURNING id",
        )
        .bind(PROJECT)
        .bind(name)
        .bind(to.0)
        .bind(to.1)
        .fetch_all(&self.f.pool)
        .await
        .unwrap()
    }

    async fn acknowledge(&self, session: &str) {
        sqlx::query(
            "UPDATE checklist.deliveries SET state='acknowledged' WHERE recipient_session_id=$1",
        )
        .bind(session)
        .execute(&self.f.pool)
        .await
        .unwrap();
    }

    async fn observe(&self, token: &str, data: Value) -> Value {
        let text = data.to_string();
        let result = json!({"isError":false,"content":[{"type":"text","text":text}],"structuredContent":data});
        let identity = self.f.service.access_handle();
        identity
            .with_pending_notes(token, &json!({"project_id":PROJECT}), result, true)
            .await
    }
}

fn notes(result: &Value) -> &Value {
    &result["structuredContent"]["_checklist"]["pending_notes"]
}

fn delivery_ids(notes: &Value) -> Vec<&str> {
    let items = notes["items"].as_array().unwrap();
    items
        .iter()
        .map(|item| item["delivery_id"].as_str().unwrap())
        .collect()
}

async fn scope_and_acknowledgment(c: &Case) {
    let (holder, other) = (c.holder.issuer_id.as_str(), c.other.issuer_id.as_str());
    let generation = c.generation(holder).await;
    let mine = c.queue("mine-", (holder, generation), "agent", 1).await;
    c.queue("system-", (holder, generation), "system", 1).await;
    c.queue("stale-", (holder, generation + 1), "agent", 1)
        .await;
    let theirs = c
        .queue("theirs-", (other, c.generation(other).await), "agent", 1)
        .await;
    holder_sees_only_its_current_note(c, &mine).await;
    other_sees_its_note_under_receipt_data(c, &theirs).await;
    c.acknowledge(holder).await;
    nothing_after_acknowledgment(c).await;
}

async fn holder_sees_only_its_current_note(c: &Case, mine: &[String]) {
    let seen = c
        .observe(&c.holder.access_token, json!({"service":"checklist"}))
        .await;
    let pending = notes(&seen);
    assert_eq!(pending["status"], "pending_pickup", "{seen}");
    assert_eq!(delivery_ids(pending), mine);
    assert_eq!(pending["count_system"], 1);
    assert_eq!(pending["has_more"], false);
    assert!(!seen.to_string().contains(BODY), "{seen}");
    let line = seen["content"][1]["text"].as_str().unwrap();
    assert!(
        line.starts_with("Checklist: 1 unread notes for you"),
        "{line}"
    );
    let copy: Value = serde_json::from_str(seen["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(copy, seen["structuredContent"]);
}

async fn other_sees_its_note_under_receipt_data(c: &Case, theirs: &[String]) {
    let receipt = json!({"command_id":"fixture-command","data":{"id":"fixture-ticket"}});
    let seen = c.observe(&c.other.access_token, receipt).await;
    let pending = &seen["structuredContent"]["data"]["_checklist"]["pending_notes"];
    assert_eq!(delivery_ids(pending), theirs);
}

async fn nothing_after_acknowledgment(c: &Case) {
    let after = c
        .observe(&c.holder.access_token, json!({"service":"checklist"}))
        .await;
    assert!(
        after["structuredContent"].get("_checklist").is_none(),
        "{after}"
    );
    assert_eq!(after["content"].as_array().unwrap().len(), 1);
    let owner = c
        .observe(&c.f.owner.access_token, json!({"service":"checklist"}))
        .await;
    assert!(owner["structuredContent"].get("_checklist").is_none());
}

async fn bounded_read(c: &Case) {
    let holder = c.holder.issuer_id.as_str();
    let generation = c.generation(holder).await;
    // The note sits behind 85 newer system notes, past the 81-row bound.
    c.queue("hidden-", (holder, generation), "agent", 1).await;
    c.queue("health-", (holder, generation), "system", 85).await;
    let seen = c.observe(&c.holder.access_token, json!({})).await;
    let pending = notes(&seen);
    assert_eq!(pending["items"], json!([]), "{seen}");
    assert_eq!(pending["has_more"], true);
    assert_eq!(pending["count_system"], 81);
    assert_eq!(pending["observation_state"], "incomplete");
    assert_eq!(pending["coverage_complete"], false);
    assert_eq!(
        seen["content"][1]["text"],
        "Checklist checked part of the inbox. Use session_inbox for remaining coverage."
    );
    newest_eight_of_a_burst(c, (holder, generation)).await;
}

async fn newest_eight_of_a_burst(c: &Case, holder: (&str, i64)) {
    c.queue("burst-", holder, "agent", 20).await;
    let seen = c.observe(&c.holder.access_token, json!({})).await;
    let pending = notes(&seen);
    let expected: Vec<String> = (13..=20).rev().map(|n| format!("copy-burst-{n}")).collect();
    assert_eq!(delivery_ids(pending), expected);
    assert_eq!(pending["has_more"], true);
}

#[checklist_test_pg::pg_test]
async fn claude_session_sees_only_its_own_queued_notes() {
    let c = Case::new("claude", "fixture-namespace").await;
    scope_and_acknowledgment(&c).await;
    bounded_read(&c).await;
}

#[checklist_test_pg::pg_test]
async fn container_session_sees_only_its_own_queued_notes() {
    let c = Case::new("claude", "claude_container").await;
    scope_and_acknowledgment(&c).await;
    bounded_read(&c).await;
}

#[checklist_test_pg::pg_test]
async fn codex_container_session_sees_its_notes() {
    let c = Case::new("codex", "codex_container").await;
    scope_and_acknowledgment(&c).await;
}

#[checklist_test_pg::pg_test]
async fn pending_notes_and_inbox_exclude_unknown_recipient_fences() {
    use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead};

    let c = Case::new("claude", "claude:local").await;
    let session = c.holder.issuer_id.as_str();
    let generation = c.generation(session).await;
    let valid = c.queue("visible", (session, generation), "agent", 1).await;
    let fenced = c.queue("unknown", (session, generation), "agent", 2).await;
    sqlx::query(
        r#"UPDATE checklist.deliveries SET details = CASE WHEN id=$1
          THEN '{"recipient_designation_id":null}'::jsonb
          ELSE '{"recipient_grant":{"project_grant_generation":null}}'::jsonb END
         WHERE project_id=$2 AND id=ANY($3)"#,
    )
    .bind(&fenced[0])
    .bind(PROJECT)
    .bind(&fenced)
    .execute(&c.f.pool)
    .await
    .unwrap();

    let result = c.observe(&c.holder.access_token, json!({})).await;
    assert_eq!(delivery_ids(notes(&result)), valid);
    let inbox =
        c.f.service
            .communication_read(
                &c.holder.access_token,
                CommunicationRead::Inbox(Some(PROJECT)),
            )
            .await
            .unwrap();
    let CommunicationProjection::Raw(raw) = inbox else {
        panic!("expected inbox projection");
    };
    let inbox: Value = serde_json::from_str(raw.get()).unwrap();
    assert!(inbox.get("_checklist").is_none());
    let rows = inbox["deliveries"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], valid[0]);
}

#[checklist_test_pg::pg_test]
async fn unreadable_candidates_can_reach_the_pending_scan_bound() {
    let c = Case::new("claude", "claude:local").await;
    let session = c.holder.issuer_id.as_str();
    let generation = c.generation(session).await;
    let fenced = c
        .queue("unknown-", (session, generation), "agent", 82)
        .await;
    sqlx::query(
        r#"UPDATE checklist.deliveries SET details = '{"recipient_designation_id":null}'::jsonb
           WHERE project_id=$1 AND id=ANY($2)"#,
    )
    .bind(PROJECT)
    .bind(&fenced)
    .execute(&c.f.pool)
    .await
    .unwrap();
    let result = c.observe(&c.holder.access_token, json!({})).await;
    let pending = notes(&result);
    assert_eq!(pending["has_more"], true);
    assert_eq!(pending["items"], json!([]));
    assert_eq!(pending["skipped_malformed"], 0);
    assert_eq!(pending["count_system"], 0);
}

#[checklist_test_pg::pg_test]
async fn pending_lookup_error_preserves_the_successful_reply() {
    let c = Case::new("claude", "claude:local").await;
    let mut lock = c.f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.deliveries IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let result = c.observe(&c.holder.access_token, json!({"ok":true})).await;
    lock.rollback().await.unwrap();
    assert_eq!(result["isError"], false);
    assert_eq!(result["structuredContent"]["ok"], true);
    assert_eq!(
        notes(&result),
        &json!({"schema_version":1,"status":"unavailable","channel":"authenticated_tool_result"})
    );
    assert_eq!(result["content"].as_array().unwrap().len(), 2);
}
