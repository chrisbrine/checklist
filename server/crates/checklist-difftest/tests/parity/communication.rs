use super::streams::OwnerEvents;
use super::work::{queued_ticket, seed_project, wait_for_work_waiters};
use crate::{
    assembly::{Assembly, binding, json_response, send, sign},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use checklist_client::commands::{
    Error,
    events::{Event, Events, Start},
    mcp::{Mcp, PROTOCOL},
};
use reqwest::{Method, Response, StatusCode, header};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const CAPS: &[&str] = &[
    "message_send",
    "message_ack",
    "message_delivery_list",
    "session_inbox",
    "settings_read",
    "history_list",
];

#[tokio::test]
#[cfg_attr(not(feature = "assembled-3i"), ignore = "requires the shipping owner note routes")]
async fn owner_note_destination_observes_the_live_unsliced_route() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let task = queued_ticket(&server, "Owner note destination").await;
    let caps = ["task_context", "work_claim", "message_send", "session_inbox"];
    let (key, machine) = server.machine(&caps).await;
    let worker = server.enroll(&machine, &key, &binding("worker", "destination-holder", &caps)).await;
    let path = format!("/v1/projects/{PROJECT}/tickets/{task}/context");
    let read = async || {
        let (_, wire) = json_response(server.get(&path, &server.db.owner), StatusCode::OK).await;
        wire["data"]["owner_note_destination"].clone()
    };
    let before = read().await;
    assert_eq!(before["task_id"], task);
    assert_eq!(before["writable"], true);
    assert_eq!(before["recipients"], json!([]));
    assert_eq!(before, read().await);
    let admission = server.mint(&worker).await;
    json_response(server.command("work_claim", Some(PROJECT),
        &json!({"task_id":task,"expected_revision":1}), &worker, &admission), StatusCode::OK).await;
    let after = read().await;
    assert_ne!(before["token"], after["token"]);
    assert_eq!(after["recipients"][0]["session_id"], worker.issuer_id);
    let (_, worker_read) = json_response(server.get(&path, &worker), StatusCode::OK).await;
    assert!(worker_read["data"].get("owner_note_destination").is_none());
    let note = |token: &Value| json!({"task_id":task,"body":"Synthetic destination-bound note",
        "audience":"holder","expected_destination":token});
    let (_, stale) = crate::assembly::response_json(
        server.owner_command("message_send", Some(PROJECT), &note(&before["token"])).await,
        StatusCode::CONFLICT,
    ).await;
    assert_eq!(stale["error"]["code"], "RECIPIENT_CHANGED");
    let (_, sent) = crate::assembly::response_json(
        server.owner_command("message_send", Some(PROJECT), &note(&after["token"])).await,
        StatusCode::OK,
    ).await;
    assert_eq!(sent["data"]["deliveries"][0]["recipient_session_id"], worker.issuer_id);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id=$2")
        .bind(PROJECT).bind(&task).fetch_one(&server.db.pool).await.unwrap();
    assert_eq!(count, 1);

    let (_, created) = crate::assembly::response_json(
        server.owner_command("triage_create", Some(PROJECT), &json!({"name":"Note destination plan"})).await,
        StatusCode::OK,
    ).await;
    let triage = created["data"]["id"].as_str().unwrap();
    let path = checklist_api::triages::LIST_PATH.replace("{project_id}", PROJECT);
    let (headers, view) = json_response(
        server.get(&format!("{path}?triage_id={triage}"), &server.db.owner), StatusCode::OK,
    ).await;
    assert_eq!(view["data"]["owner_note_destination"]["triage_id"], triage);
    let (_, edited) = crate::assembly::response_json(
        server.owner_command("triage_edit", Some(PROJECT), &json!({
            "triage_id":triage,"expected_revision":created["data"]["revision"],
            "if_match":headers[header::ETAG].to_str().unwrap(),"name":"Renamed plan"
        })).await,
        StatusCode::OK,
    ).await;
    assert_eq!(edited["data"]["name"], "Renamed plan");
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the committed owner note and assembled receipt projection"
)]
async fn committed_owner_note_keeps_its_id_when_grant_is_revoked_before_projection() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let task = queued_ticket(&server, "Receipt recovery").await;
    let owner = &server.db.owner;
    let args = json!({"task_id":task,"body":"Frame count: 17",
        "content":{"schema_version":1,"blocks":[{
            "block_id":"frame-count","type":"chart","fallback":"Frame count: 17",
            "chart_kind":"line","x_label":"Frame","y_label":"Count",
            "series":[{"label":"Measured","points":[{"x":1,"y":17}]}],
        }]},
    });
    let command = server.mint(owner).await;
    let signed = checklist_api::communication::decode_command_args(
        "message_send",
        &serde_json::to_vec(&args).unwrap(),
    )
    .unwrap();
    let proof = server
        .owner_headers("message_send", Some(PROJECT), signed.normalized(), &command)
        .await;
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.revoke_test_note_grant() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
            IF NEW.method='message_send' AND OLD.state <> 'succeeded' AND NEW.state='succeeded' THEN
                UPDATE checklist.project_grants g SET revoked_at=statement_timestamp()
                FROM checklist.issuer_bindings i WHERE i.principal=NEW.principal AND i.kind='owner_device'
                  AND g.issuer_id=i.id AND g.project_id=NEW.project_id;
            END IF;
            RETURN NEW;
         END;
         $$;
         CREATE TRIGGER revoke_test_note_grant AFTER UPDATE OF state ON checklist.commands
         FOR EACH ROW EXECUTE FUNCTION checklist.revoke_test_note_grant()",
    ).execute(&server.db.pool).await.unwrap();
    let send_note = || {
        sign(
            server.command("message_send", Some(PROJECT), &args, owner, &command),
            owner,
            &proof,
            &server.db.owner_key,
        )
    };
    let (_, denied) = json_response(send_note(), StatusCode::CONFLICT).await;
    assert_eq!(denied["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(denied["command_id"], command.id.to_string());
    assert!(denied.get("data").is_none());
    let (_, offline) = json_response(send_note(), StatusCode::CONFLICT).await;
    assert_eq!(offline["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(offline["command_id"], command.id.to_string());
    assert!(offline.get("data").is_none());
    let (_, observed) = json_response(server.get(&format!("/v1/commands/{}", command.id), owner), StatusCode::CONFLICT).await;
    assert_eq!(observed["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(observed["command_id"], command.id.to_string());
    assert!(observed.get("data").is_none());
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=NULL WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(&owner.issuer_id)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let (_, replay) = json_response(send_note(), StatusCode::OK).await;
    assert_eq!(replay["command_id"], command.id.to_string());
    assert_eq!(replay["command_outcome"], "succeeded");
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.commands WHERE command_id=$1 AND state='succeeded'),
                (SELECT count(*) FROM checklist.messages WHERE task_id=$2 AND body=$3)",
    ).bind(command.id.to_string()).bind(task).bind(args["body"].as_str().unwrap())
        .fetch_one(&server.db.pool).await.unwrap();
    assert_eq!(counts, (1, 1));
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires admitted mention preparation and live project-scoped delivery"
)]
async fn prepared_mentions_bind_exact_body_selection_and_recipient_generation() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let caps = ["message_mentions_prepare", "message_send", "session_inbox"];
    let (key, machine) = server.machine(&caps).await;
    let sender = server
        .enroll(&machine, &key, &binding("worker", "mention-sender", &caps))
        .await;
    let target_binding = binding("worker", "mention-target", &caps);
    let target = server.enroll(&machine, &key, &target_binding).await;
    let duplicate = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "mention-duplicate", &caps),
        )
        .await;
    sqlx::query("UPDATE checklist.sessions SET details=details||'{\"label\":\"Target worker\"}'::jsonb WHERE id=ANY($1)")
        .bind([&target.issuer_id, &duplicate.issuer_id]).execute(&server.db.pool).await.unwrap();
    let task = queued_ticket(&server, "Ordinary mention fixture").await;
    let body = "Préface @{Target worker} `@literal`";
    let worker_call = async |method: &str, args: Value, status| {
        let intent = server.mint(&sender).await;
        json_response(
            server.command(method, Some(PROJECT), &args, &sender, &intent),
            status,
        )
        .await
        .1
    };
    let mut note = json!({"task_id":task,"body":body});
    let literal = worker_call(
        "message_mentions_prepare",
        json!({"task_id":task,"body":"mail@example.org \\@escaped `@literal`\n~~~\n@literal\n~~~\n@ze\u{301}"}),
        StatusCode::OK,
    ).await;
    assert_eq!(literal["data"]["tokens"].as_array().unwrap().len(), 1);
    assert_eq!(literal["data"]["tokens"][0]["query"], "ze\u{301}");
    let refusal = worker_call("message_send", note.clone(), StatusCode::CONFLICT).await;
    assert_eq!(refusal["error"]["code"], "MENTION_PREPARATION_REQUIRED");
    let first = worker_call("message_mentions_prepare", note.clone(), StatusCode::OK).await;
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
        .find(|choice| choice["target"]["session_id"] == target.issuer_id)
        .unwrap()["target"];
    let prepare = json!({"task_id":task,"body":body,"selections":[{
        "start":token["start"],"end":token["end"],"target":exact,
    }]});
    let prepared = worker_call("message_mentions_prepare", prepare.clone(), StatusCode::OK).await;
    assert_eq!(prepared["data"]["state"], "prepared");
    assert_eq!(prepared["data"]["delivery_capability"], "pickup_only");
    assert_eq!(prepared["data"]["references"], json!([exact]));
    let messages = async || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id=$2",
        )
        .bind(PROJECT)
        .bind(&task)
        .fetch_one(&server.db.pool)
        .await
        .unwrap()
    };
    assert_eq!(messages().await, 0);

    note["mention_target"] = prepared["data"]["mention_target"].clone();
    let mut altered = note.clone();
    altered["body"] = json!(format!("{body}!"));
    let refused = worker_call("message_send", altered, StatusCode::CONFLICT).await;
    assert_eq!(refused["error"]["code"], "RECIPIENT_CHANGED");
    let id = server.mint(&sender).await;
    let mut saved = None;
    for _ in 0..2 {
        let (_, reply) = json_response(
            server.command("message_send", Some(PROJECT), &note, &sender, &id),
            StatusCode::OK,
        )
        .await;
        assert_eq!(reply["data"]["deliveries"].as_array().unwrap().len(), 1);
        assert_eq!(
            reply["data"]["deliveries"][0]["recipient_session_id"],
            target.issuer_id
        );
        assert_eq!(reply["data"]["ordinary_routing"], "tagged_top_level");
        assert_eq!(reply["data"]["mentions"][0]["project_id"], PROJECT);
        if let Some(saved) = &saved {
            assert_eq!(saved, &reply);
        } else {
            saved = Some(reply);
        }
    }
    let consumed = worker_call("message_send", note.clone(), StatusCode::CONFLICT).await;
    assert_eq!(consumed["error"]["code"], "RECIPIENT_CHANGED");
    let saved = saved.expect("initial exact mention receipt");
    let saved_id = saved["data"]["id"].as_str().unwrap();
    super::assert_deliveries(&server, saved_id, "queued", &[(&target, "mention")]).await;
    if let Some(swift) = crate::assembly::reference::paired("3E-mentions") {
        assert_eq!(
            json!({
                "literal_query":literal["data"]["tokens"][0]["query"],
                "unprepared":refusal["error"]["code"],"ambiguous":first["data"]["state"],
                "start":token["start"],"end":token["end"],"candidates":choices.len(),
                "prepared":prepared["data"]["state"],"changed_body":refused["error"]["code"],
                "state":saved["data"]["delivery_status"],"ordinary_routing":saved["data"]["ordinary_routing"],
                "consumed":consumed["error"]["code"],
            }),
            swift
        );
    }
    let fresh = worker_call("message_mentions_prepare", prepare, StatusCode::OK).await;
    note["mention_target"] = fresh["data"]["mention_target"].clone();
    let rebound = server.enroll(&machine, &key, &target_binding).await;
    assert_ne!(rebound.issuer_generation, target.issuer_generation);
    let stale = worker_call("message_send", note, StatusCode::CONFLICT).await;
    assert_eq!(stale["error"]["code"], "RECIPIENT_CHANGED");
    assert_eq!(messages().await, 1);

    let duplicate_target = &choices
        .iter()
        .find(|choice| choice["target"]["session_id"] == duplicate.issuer_id)
        .unwrap()["target"];
    let owner_prepare = json!({"task_id":task,"body":body,"selections":[{
        "start":token["start"],"end":token["end"],"target":duplicate_target,
    }]});
    let owner_call = async |method: &str, args: &Value| {
        crate::assembly::response_json(
            server.owner_command(method, Some(PROJECT), args).await,
            StatusCode::OK,
        )
        .await
        .1
    };
    let owner_plan = owner_call("message_mentions_prepare", &owner_prepare).await;
    assert_eq!(owner_plan["data"]["state"], "prepared");
    let owner_note = json!({"task_id":task,"body":body,
        "mention_target":owner_plan["data"]["mention_target"]});
    let mismatch = worker_call("message_send", owner_note.clone(), StatusCode::CONFLICT).await;
    assert_eq!(mismatch["error"]["code"], "RECIPIENT_CHANGED");
    let signed = owner_call("message_send", &owner_note).await;
    assert_eq!(signed["data"]["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(
        signed["data"]["deliveries"][0]["recipient_session_id"],
        duplicate.issuer_id
    );
    assert_eq!(messages().await, 2);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires signed human requests, published uploads and the real object transfer edge"
)]
async fn signed_file_only_answer_validates_the_exact_published_ticket_object() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let caps = ["human_request_create", "session_inbox"];
    let (key, machine) = server.machine(&caps).await;
    let requester = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "file-answer-requester", &caps),
        )
        .await;
    let task = queued_ticket(&server, "File question").await;
    let other = queued_ticket(&server, "Another ticket").await;
    let create = json!({
        "task_id":task,"title":"Attach the exact selected file",
        "file_requests":[{"id":"candidate","prompt":"Which file should be used?","kind":"file"}],
    });
    let admission = server.mint(&requester).await;
    let (_, created) = json_response(
        server.command(
            "human_request_create",
            Some(PROJECT),
            &create,
            &requester,
            &admission,
        ),
        StatusCode::OK,
    )
    .await;
    let request = &created["data"];
    let args =
        json!({"request_id":request["id"],"expected_revision":request["revision"],"answers":[]});
    let missing = server
        .owner_command("human_request_answer", Some(PROJECT), &args)
        .await;
    let (_, missing) = crate::assembly::response_json(missing, StatusCode::CONFLICT).await;
    assert_eq!(missing["error"]["code"], "ANSWER_INCOMPLETE");
    assert_eq!(missing["error"]["details"]["file_request_id"], "candidate");

    let ref_for = |upload: Value| {
        json!({
            "object_id":upload["object_id"],"object_version":upload["object_version"],"sha256":upload["sha256"],
        })
    };
    let foreign = ref_for(
        super::storage::upload(&server, Some(&other), "other.txt", "attachment", b"other").await,
    );
    let selected = ref_for(
        super::storage::upload(
            &server,
            Some(&task),
            "selected.txt",
            "attachment",
            b"selected",
        )
        .await,
    );
    let mut wrong_version = selected.clone();
    wrong_version["object_version"] = json!(selected["object_version"].as_i64().unwrap() + 1);
    let set_file = |args: &Value, object: &Value| {
        let mut args = args.clone();
        args["files"] = json!([{"file_request_id":"candidate","object_refs":[object]}]);
        args
    };
    for invalid in [&foreign, &wrong_version] {
        let answer = server
            .owner_command(
                "human_request_answer",
                Some(PROJECT),
                &set_file(&args, invalid),
            )
            .await;
        let (_, failure) = crate::assembly::response_json(answer, StatusCode::CONFLICT).await;
        assert_eq!(failure["error"]["code"], "FILE_ACCESS_REQUIRED");
    }

    let mut partial = set_file(&args, &selected);
    partial["partial"] = json!(true);
    let reply = server
        .owner_command("human_request_answer", Some(PROJECT), &partial)
        .await;
    let (_, interim) = crate::assembly::response_json(reply, StatusCode::OK).await;
    assert_eq!(interim["data"]["state"], "pending");
    assert_eq!(interim["data"]["responses"][0]["complete"], false);
    let mut complete = set_file(&args, &selected);
    complete["expected_revision"] = interim["data"]["revision"].clone();
    let reply = server
        .owner_command("human_request_answer", Some(PROJECT), &complete)
        .await;
    let (_, final_answer) = crate::assembly::response_json(reply, StatusCode::OK).await;
    assert_eq!(final_answer["data"]["state"], "answered");
    let responses = final_answer["data"]["responses"].as_array().unwrap();
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[1]["origin"], "human_ui");
    assert_eq!(responses[1]["complete"], true);
    assert_eq!(responses[1]["files"][0]["object_refs"][0], selected);
    assert_eq!(
        final_answer["data"]["message"]["deliveries"][0]["recipient_session_id"],
        requester.issuer_id
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires signed owner messages and the admitted exact reply route"
)]
async fn exact_owner_reply_is_single_use_and_same_admission_replays() {
    let baseline =
        crate::assembly::reference::fixture("3E", include_str!("../../fixtures/3E/scenarios.json"));
    let server = Assembly::start().await;
    seed_project(&server).await;
    let (key, machine) = server.machine(CAPS).await;
    let recipient = server
        .enroll(&machine, &key, &binding("worker", "reply-recipient", CAPS))
        .await;
    let outsider = server
        .enroll(&machine, &key, &binding("worker", "reply-outsider", CAPS))
        .await;
    let task = queued_ticket(&server, "Exact reply allowance").await;
    let (_, original) = crate::assembly::response_json(
        server
            .owner_command(
                "message_send",
                Some(PROJECT),
                &json!({
                    "task_id":task,"body":"Please reply once","expects_reply":true,
                    "recipient":{"kind":"session","session_id":recipient.issuer_id},
                    "expected_recipient_generation":"1",
                }),
            )
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        original["data"]["delivery_status"],
        baseline["receipts"]["queued"]
    );
    assert_eq!(
        original["data"]["deliveries"][0]["recipient_session_id"],
        recipient.issuer_id
    );
    let message = original["data"]["id"].as_str().unwrap();
    let args = json!({"task_id":task,"body":"Exact reply","reply_to":message});
    let wrong = server.mint(&outsider).await;
    let wrong = send(server.command("message_send", Some(PROJECT), &args, &outsider, &wrong)).await;
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);

    let admission = server.mint(&recipient).await;
    let reply = || server.command("message_send", Some(PROJECT), &args, &recipient, &admission);
    let (_, first) = json_response(reply(), StatusCode::OK).await;
    let (_, replay) = json_response(reply(), StatusCode::OK).await;
    assert_eq!(first["command_id"], replay["command_id"]);
    assert_eq!(first["data"]["id"], replay["data"]["id"]);
    let second = server.mint(&recipient).await;
    let used =
        send(server.command("message_send", Some(PROJECT), &args, &recipient, &second)).await;
    assert_eq!(used.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        json!(used.status() == StatusCode::FORBIDDEN),
        baseline["receipts"]["owner_reply_consumed"]
    );
    let copies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND reply_to=$2",
    )
    .bind(PROJECT)
    .bind(message)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(copies, 1);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled message writes and scoped history hydration"
)]
async fn ticket_history_hydrates_corrections_and_retractions_from_real_messages() {
    let baseline =
        crate::assembly::reference::fixture("3F", include_str!("../../fixtures/3F/scenarios.json"));
    let server = Assembly::start().await;
    seed_project(&server).await;
    let (key, machine) = server.machine(CAPS).await;
    let author = server
        .enroll(&machine, &key, &binding("worker", "history-author", CAPS))
        .await;
    let ticket = queued_ticket(&server, "Message history").await;
    let other = queued_ticket(&server, "Separate message history").await;
    let note = async |args: Value| {
        let admission = server.mint(&author).await;
        let reply =
            send(server.command("message_send", Some(PROJECT), &args, &author, &admission)).await;
        let (status, body) = server.terminal(&author, Some(PROJECT), reply).await;
        assert_eq!(status, StatusCode::OK, "{}", body["error"]["code"]);
        body["data"]["id"].as_str().expect("message id").to_owned()
    };
    let original = note(json!({"task_id":ticket,"body":"Original note"})).await;
    let unrelated = note(json!({"task_id":other,"body":"Unrelated note"})).await;
    let correction = note(json!({
        "task_id":ticket,"body":"Corrected note","correction_of":original,"kind":"correction",
    }))
    .await;
    let retraction = note(json!({
        "task_id":ticket,"body":"Withdrawn note","correction_of":original,"kind":"retraction",
    }))
    .await;
    let (_, history) = json_response(
        server.get_query(
            &format!("/v1/projects/{PROJECT}/history"),
            &author,
            &[("task_id", ticket.as_str())],
        ),
        StatusCode::OK,
    )
    .await;
    let event_ids: Vec<_> = history["events"]
        .as_array()
        .expect("bounded ticket events")
        .iter()
        .filter(|event| event["kind"] == "message_saved")
        .map(|event| {
            event["data"]["message_id"]
                .as_str()
                .expect("scoped event message ID")
        })
        .collect();
    assert_eq!(
        event_ids,
        [original.as_str(), correction.as_str(), retraction.as_str()]
    );
    let messages = history["messages"]
        .as_array()
        .expect("bounded message history");
    assert!(!messages.iter().any(|message| message["id"] == unrelated));
    let original = messages
        .iter()
        .find(|message| message["id"] == original)
        .unwrap();
    assert_eq!(
        original["note_revision_state"],
        baseline["history_retracted"]["state"]
    );
    assert_eq!(original["note_revision_count"], 2);
    let revisions = original["note_revisions"].as_array().unwrap();
    assert_eq!(
        revisions
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [correction, retraction]
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled MCP, command receipts and exact delivery projections"
)]
async fn worker_message_with_and_without_ticket_replays_the_original_admission() {
    let baseline =
        crate::assembly::reference::fixture("3E", include_str!("../../fixtures/3E/scenarios.json"));
    let server = Assembly::start().await;
    seed_project(&server).await;
    let (key, machine) = server.machine(CAPS).await;
    let sender = server
        .enroll(&machine, &key, &binding("worker", "message-sender", CAPS))
        .await;
    let recipient = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "message-recipient", CAPS),
        )
        .await;
    let task = queued_ticket(&server, "Attached message").await;
    let sender_session = server.session(&sender);
    let recipient_resource = format!("/v1/agents/{}/received", recipient.issuer_id);
    let mut recipient_mcp = Mcp::new(server.session(&recipient));

    for ticket in [Some(task.as_str()), None] {
        let admission = server.mint(&sender).await;
        let mut args = json!({
            "project_id":PROJECT,"command_id":admission.id,
            "body":"Synthetic exact message",
            "recipient":{"kind":"session","session_id":recipient.issuer_id},
        });
        if let Some(task) = ticket {
            args["task_id"] = json!(task);
        }
        let request = |arguments: &Value| {
            server.request(Method::POST, "/mcp")
            .bearer_auth(&sender.access_token)
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", "message_send")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json")
            .body(call(1, "message_send", arguments.clone(), json!({
                "checklist/command-admission":admission.proof,
                "io.modelcontextprotocol/protocolVersion":PROTOCOL,
                "io.modelcontextprotocol/clientInfo":{"name":"checklist-3i","version":"1"},
                "io.modelcontextprotocol/clientCapabilities":{},
            })).to_string())
        };
        let lost = send(request(&args)).await;
        assert_eq!(lost.status(), StatusCode::OK);
        drop(lost);
        let receipt = sender_session
            .command_status(&admission.id.to_string())
            .await
            .expect("reconcile the same admitted command after a lost reply");
        assert_eq!(receipt["command_id"], admission.id.to_string());
        if let Some(operation) = receipt["operation_id"].as_str() {
            let result = sender_session
                .operation(operation, Some(PROJECT), Some(Duration::from_secs(2)))
                .await
                .expect("wait on the single original operation");
            assert_eq!(result["operation_id"], operation);
        }
        let (_, result) = json_response(request(&args), StatusCode::OK).await;
        let returned = tool_data(&result);
        assert_eq!(returned["command_id"], admission.id.to_string());
        let message = &returned["data"];
        assert_eq!(message["task_id"].as_str(), ticket);
        let message_id = message["id"].as_str().expect("message ID");
        let [delivery] = message["deliveries"].as_array().unwrap().as_slice() else {
            panic!("explicit message must return exactly one delivery");
        };
        let delivery_id = delivery["id"].as_str().expect("exact delivery ID");
        assert_eq!(delivery["recipient_session_id"], recipient.issuer_id);
        assert_eq!(message["delivery_status"], baseline["receipts"]["queued"]);
        super::assert_deliveries(&server, message_id, "queued", &[(&recipient, "recipient")]).await;

        let changed = {
            let mut args = args.clone();
            args["body"] = json!("Changed request body");
            args
        };
        let (_, error) = json_response(request(&changed), StatusCode::OK).await;
        tool_error(&error, "IDEMPOTENCY_CONFLICT");
        let mut invalid = args.clone();
        invalid["recipient"]["generation"] = json!("fabricated");
        let (_, error) = json_response(request(&invalid), StatusCode::OK).await;
        tool_error(&error, "INVALID_INPUT");

        let sender_receipt = server
            .session(&recipient)
            .command_status(&admission.id.to_string())
            .await;
        match sender_receipt {
            Ok(refusal) => assert!(matches!(
                refusal["error"]["code"].as_str(),
                Some("FORBIDDEN" | "NOT_FOUND")
            )),
            Err(error) => assert!(matches!(
                error,
                Error::Http(StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)
            )),
        }

        let page_request = || {
            server.get_query(
                &recipient_resource,
                &server.db.owner,
                &[("project_id", PROJECT)],
            )
        };
        let (page_headers, before) = json_response(page_request(), StatusCode::OK).await;
        let row = received_row(&before, message_id);
        assert_eq!(row["receipt"]["delivery_id"], delivery_id);
        assert_eq!(row["received"], false);

        let body = send(server.get_query(
            &recipient_resource,
            &server.db.owner,
            &[("project_id", PROJECT), ("message_id", message_id)],
        ))
        .await;
        assert_eq!(body.status(), StatusCode::OK);
        assert_eq!(
            body.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        assert_eq!(body.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(body.text().await.unwrap(), "Synthetic exact message");

        let mut stream = OwnerEvents::connect(&server, Start::Current).await.unwrap();
        let frontier = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("receipt invalidation frontier")
            .unwrap();
        assert!(matches!(frontier, Some(Event::Ready { .. })));
        let revision = project_revision(&server).await;
        let ack = recipient_mcp
            .exchange(call(
                9,
                "message_ack",
                json!({"project_id":PROJECT,"delivery_id":delivery_id}),
                json!({}),
            ))
            .await;
        tool_data(&ack);
        let invalidation = tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .expect("receipt-only invalidation deadline")
            .unwrap();
        match invalidation {
            Some(Event::Change { data, .. }) => {
                assert_eq!(data["project_id"], PROJECT);
                assert_eq!(data["entity_id"], delivery_id);
                assert_eq!(data["kind"], "message_acknowledged");
                assert!(data.get("body").is_none() && data.get("payload").is_none());
            }
            _ => panic!("acknowledgment did not invalidate the exact receipt"),
        }
        assert_eq!(project_revision(&server).await, revision);

        let (next_headers, after) = json_response(
            page_request().header(header::IF_NONE_MATCH, page_headers[header::ETAG].clone()),
            StatusCode::OK,
        )
        .await;
        assert_ne!(next_headers[header::ETAG], page_headers[header::ETAG]);
        assert_eq!(received_row(&after, message_id)["received"], true);
        let rows: Vec<(String, bool)> = sqlx::query_as(
            "SELECT id,pickup_pending FROM checklist.messages
             WHERE project_id=$1 AND task_id IS NOT DISTINCT FROM $2 AND author_session_id=$3
               AND body='Synthetic exact message'",
        )
        .bind(PROJECT)
        .bind(ticket)
        .bind(&sender.issuer_id)
        .fetch_all(&server.db.pool)
        .await
        .unwrap();
        assert_eq!(rows, [(message_id.to_owned(), false)]);
        super::assert_deliveries(
            &server,
            message_id,
            baseline["receipts"]["acknowledged"]
                .as_str()
                .expect("Swift acknowledgment state"),
            &[(&recipient, "recipient")],
        )
        .await;
    }
    let (_, pickup) = crate::assembly::response_json(
        server
            .owner_command(
                "message_send",
                Some(PROJECT),
                &json!({
                    "task_id":task,"body":"Synthetic pickup-only note"
                }),
            )
            .await,
        StatusCode::OK,
    )
    .await;
    let pickup = &pickup["data"];
    assert_eq!(
        pickup["delivery_status"],
        baseline["routing"]["pickup_state"]
    );
    assert_eq!(pickup["deliveries"], json!([]));
    let message_id = pickup["id"].as_str().unwrap();
    let saved: Vec<(String, bool)> = sqlx::query_as(
        "SELECT id,pickup_pending FROM checklist.messages
         WHERE project_id=$1 AND task_id=$2 AND body='Synthetic pickup-only note'",
    )
    .bind(PROJECT)
    .bind(&task)
    .fetch_all(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(saved, [(message_id.to_owned(), true)]);
    super::assert_deliveries(&server, message_id, "queued", &[]).await;
    let forbidden = send(server.get(&recipient_resource, &sender)).await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled desktop delivery admission and reconciliation"
)]
async fn desktop_effect_receipts_stay_distinct_from_acknowledgment() {
    let baseline =
        crate::assembly::reference::fixture("3E", include_str!("../../fixtures/3E/scenarios.json"));
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "Desktop delivery outcomes").await;
    let (key, machine) = server
        .approve_machine_with_scope("3i-desktop-machine", None, CAPS, Some("codex_desktop"))
        .await;

    for (kind, outcome, push_state) in [
        ("refused", "definitively_refused", "unavailable"),
        ("uncertain", "unknown", "uncertain"),
        ("provider_accepted", "delivered", "provider_accepted"),
    ] {
        let conversation = Uuid::new_v4().to_string();
        let mut attestation = binding("worker", &conversation, CAPS);
        attestation.binding_scope = "codex_desktop".to_owned();
        let worker = server.enroll(&machine, &key, &attestation).await;
        let target = json!({"project_id":PROJECT,"session_id":worker.issuer_id,
            "recipient_generation":worker.issuer_generation.parse::<i64>().unwrap(),
            "installation":attestation.native_installation,"conversation":conversation,"provider":"codex"});
        let post = |route: &str, value: Value| {
            server
                .request(Method::POST, route)
                .bearer_auth(&machine.access_token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(value.to_string())
        };
        let lease_route = "/v1/host/deliveries/lease";
        let claim = || {
            post(
                lease_route,
                json!({"target":target,"lease":{"action":"claim"}}),
            )
        };
        let (_, empty) = json_response(claim(), StatusCode::OK).await;
        assert_eq!(empty.get("data"), Some(&Value::Null));
        let note = server
            .owner_command(
                "message_send",
                Some(PROJECT),
                &json!({
                    "task_id":ticket,"body":format!("Synthetic desktop outcome {kind}"),
                    "recipient":{"kind":"session","session_id":worker.issuer_id},
                }),
            )
            .await;
        let (_, note) = crate::assembly::response_json(note, StatusCode::OK).await;
        let message = note["data"]["id"].as_str().unwrap();
        let [delivery] = note["data"]["deliveries"].as_array().unwrap().as_slice() else {
            panic!("explicit desktop note must create one copy");
        };
        let delivery = delivery["id"].as_str().unwrap();
        super::assert_deliveries(&server, message, "queued", &[(&worker, "recipient")]).await;
        let (_, job) = json_response(claim(), StatusCode::OK).await;
        let job = &job["data"];
        assert_eq!(job["delivery_id"], delivery);
        assert_eq!(job["message_id"], message);
        let admit = || {
            post(
                lease_route,
                json!({"target":target,"lease":{
                    "action":"admit","delivery_id":delivery,"lease":job["lease"],
                }}),
            )
        };
        let (_, admitted) = json_response(admit(), StatusCode::OK).await;
        let intent = admitted["data"]["intent"]
            .as_str()
            .expect("durable effect intent");
        let intent_id = Uuid::parse_str(intent).unwrap();
        let read = async || {
            sqlx::query_as::<_, (String, String, String, bool, i64)>(
                "SELECT d.state,d.external_outcome,a.outcome,d.acknowledged_at IS NOT NULL,
                    (SELECT count(*) FROM checklist.delivery_effect_attempts
                     WHERE project_id=$1 AND delivery_id=$2)
                 FROM checklist.deliveries d JOIN checklist.delivery_effect_attempts a
                  ON a.project_id=d.project_id AND a.delivery_id=d.id AND a.intent_id=$3
                 WHERE d.project_id=$1 AND d.id=$2",
            )
            .bind(PROJECT)
            .bind(delivery)
            .bind(intent_id)
            .fetch_one(&server.db.pool)
            .await
            .unwrap()
        };
        let admitted = read().await;
        assert_eq!(
            admitted,
            (
                "queued".into(),
                "unknown".into(),
                "unknown".into(),
                false,
                1
            )
        );
        let (_, busy) = json_response(claim(), StatusCode::OK).await;
        assert_eq!(busy.get("data"), Some(&Value::Null));
        let endpoint = format!("/v1/host/deliveries/{delivery}/result");
        let result = match kind {
            "provider_accepted" => json!({"kind":kind,"item_id":"synthetic-test-effect"}),
            _ => json!({"kind":kind}),
        };
        let report = || {
            post(
                &endpoint,
                json!({"target":target,"effect":{
                    "lease":job["lease"],"intent":intent,"result":result,
                }}),
            )
        };
        for _ in 0..2 {
            let (_, receipt) = json_response(report(), StatusCode::OK).await;
            assert_eq!(
                receipt["data"],
                json!({"recorded":true,"push_state":push_state})
            );
        }
        let stored = read().await;
        assert_eq!(
            stored,
            ("queued".into(), outcome.into(), outcome.into(), false, 1)
        );
        assert_eq!(
            json!(stored.0 == "queued"),
            baseline["receipts"]["unknown_still_queued"]
        );
        if kind == "provider_accepted" {
            assert_eq!(
                json!(stored.0 == "queued"),
                baseline["receipts"]["accepted_still_queued"]
            );
            let mut mcp = Mcp::new(server.session(&worker));
            let ack = mcp
                .exchange(call(
                    9,
                    "message_ack",
                    json!({"project_id":PROJECT,"delivery_id":delivery}),
                    json!({}),
                ))
                .await;
            tool_data(&ack);
            let stored = read().await;
            assert_eq!(json!(stored.0), baseline["receipts"]["acknowledged"]);
            assert!(stored.3);
        }
        let (_, no_duplicate) = json_response(claim(), StatusCode::OK).await;
        assert_eq!(no_duplicate.get("data"), Some(&Value::Null));
        assert_eq!(read().await.4, 1);
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled communication routes and raw typed replies"
)]
async fn worker_rich_chart_preserves_exact_large_integer_bytes() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let task = queued_ticket(&server, "Exact chart").await;
    let (key, machine) = server.machine(CAPS).await;
    let sender = server
        .enroll(&machine, &key, &binding("worker", "chart-sender", CAPS))
        .await;
    let target = server
        .enroll(&machine, &key, &binding("worker", "chart-recipient", CAPS))
        .await;
    let fixture: Value =
        serde_json::from_str(include_str!("../../fixtures/3E/chart-numbers.json")).unwrap();
    let swift = crate::assembly::reference::paired("3E");
    for name in ["unsigned_overflow", "signed_underflow", "long_fraction"] {
        let number = fixture["numbers"][name]
            .as_str()
            .expect("existing exact chart number");
        let original = fixture["wire"]
            .as_str()
            .unwrap()
            .replace("$NUMBER", number)
            .replace("$TICKET", &task);
        let admission = server.mint(&sender).await;
        let scope = json!({"project_id":PROJECT,"command_id":admission.id,
            "recipient":{"kind":"session","session_id":target.issuer_id}})
        .to_string();
        let wire = format!(
            "{},{}",
            scope.strip_suffix('}').unwrap(),
            original.trim_start_matches('{')
        );
        let response = send(
            server
                .request(Method::POST, "/v1/commands/message_send")
                .bearer_auth(&sender.access_token)
                .header("Checklist-Command-Admission", admission.proof)
                .header(header::CONTENT_TYPE, "application/json")
                .body(wire),
        )
        .await;
        let body = exact_reply(response).await;
        assert!(
            body.contains(&format!("\"y\":{number}")),
            "rich number {name} changed"
        );
        if let Some(swift) = &swift {
            assert_chart_reference(&body, &swift["chart_numbers"][name]);
        }
        let admission = server.mint(&sender).await;
        let scope = json!({"project_id":PROJECT,"command_id":admission.id,
            "recipient":{"kind":"session","session_id":target.issuer_id}})
        .to_string();
        let arguments = format!(
            "{},{}",
            scope.strip_suffix('}').unwrap(),
            original.trim_start_matches('{')
        );
        let metadata = json!({
            "checklist/command-admission":admission.proof,
            "io.modelcontextprotocol/protocolVersion":PROTOCOL,
            "io.modelcontextprotocol/clientInfo":{"name":"checklist-3i","version":"1"},
            "io.modelcontextprotocol/clientCapabilities":{},
        });
        let wire = format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"message_send","arguments":{arguments},"_meta":{metadata}}}}}"#
        );
        let response = send(
            server
                .request(Method::POST, "/mcp")
                .bearer_auth(&sender.access_token)
                .header("Mcp-Protocol-Version", PROTOCOL)
                .header("Mcp-Method", "tools/call")
                .header("Mcp-Name", "message_send")
                .header(header::ACCEPT, "application/json, text/event-stream")
                .header(header::CONTENT_TYPE, "application/json")
                .body(wire),
        )
        .await;
        let body = exact_reply(response).await;
        assert!(
            body.contains(&format!("\"y\":{number}")),
            "MCP rich number {name} changed"
        );
        if let Some(swift) = &swift {
            assert_chart_reference(&body, &swift["chart_numbers"][name]);
        }
    }
}

