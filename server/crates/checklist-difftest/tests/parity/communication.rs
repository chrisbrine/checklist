use super::streams::OwnerEvents;
use super::{
    tickets::{queued_ticket, seed_project},
    work_fence::wait_for_work_waiters,
};
use crate::{
    assembly::{Assembly, binding, json_response, send, sign},
    identity_fixture::{Key, OTHER_PROJECT, PROJECT},
};
use checklist_client::commands::{
    Error,
    events::{Event, Events, Start},
    mcp::{Mcp, PROTOCOL},
};
use checklist_store::identity::Credentials;
use reqwest::{Method, Response, StatusCode, header};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

#[path = "communication/designation.rs"]
mod designation;
#[path = "communication/effects.rs"]
mod effects;
#[path = "communication/mentions.rs"]
mod mentions;
#[path = "communication/worker.rs"]
mod worker;

const CAPS: &[&str] = &[
    "message_send",
    "message_ack",
    "message_delivery_list",
    "session_inbox",
    "settings_read",
    "history_list",
];

pub(super) async fn new_worker(server: &Assembly, session: &str, caps: &[&str]) -> Credentials {
    enroll_worker(server, &server.machine(caps).await, session, caps).await
}

async fn enroll_worker(
    server: &Assembly,
    (key, machine): &(Key, Credentials),
    session: &str,
    caps: &[&str],
) -> Credentials {
    server
        .enroll(machine, key, &binding("worker", session, caps))
        .await
}

fn communication_baseline() -> Value {
    crate::assembly::reference::fixture("3E", include_str!("../../fixtures/3E/scenarios.json"))
}

pub(super) async fn owner_project_json(
    server: &Assembly,
    method: &str,
    args: &Value,
    status: StatusCode,
) -> Value {
    let reply = server.owner_command(method, Some(PROJECT), args).await;
    crate::assembly::response_json(reply, status).await.1
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the shipping owner note routes"
)]
async fn owner_note_destination_observes_the_live_unsliced_route() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let task = queued_ticket(&server, "Owner note destination").await;
    let caps = [
        "task_context",
        "work_claim",
        "message_send",
        "session_inbox",
    ];
    let worker = new_worker(&server, "destination-holder", &caps).await;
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
    json_response(
        server.command(
            "work_claim",
            Some(PROJECT),
            &json!({"task_id":task,"expected_revision":1}),
            &worker,
            &admission,
        ),
        StatusCode::OK,
    )
    .await;
    let after = read().await;
    assert_ne!(before["token"], after["token"]);
    assert_eq!(after["recipients"][0]["session_id"], worker.issuer_id);
    let (_, worker_read) = json_response(server.get(&path, &worker), StatusCode::OK).await;
    assert!(worker_read["data"].get("owner_note_destination").is_none());
    assert_destination_send(
        &server,
        &task,
        &before["token"],
        &after["token"],
        &worker.issuer_id,
    )
    .await;
    assert_triage_destination(&server).await;
}

