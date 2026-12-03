use super::*;
use checklist_domain::identity::BrokerBinding;

const BODY: &str = "Préface @{Target worker} `@literal`";

struct MentionCase<'a> {
    server: &'a Assembly,
    sender: &'a Credentials,
    target: &'a Credentials,
    task: &'a str,
}

struct PreparedMention {
    note: Value,
    selection: Value,
    literal: Value,
    refusal: Value,
    first: Value,
    prepared: Value,
}

struct MentionReceipt {
    refused: Value,
    saved: Value,
    consumed: Value,
}

pub(super) async fn run() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let caps = ["message_mentions_prepare", "message_send", "session_inbox"];
    let machine = server.machine(&caps).await;
    let sender = enroll_worker(&server, &machine, "mention-sender", &caps).await;
    let target_binding = binding("worker", "mention-target", &caps);
    let target = server.enroll(&machine.1, &machine.0, &target_binding).await;
    let duplicate = enroll_worker(&server, &machine, "mention-duplicate", &caps).await;
    sqlx::query("UPDATE checklist.sessions SET details=details||'{\"label\":\"Target worker\"}'::jsonb WHERE id=ANY($1)")
        .bind([&target.issuer_id, &duplicate.issuer_id]).execute(&server.db.pool).await.unwrap();
    let task = queued_ticket(&server, "Ordinary mention fixture").await;
    let case = MentionCase {
        server: &server,
        sender: &sender,
        target: &target,
        task: &task,
    };
    let prepared = case.prepare().await;
    assert_eq!(case.message_count().await, 0);
    let mut note = prepared.note.clone();
    let sent = case.send(&mut note, &prepared.prepared).await;
    prepared.assert_swift(&sent);
    case.assert_rebound_target(note, prepared.selection, &machine, &target_binding)
        .await;

    case.send_as_owner(&prepared.first["data"]["tokens"][0], &duplicate)
        .await;
}