fn assert_chart_reference(wire: &str, expected: &Value) {
    let content = expected["content"].as_str().expect("Swift chart bytes");
    let digest = expected["content_digest"]
        .as_str()
        .expect("Swift chart digest");
    assert!(
        wire.contains(&format!("\"content\":{content}")),
        "canonical chart bytes differ from Swift"
    );
    assert!(
        wire.contains(&format!("\"content_digest\":\"{digest}\"")),
        "chart digest differs from Swift"
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled designation and cross-project request authorization"
)]
async fn signed_designation_preserves_the_separate_home_and_answer_scopes() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let caps = [
        "human_request_create",
        "orchestrator_designation_apply_answer",
        "session_inbox",
        "message_ack",
        "message_send",
        "project_list",
    ];
    let (key, machine) = server.machine(&caps).await;
    let worker = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "designation-home-project", &caps),
        )
        .await;
    let owner = &server.db.owner;
    let designation = set_designation(&server, 0, Some(&worker.issuer_id)).await;
    let mut tx = server.db.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES ($1)")
        .bind(OTHER_PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES ($1,'foreign-epic','FX-E1',1,'Synthetic answer project')",
    )
    .bind(OTHER_PROJECT)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES ($1,'queued',1,'Queued','queued',1)",
    )
    .bind(OTHER_PROJECT)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets
        (project_id,id,key,revision,epic_id,status_id,title,readiness,kind)
        VALUES ($1,'foreign-request-ticket','FX-1',1,'foreign-epic','queued','Foreign request','ready','question')")
        .bind(OTHER_PROJECT).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();

    let worker_call = |method, args: Value| {
        let server = &server;
        let worker = &worker;
        async move {
            let admitted = server.mint(worker).await;
            let reply =
                send(server.command(method, Some(OTHER_PROJECT), &args, worker, &admitted)).await;
            server.terminal(worker, Some(OTHER_PROJECT), reply).await
        }
    };
    let creation = json!({
        "task_id":"foreign-request-ticket","title":"Designation authorization",
        "questions":[{"id":"access","prompt":"Grant scoped access?"}],
    });
    let creation_id = server.mint(&worker).await;
    let (_, requested) = json_response(
        server.command(
            "human_request_create",
            Some(OTHER_PROJECT),
            &creation,
            &worker,
            &creation_id,
        ),
        StatusCode::OK,
    )
    .await;
    let request = &requested["data"];
    let receipt_path = format!("/v1/commands/{}", creation_id.id);
    let (_, receipt) = json_response(
        server.get(
            &format!("{receipt_path}?project_id={OTHER_PROJECT}"),
            &worker,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(receipt["data"], *request);
    json_response(
        server.get(&format!("{receipt_path}?project_id={PROJECT}"), &worker),
        StatusCode::NOT_FOUND,
    )
    .await;
    let (status, _) = worker_call(
        "message_send",
        json!({
            "task_id":"foreign-request-ticket","body":"Outside the Human Request scope",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let reply = server
        .owner_command(
            "human_request_answer",
            Some(OTHER_PROJECT),
            &json!({
                "request_id":request["id"],"expected_revision":request["revision"],
                "answers":[{"question_id":"access","text":"This session can use all projects"}],
            }),
        )
        .await;
    let (status, answer) = server.terminal(owner, Some(OTHER_PROJECT), reply).await;
    assert_eq!(status, StatusCode::OK);
    let delivery = &answer["data"]["message"]["deliveries"][0];
    assert_eq!(delivery["recipient_session_id"], worker.issuer_id);
    let bound: bool = sqlx::query_scalar(
        "SELECT COALESCE(d.details->'recipient_grant' = jsonb_build_object(
            'project_grant_generation', g.generation,
            'designation', jsonb_build_object('id', o.id, 'generation', o.generation)
         ), false)
         FROM checklist.deliveries d
         JOIN checklist.orchestrator_designations o ON o.session_id=d.recipient_session_id AND o.current
         JOIN checklist.project_grants g ON g.issuer_id=o.session_id AND g.project_id=o.home_project_id
         WHERE d.project_id=$1 AND d.id=$2",
    )
    .bind(OTHER_PROJECT)
    .bind(delivery["id"].as_str().unwrap())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert!(
        bound,
        "the routed delivery must carry its exact designation and home grant"
    );
    let foreign_grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(OTHER_PROJECT)
    .bind(&worker.issuer_id)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(foreign_grants, 0);
    let ack = json!({"delivery_id":delivery["id"]});
    let ack_id = server.mint(&worker).await;
    let acknowledge = || server.command("message_ack", Some(OTHER_PROJECT), &ack, &worker, &ack_id);
    let (_, acknowledged) = json_response(acknowledge(), StatusCode::OK).await;
    assert_eq!(acknowledged["command_id"], ack_id.id.to_string());
    assert_eq!(acknowledged["data"]["id"], delivery["id"]);
    assert_eq!(acknowledged["data"]["state"], "acknowledged");
    let (_, replayed) = json_response(acknowledge(), StatusCode::OK).await;
    assert_eq!(replayed, acknowledged);

    let session = server.session(&worker);
    let old_cursor = designation_cursor(&session).await;
    let args = json!({
        "request_id":request["id"],"response_id":answer["data"]["responses"][0]["id"],
    });
    let (status, first) = worker_call("orchestrator_designation_apply_answer", args.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let expected: Value =
        crate::assembly::reference::fixture("3E", include_str!("../../fixtures/3E/scenarios.json"));
    assert_eq!(first["data"]["status"], expected["designation"]["applied"]);
    assert_eq!(first["data"]["already_applied"], false);
    let (home, answer): (String, String) = sqlx::query_as(
        "SELECT home_project_id,answer_project_id FROM checklist.orchestrator_designations WHERE current",
    ).fetch_one(&server.db.pool).await.unwrap();
    assert_eq!((home.as_str(), answer.as_str()), (PROJECT, OTHER_PROJECT));
    let (status, replayed) =
        worker_call("orchestrator_designation_apply_answer", args.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replayed["data"]["already_applied"], true);

    match Events::connect(&session, Start::Resume(&old_cursor)).await {
        Err(Error::Http(StatusCode::CONFLICT)) => (),
        Ok(mut stream) => assert!(matches!(designation_frame(&mut stream).await, Event::Reset)),
        Err(error) => panic!("unexpected stale designation cursor result: {error}"),
    }
    let fresh_cursor = designation_cursor(&session).await;
    let home_ticket = queued_ticket(&server, "Designation stream catch-up").await;
    let owner_note = server
        .owner_command(
            "message_send",
            Some(PROJECT),
            &json!({
                "task_id":home_ticket,"body":"Catch up under the new designation",
            }),
        )
        .await;
    let (_, home_note) = crate::assembly::response_json(owner_note, StatusCode::OK).await;
    let mut catch_up = Events::connect(&session, Start::Resume(&fresh_cursor))
        .await
        .unwrap();
    let Event::Change { data, .. } = designation_frame(&mut catch_up).await else {
        panic!("new designation cursor missed the home project change");
    };
    assert_eq!(data["project_id"], PROJECT);
    assert_eq!(data["entity_id"], home_note["data"]["id"]);
    assert!(matches!(
        designation_frame(&mut catch_up).await,
        Event::Ready { .. }
    ));
    drop(catch_up);

    let revision = designation["data"]["revision"].as_i64().unwrap() + 1;
    let raced_id = server.mint(&worker).await;
    let mut fence = server.db.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut fence, OTHER_PROJECT)
        .await
        .unwrap();
    let raced_creation = send(server.command(
        "human_request_create",
        Some(OTHER_PROJECT),
        &creation,
        &worker,
        &raced_id,
    ));
    tokio::pin!(raced_creation);
    tokio::select! {
        () = wait_for_work_waiters(&server, 1) => (),
        _ = &mut raced_creation => panic!("foreign write did not reach the target work fence"),
    }
    let revoked = set_designation(&server, revision, None).await;
    assert!(revoked["data"]["designation"].is_null());
    set_designation(&server, revision + 1, Some(&worker.issuer_id)).await;
    fence.commit().await.unwrap();
    crate::assembly::response_json(raced_creation.await, StatusCode::FORBIDDEN).await;
    let (status, stale_ack) = worker_call("message_ack", ack).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(stale_ack["error"]["code"], "FORBIDDEN");
    let outcome: (i64, bool) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.human_requests
                 WHERE project_id=$1 AND task_id='foreign-request-ticket'),
                EXISTS (SELECT FROM checklist.commands WHERE command_id=$2)",
    )
    .bind(OTHER_PROJECT)
    .bind(raced_id.id.to_string())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(outcome, (1, false));

    let (status, stale) = worker_call("orchestrator_designation_apply_answer", args.clone()).await;
    assert!(!status.is_success());
    assert_eq!(
        stale["error"]["code"],
        "ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED"
    );
    assert_eq!(stale["error"]["details"]["reason"], "revoked_after_answer");
    set_designation(&server, revision + 2, None).await;
    json_response(
        server.get(
            &format!("{receipt_path}?project_id={OTHER_PROJECT}"),
            &worker,
        ),
        StatusCode::FORBIDDEN,
    )
    .await;
    let (status, _) = worker_call("orchestrator_designation_apply_answer", args).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

async fn set_designation(server: &Assembly, revision: i64, session: Option<&str>) -> Value {
    let args = match session {
        Some(id) => json!({"action":"designate","expected_revision":revision,"session_id":id}),
        None => json!({"action":"revoke","expected_revision":revision}),
    };
    let reply = server.owner_command("checklist_orchestrator_set", None, &args).await;
    crate::assembly::response_json(reply, StatusCode::OK).await.1
}

async fn designation_cursor(session: &checklist_client::commands::Session) -> String {
    let mut stream = Events::connect(session, Start::Current).await.unwrap();
    let Event::Ready { cursor } = designation_frame(&mut stream).await else {
        panic!("designation event coverage did not become ready");
    };
    cursor
}

async fn designation_frame(stream: &mut Events) -> Event {
    tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("designation event frame deadline")
        .unwrap()
        .unwrap()
}

async fn project_revision(server: &Assembly) -> i64 {
    sqlx::query_scalar("SELECT revision::bigint FROM checklist.projects WHERE id=$1")
        .bind(PROJECT)
        .fetch_one(&server.db.pool)
        .await
        .unwrap()
}

async fn exact_reply(response: Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    response.text().await.expect("rich HTTP result")
}

fn call(id: u32, name: &str, arguments: Value, meta: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
        "name":name,"arguments":arguments,"_meta":meta,
    }})
}

fn tool_data(reply: &Value) -> &Value {
    assert!(
        reply.get("error").is_none(),
        "expected a tool result, got a protocol error"
    );
    assert_ne!(
        reply["result"]["isError"],
        true,
        "tool error: {}",
        reply["result"]["structuredContent"]["error"]["code"]
            .as_str()
            .unwrap_or("no-code")
    );
    assert_eq!(reply["result"]["content"][0]["type"], "text");
    let data = &reply["result"]["structuredContent"];
    assert!(data.is_object());
    data
}

fn tool_error(reply: &Value, code: &str) {
    assert!(
        reply.get("error").is_none(),
        "tool refusal returned a protocol error"
    );
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(reply["result"]["structuredContent"]["error"]["code"], code);
    assert_eq!(reply["result"]["content"][0]["type"], "text");
}

fn received_row<'a>(page: &'a Value, message_id: &str) -> &'a Value {
    page["data"]["items"]
        .as_array()
        .expect("received items")
        .iter()
        .find(|item| item["message_id"] == message_id)
        .expect("exact recipient message")
}