async fn assert_destination_send(
    server: &Assembly,
    task: &str,
    before: &Value,
    after: &Value,
    worker: &str,
) {
    let note = |token: &Value| {
        json!({"task_id":task,"body":"Synthetic destination-bound note",
        "audience":"holder","expected_destination":token})
    };
    let stale =
        owner_project_json(server, "message_send", &note(before), StatusCode::CONFLICT).await;
    assert_eq!(stale["error"]["code"], "RECIPIENT_CHANGED");
    let sent = owner_project_json(server, "message_send", &note(after), StatusCode::OK).await;
    assert_eq!(
        sent["data"]["deliveries"][0]["recipient_session_id"],
        worker
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(task)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}

async fn assert_triage_destination(server: &Assembly) {
    let created = owner_project_json(
        server,
        "triage_create",
        &json!({"name":"Note destination plan"}),
        StatusCode::OK,
    )
    .await;
    let triage = created["data"]["id"].as_str().unwrap();
    let path = checklist_api::triages::LIST_PATH.replace("{project_id}", PROJECT);
    let (headers, view) = json_response(
        server.get(&format!("{path}?triage_id={triage}"), &server.db.owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(view["data"]["owner_note_destination"]["triage_id"], triage);
    let edited = owner_project_json(
        server,
        "triage_edit",
        &json!({
            "triage_id":triage,"expected_revision":created["data"]["revision"],
            "if_match":headers[header::ETAG].to_str().unwrap(),"name":"Renamed plan"
        }),
        StatusCode::OK,
    )
    .await;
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
    revoke_grant_after_note_commits(&server).await;
    let send_note = || {
        sign(
            server.command("message_send", Some(PROJECT), &args, owner, &command),
            owner,
            &proof,
            &server.db.owner_key,
        )
    };
    let (_, denied) = json_response(send_note(), StatusCode::CONFLICT).await;
    assert_unavailable_receipt(&denied, command.id);
    let (_, offline) = json_response(send_note(), StatusCode::CONFLICT).await;
    assert_unavailable_receipt(&offline, command.id);
    let (_, observed) = json_response(
        server.get(&format!("/v1/commands/{}", command.id), owner),
        StatusCode::CONFLICT,
    )
    .await;
    assert_unavailable_receipt(&observed, command.id);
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

async fn revoke_grant_after_note_commits(server: &Assembly) {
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
}

fn assert_unavailable_receipt(reply: &Value, command: Uuid) {
    assert_eq!(reply["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(reply["command_id"], command.to_string());
    assert!(reply.get("data").is_none());
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires admitted mention preparation and live project-scoped delivery"
)]
async fn prepared_mentions_bind_exact_body_selection_and_recipient_generation() {
    mentions::run().await;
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
    let requester = new_worker(&server, "file-answer-requester", &caps).await;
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
    assert_missing_answer_file(&server, &args).await;
    let (foreign, selected) = upload_answer_files(&server, &task, &other).await;
    let mut wrong_version = selected.clone();
    wrong_version["object_version"] = json!(selected["object_version"].as_i64().unwrap() + 1);
    for invalid in [&foreign, &wrong_version] {
        let failure = owner_project_json(
            &server,
            "human_request_answer",
            &set_answer_file(&args, invalid),
            StatusCode::CONFLICT,
        )
        .await;
        assert_eq!(failure["error"]["code"], "FILE_ACCESS_REQUIRED");
    }

    assert_complete_file_answer(&server, &args, &selected, &requester.issuer_id).await;
}

fn set_answer_file(args: &Value, object: &Value) -> Value {
    let mut args = args.clone();
    args["files"] = json!([{"file_request_id":"candidate","object_refs":[object]}]);
    args
}

async fn assert_complete_file_answer(
    server: &Assembly,
    args: &Value,
    selected: &Value,
    requester: &str,
) {
    let mut partial = set_answer_file(args, selected);
    partial["partial"] = json!(true);
    let interim =
        owner_project_json(server, "human_request_answer", &partial, StatusCode::OK).await;
    assert_eq!(interim["data"]["state"], "pending");
    assert_eq!(interim["data"]["responses"][0]["complete"], false);
    let mut complete = set_answer_file(args, selected);
    complete["expected_revision"] = interim["data"]["revision"].clone();
    let final_answer =
        owner_project_json(server, "human_request_answer", &complete, StatusCode::OK).await;
    assert_eq!(final_answer["data"]["state"], "answered");
    let responses = final_answer["data"]["responses"].as_array().unwrap();
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[1]["origin"], "human_ui");
    assert_eq!(responses[1]["complete"], true);
    assert_eq!(responses[1]["files"][0]["object_refs"][0], *selected);
    assert_eq!(
        final_answer["data"]["message"]["deliveries"][0]["recipient_session_id"],
        requester
    );
}

async fn assert_missing_answer_file(server: &Assembly, args: &Value) {
    let missing =
        owner_project_json(server, "human_request_answer", args, StatusCode::CONFLICT).await;
    assert_eq!(missing["error"]["code"], "ANSWER_INCOMPLETE");
    assert_eq!(missing["error"]["details"]["file_request_id"], "candidate");
}

async fn upload_answer_files(server: &Assembly, task: &str, other: &str) -> (Value, Value) {
    let ref_for = |upload: Value| {
        json!({
            "object_id":upload["object_id"],"object_version":upload["object_version"],"sha256":upload["sha256"],
        })
    };
    let foreign = ref_for(
        super::upload::upload(server, Some(other), "other.txt", "attachment", b"other").await,
    );
    let selected = ref_for(
        super::upload::upload(
            server,
            Some(task),
            "selected.txt",
            "attachment",
            b"selected",
        )
        .await,
    );
    (foreign, selected)
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires signed owner messages and the admitted exact reply route"
)]
async fn exact_owner_reply_is_single_use_and_same_admission_replays() {
    let baseline = communication_baseline();
    let server = Assembly::start().await;
    seed_project(&server).await;
    let machine = server.machine(CAPS).await;
    let recipient = enroll_worker(&server, &machine, "reply-recipient", CAPS).await;
    let outsider = enroll_worker(&server, &machine, "reply-outsider", CAPS).await;
    let task = queued_ticket(&server, "Exact reply allowance").await;
    let original = owner_project_json(
        &server,
        "message_send",
        &json!({
            "task_id":task,"body":"Please reply once","expects_reply":true,
            "recipient":{"kind":"session","session_id":recipient.issuer_id},
            "expected_recipient_generation":"1",
        }),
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
    assert_one_exact_reply(&server, message).await;
}

async fn assert_one_exact_reply(server: &Assembly, message: &str) {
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
    let author = new_worker(&server, "history-author", CAPS).await;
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
    assert_corrected_history(
        &history, &baseline, &original, &unrelated, correction, retraction,
    );
}

fn assert_corrected_history(
    history: &Value,
    baseline: &Value,
    original: &str,
    unrelated: &str,
    correction: String,
    retraction: String,
) {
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
        [original, correction.as_str(), retraction.as_str()]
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
    worker::check_admission_replay().await;
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled desktop delivery admission and reconciliation"
)]
async fn desktop_effect_receipts_stay_distinct_from_acknowledgment() {
    effects::run().await;
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled communication routes and raw typed replies"
)]
async fn worker_rich_chart_preserves_exact_large_integer_bytes() {
    worker::check_chart_numbers().await;
}
#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled designation and cross-project request authorization"
)]
async fn signed_designation_preserves_the_separate_home_and_answer_scopes() {
    designation::run().await;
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