impl MentionCase<'_> {
    async fn call(&self, method: &str, args: Value, status: StatusCode) -> Value {
        let intent = self.server.mint(self.sender).await;
        json_response(
            self.server
                .command(method, Some(PROJECT), &args, self.sender, &intent),
            status,
        )
        .await
        .1
    }

    async fn message_count(&self) -> i64 {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id=$2",
        )
        .bind(PROJECT)
        .bind(self.task)
        .fetch_one(&self.server.db.pool)
        .await
        .unwrap()
    }

    async fn prepare(&self) -> PreparedMention {
        let task = self.task;
        let body = BODY;
        let note = json!({"task_id":task,"body":body});
        let literal = self.call(
        "message_mentions_prepare",
        json!({"task_id":task,"body":"mail@example.org \\@escaped `@literal`\n~~~\n@literal\n~~~\n@ze\u{301}"}),
        StatusCode::OK,
    ).await;
        assert_eq!(literal["data"]["tokens"].as_array().unwrap().len(), 1);
        assert_eq!(literal["data"]["tokens"][0]["query"], "ze\u{301}");
        let refusal = self
            .call("message_send", note.clone(), StatusCode::CONFLICT)
            .await;
        assert_eq!(refusal["error"]["code"], "MENTION_PREPARATION_REQUIRED");
        let first = self
            .call("message_mentions_prepare", note.clone(), StatusCode::OK)
            .await;
        let (prepare, exact) = self.select_target(&first);
        let prepared = self
            .call("message_mentions_prepare", prepare.clone(), StatusCode::OK)
            .await;
        assert_eq!(prepared["data"]["state"], "prepared");
        assert_eq!(prepared["data"]["delivery_capability"], "pickup_only");
        assert_eq!(prepared["data"]["references"], json!([exact]));
        PreparedMention {
            note,
            selection: prepare,
            literal,
            refusal,
            first,
            prepared,
        }
    }

    fn select_target<'a>(&self, first: &'a Value) -> (Value, &'a Value) {
        let task = self.task;
        let body = BODY;
        let token = &first["data"]["tokens"][0];
        assert_eq!(first["data"]["state"], "needs_selection");
        assert!(first["data"]["mention_target"].is_null());
        assert_eq!(first["data"]["tokens"].as_array().unwrap().len(), 1);
        assert_eq!(token["start"], "Préface ".len());
        assert_eq!(token["end"], "Préface @{Target worker}".len());
        let choices = token["candidates"].as_array().unwrap();
        assert_eq!(choices.len(), 2);
        let exact = &choices
            .iter()
            .find(|choice| choice["target"]["session_id"] == self.target.issuer_id)
            .unwrap()["target"];
        let prepare = json!({"task_id":task,"body":body,"selections":[{
            "start":token["start"],"end":token["end"],"target":exact,
        }]});
        (prepare, exact)
    }

    async fn send(&self, note: &mut Value, prepared: &Value) -> MentionReceipt {
        let body = BODY;
        note["mention_target"] = prepared["data"]["mention_target"].clone();
        let mut altered = note.clone();
        altered["body"] = json!(format!("{body}!"));
        let refused = self
            .call("message_send", altered, StatusCode::CONFLICT)
            .await;
        assert_eq!(refused["error"]["code"], "RECIPIENT_CHANGED");
        let id = self.server.mint(self.sender).await;
        let mut saved = None;
        for _ in 0..2 {
            let (_, reply) = json_response(
                self.server
                    .command("message_send", Some(PROJECT), note, self.sender, &id),
                StatusCode::OK,
            )
            .await;
            assert_eq!(reply["data"]["deliveries"].as_array().unwrap().len(), 1);
            assert_eq!(
                reply["data"]["deliveries"][0]["recipient_session_id"],
                self.target.issuer_id
            );
            assert_eq!(reply["data"]["ordinary_routing"], "tagged_top_level");
            assert_eq!(reply["data"]["mentions"][0]["project_id"], PROJECT);
            if let Some(saved) = &saved {
                assert_eq!(saved, &reply);
            } else {
                saved = Some(reply);
            }
        }
        let consumed = self
            .call("message_send", note.clone(), StatusCode::CONFLICT)
            .await;
        assert_eq!(consumed["error"]["code"], "RECIPIENT_CHANGED");
        let saved = saved.expect("initial exact mention receipt");
        let saved_id = saved["data"]["id"].as_str().unwrap();
        super::super::delivery::assert_deliveries(
            self.server,
            saved_id,
            "queued",
            &[(self.target, "mention")],
        )
        .await;
        MentionReceipt {
            refused,
            saved,
            consumed,
        }
    }

    async fn assert_rebound_target(
        &self,
        mut note: Value,
        selection: Value,
        (key, machine): &(Key, Credentials),
        binding: &BrokerBinding,
    ) {
        let fresh = self
            .call("message_mentions_prepare", selection, StatusCode::OK)
            .await;
        note["mention_target"] = fresh["data"]["mention_target"].clone();
        let rebound = self.server.enroll(machine, key, binding).await;
        assert_ne!(rebound.issuer_generation, self.target.issuer_generation);
        let stale = self.call("message_send", note, StatusCode::CONFLICT).await;
        assert_eq!(stale["error"]["code"], "RECIPIENT_CHANGED");
        assert_eq!(self.message_count().await, 1);
    }

    async fn send_as_owner(&self, token: &Value, duplicate: &Credentials) {
        let choices = token["candidates"].as_array().unwrap();
        let task = self.task;
        let body = BODY;
        let duplicate_target = &choices
            .iter()
            .find(|choice| choice["target"]["session_id"] == duplicate.issuer_id)
            .unwrap()["target"];
        let owner_prepare = json!({"task_id":task,"body":body,"selections":[{
            "start":token["start"],"end":token["end"],"target":duplicate_target,
        }]});
        let owner_call =
            |method, args| owner_project_json(self.server, method, args, StatusCode::OK);
        let owner_plan = owner_call("message_mentions_prepare", &owner_prepare).await;
        assert_eq!(owner_plan["data"]["state"], "prepared");
        let owner_note = json!({"task_id":task,"body":body,
        "mention_target":owner_plan["data"]["mention_target"]});
        let mismatch = self
            .call("message_send", owner_note.clone(), StatusCode::CONFLICT)
            .await;
        assert_eq!(mismatch["error"]["code"], "RECIPIENT_CHANGED");
        let signed = owner_call("message_send", &owner_note).await;
        assert_eq!(signed["data"]["deliveries"].as_array().unwrap().len(), 1);
        assert_eq!(
            signed["data"]["deliveries"][0]["recipient_session_id"],
            duplicate.issuer_id
        );
        assert_eq!(self.message_count().await, 2);
    }
}

impl PreparedMention {
    fn assert_swift(&self, sent: &MentionReceipt) {
        let token = &self.first["data"]["tokens"][0];
        let choices = token["candidates"].as_array().unwrap();
        if let Some(swift) = crate::assembly::reference::paired("3E-mentions") {
            assert_eq!(
                json!({
                    "literal_query":self.literal["data"]["tokens"][0]["query"],
                    "unprepared":self.refusal["error"]["code"],"ambiguous":self.first["data"]["state"],
                    "start":token["start"],"end":token["end"],"candidates":choices.len(),
                    "prepared":self.prepared["data"]["state"],"changed_body":sent.refused["error"]["code"],
                    "state":sent.saved["data"]["delivery_status"],"ordinary_routing":sent.saved["data"]["ordinary_routing"],
                    "consumed":sent.consumed["error"]["code"],
                }),
                swift
            );
        }
    }
}
