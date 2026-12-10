use super::*;
use checklist_domain::{authority::FILE_SCOPE_LIMIT, json_input::mcp::MAX_MCP_REQUEST_BYTES};

pub(crate) async fn signed_scope_mcp_request_budget() {
    let case = Case::build(|n| format!("scope-limit-{n}"), "codex_container").await;
    case.fixture.store.prepare_event_window().await.unwrap();
    case.ticket(PROJECT, "bounded", false, false).await;
    let access = &case.agents[0].session.access_token;
    let body = near_limit_claim(&case, access).await;
    assert!(
        (MAX_MCP_REQUEST_BYTES * 9 / 10..MAX_MCP_REQUEST_BYTES).contains(&body.len()),
        "serialized signed request is {} bytes",
        body.len(),
    );
    let (endpoint, server) = serve_mcp(&case.fixture).await;
    let mut oversized = body.clone();
    oversized.extend(std::iter::repeat_n(
        ' ',
        MAX_MCP_REQUEST_BYTES + 1 - body.len(),
    ));
    let response = mcp_request(&endpoint, access, "work_claim", oversized)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    let response = mcp_request(&endpoint, access, "work_claim", body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let reply: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let result = &reply["result"]["structuredContent"];
    assert_eq!(
        result["command_outcome"], "succeeded",
        "{:?}",
        result["error"]
    );
    assert_eq!(
        result["data"]["file_scopes"].as_array().unwrap().len(),
        FILE_SCOPE_LIMIT
    );
    server.abort();
    let _ = server.await;
}

async fn near_limit_claim(case: &Case, access: &str) -> String {
    let (admission, binding, _) = case
        .fixture
        .service
        .mint_for_file_scopes(access, None)
        .await
        .unwrap();
    let resolved = format!("{}/", "\\".repeat(250)).repeat(16);
    let declared = format!("{}/", "d".repeat(227)).repeat(16);
    let mut args = claim_args("bounded");
    args["file_scopes"] = json!(
        (0..FILE_SCOPE_LIMIT)
            .map(|n| json!({
                "path":format!("{declared}file-{n}"),"access":"write",
            }))
            .collect::<Vec<_>>()
    );
    let files: Vec<_> = (0..FILE_SCOPE_LIMIT)
        .map(|n| format!("{resolved}file-{n}"))
        .collect();
    let refs: Vec<_> = files.iter().map(String::as_str).collect();
    let command = admission.command_id.as_uuid();
    let proof = signed(
        case,
        "work_claim",
        &args,
        (command, admission.proof(), binding),
        &refs,
    );
    mcp_wire(
        "work_claim",
        &mcp_args(args, &command.to_string()),
        json!({
            FILE_SCOPE_PROOF_META:proof,"checklist/command-admission":admission.proof(),
        }),
    )
}
