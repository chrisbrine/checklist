//! Each `INVALID_INPUT` of the local layer names its field and says what the field takes.

use super::{TICKET, assert_field, by_selector, call, mcp_reply, send, send_one};
use crate::harness::{MockReply, admit_reply};
use checklist_domain::media_intake::MAX_ROWS;
use serde_json::{Value, json};
use uuid::Uuid;

fn media(sources: Value) -> Value {
    json!({"project_id":"project","round_id":"round","sources":sources})
}

/// Send all calls on one channel. The server must not see any of them.
async fn assert_refusals(cases: Vec<(Value, &str)>) {
    let (calls, fields): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    let (replies, requests) = send(calls, |_| Vec::new()).await;
    assert!(requests.is_empty());
    assert_eq!(replies.len(), fields.len());
    for (data, field) in replies.iter().zip(fields) {
        assert_field(data, field);
    }
}

#[tokio::test]
async fn every_refused_argument_names_its_field() {
    let table: Vec<Value> = serde_json::from_str(include_str!("refusals.json")).unwrap();
    let case = |row| {
        let row: &Value = row;
        let tool = row["tool"].as_str().unwrap();
        (
            call(tool, row["arguments"].clone()),
            row["field"].as_str().unwrap(),
        )
    };
    assert_refusals(table.iter().map(case).collect()).await;
    let rows = json!(vec![json!({"path":"a.wav"}); MAX_ROWS + 1]);
    let mut long = by_selector(TICKET);
    long["description"] = json!("x".repeat(4001));
    let mut admission = call("attachment_add", by_selector(TICKET));
    admission["params"]["_meta"] = json!({"checklist/command-admission":"fixture-proof"});
    assert_refusals(vec![
        (call("media_intake_preview", media(rows)), "sources"),
        (call("attachment_add", long), "description"),
        (admission, "_meta"),
    ])
    .await;
}

#[tokio::test]
async fn an_oversized_call_names_its_arguments() {
    let mut external = json!({"project_id":"project","task_id":TICKET,"path":"a.txt"});
    external["mode"] = json!("external_reference");
    let calls = [
        ("attachment_add", by_selector(TICKET)),
        ("attachment_add", external),
        (
            "project_icon_import",
            json!({"project_id":"project","path":"a.png"}),
        ),
        (
            "import_preview",
            json!({"project_id":"project","path":"a.json"}),
        ),
        ("media_intake_preview", media(json!([{"path":"a.wav"}]))),
    ];
    let oversized = |(tool, arguments)| {
        let mut request = call(tool, arguments);
        request["params"]["_meta"] = json!({"fixture":"x".repeat(1024 * 1024)});
        (request, "arguments")
    };
    assert_refusals(calls.into_iter().map(oversized).collect()).await;
}

#[tokio::test]
async fn a_round_that_takes_no_files_names_round_id() {
    for (state, ticket) in [("published", json!(null)), ("draft", json!(7))] {
        let round = json!({"id":"round","project_id":"project","state":state,"task_id":ticket});
        let read = MockReply::Json("200 OK", json!({"data":round}));
        let request = call("media_intake_preview", media(json!([{"path":"a.wav"}])));
        assert_field(&send_one(request, |_| vec![read]).await.0, "round_id");
    }
}

#[tokio::test]
async fn an_incomplete_upload_record_names_command_id() {
    let script = |_: &str| {
        let recovery = json!({"resume_stage":"unstarted","resumable":true});
        let status =
            json!({"error":{"code":"OPERATION_INTERRUPTED"},"attachment_recovery":recovery});
        vec![mcp_reply(
            json!(1),
            json!({"isError":true,"structuredContent":status}),
        )]
    };
    let mut arguments = by_selector(TICKET);
    arguments["command_id"] = json!(Uuid::new_v4());
    let (data, _) = send_one(call("attachment_add", arguments), script).await;
    assert_field(&data, "command_id");
}

/// A write whose reply is lost twice stays unresolved. The channel keeps at most 32 of them.
#[tokio::test]
async fn a_new_command_beside_32_unresolved_ones_names_command_id() {
    let script = |_: &str| {
        let tool = json!({"name":"task_edit","inputSchema":{"type":"object","properties":{}}});
        let lost = || MockReply::Json("503 Service Unavailable", json!({}));
        let write = |_| [admit_reply(Uuid::new_v4()), lost(), lost()];
        let catalog = mcp_reply(json!("checklist-catalog"), json!({"tools":[tool]}));
        let writes = (0..32).flat_map(write);
        std::iter::once(catalog).chain(writes).collect()
    };
    let edit = |title| call("task_edit", json!({"project_id":"project","title":title}));
    let (replies, _) = send((0..33).map(edit).collect(), script).await;
    let (last, unresolved) = replies.split_last().unwrap();
    for data in unresolved {
        assert_eq!(data["error"]["code"], "COMMAND_OUTCOME_UNKNOWN", "{data}");
    }
    assert_field(last, "command_id");
}
