use super::{
    super::{McpService, ToolOutput, output::command_input, settled_reply, tool_failure_for},
    ToolCall,
    attachments::object_mutation,
    integration_meta, set_raw,
};
use axum::http::StatusCode;
use checklist_api::base::mcp::{
    reconciliation::{is_lock_contention, lock_contention_details},
    recovery::apply_applied_raw,
    wire_format::{McpResultFormat, maybe_compact_tool_result as tool_res},
};
use checklist_api_catalog::Tool;
use checklist_api_registry_core::{Input, command_refusal_wire, wire_receipt};
use checklist_store_core::AuthError;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::Mutation;
use serde_json::{Value, json};

pub(super) async fn mutate_tool(
    mcp: &McpService,
    tool: &Tool,
    args: Value,
    call: ToolCall<'_>,
    output: &mut ToolOutput,
) -> (Value, Value) {
    let fmt = call.result_format;
    let orig_rev = args.get("expected_revision").cloned();
    let err_hint = small_error_hint(&args);
    let input = match command_input(tool, args, &call) {
        Ok(input) => input,
        Err(error) => return (tool_failure_for(error.into(), fmt), err_hint),
    };
    if object_mutation(tool.name) {
        return run_attachment_mutation(mcp, tool.name, input, orig_rev, call, output).await;
    }
    let mutation = Mutation {
        command_id: &input.id,
        admission: call.meta["checklist/command-admission"].as_str(),
        signature: None,
    };
    let reply = run_command_mutation(mcp, tool.name, &input, call, mutation, output).await;
    (reply, restore_input_args(input, orig_rev))
}

async fn run_attachment_mutation(
    mcp: &McpService,
    name: &str,
    input: Input,
    orig_rev: Option<Value>,
    call: ToolCall<'_>,
    output: &mut ToolOutput,
) -> (Value, Value) {
    let modes = (
        call.meta["checklist/bounded-attachment-read"] == true,
        call.meta["checklist/stream-attachment-read"] == true,
    );
    let project = input.project;
    let id = input.id;
    let mutation = Mutation {
        command_id: &id,
        admission: call.meta["checklist/command-admission"].as_str(),
        signature: None,
    };
    let run: futures_util::future::BoxFuture<'_, (Value, Value)> = Box::pin(mcp.attachment_tool(
        (call.access, name, call.result_format),
        (&project, input.args, modes),
        mutation,
        output,
    ));
    let (reply, mut args) = mcp.core.config().identity.without_mcp_scope(run).await;
    restore_fields(&mut args, project, id, orig_rev);
    (reply, args)
}

async fn run_command_mutation(
    mcp: &McpService,
    name: &str,
    input: &Input,
    call: ToolCall<'_>,
    mutation: Mutation<'_>,
    output: &mut ToolOutput,
) -> Value {
    let (access, fmt) = (call.access, call.result_format);
    let (receipt, ephemeral_webhook) =
        match integration_meta::dispatch_mutation(mcp, access, name, input, mutation).await {
            Ok(pair) => pair,
            Err(error) => return mutate_error(&input.id, error, fmt),
        };
    output.receipt_id = Some(receipt.command_id.clone());
    if name == "message_send" {
        let msg = mcp
            .dispatch
            .message_wire(access, input.project.as_deref(), &receipt)
            .await;
        match msg {
            Ok(Some(raw)) => return set_raw(output, apply_applied_raw(raw), true),
            Ok(None) => (),
            Err(error) => return tool_failure_for(error.into(), fmt),
        }
    }
    let (status, mut value) = wire_receipt(receipt, true, None, None);
    integration_meta::attach_webhook_secret(&mut value, status, ephemeral_webhook);
    if name == "integration_check_start" && status == StatusCode::ACCEPTED {
        integration_meta::attach_check_start_meta(mcp, &mut value, input).await;
    }
    settled_reply(status, value, fmt, output)
}

pub(super) fn small_error_hint(args: &Value) -> Value {
    let Some(obj) = args.as_object() else {
        return Value::Null;
    };
    let mut hint = serde_json::Map::new();
    for key in [
        "project_id",
        "task_id",
        "key",
        "command_id",
        "operation_id",
        "attempt_id",
        "triage_id",
        "epic_id",
        "group_id",
        "kind",
        "attachment_id",
        "review_request_id",
        "target_manifest_id",
        "manifest_id",
        "gate",
        "round_id",
        "item_id",
        "batch_id",
    ] {
        if let Some(val) = obj.get(key)
            && (val.is_string() || val.is_number() || val.is_boolean())
        {
            hint.insert(key.to_owned(), val.clone());
        }
    }
    Value::Object(hint)
}

fn restore_input_args(mut input: Input, orig_rev: Option<Value>) -> Value {
    restore_fields(&mut input.args, input.project, input.id, orig_rev);
    input.args
}

fn restore_fields(args: &mut Value, project: Option<String>, id: String, orig_rev: Option<Value>) {
    let Some(map) = args.as_object_mut() else {
        return;
    };
    if let Some(project) = project {
        map.entry("project_id").or_insert(Value::String(project));
    }
    map.entry("command_id").or_insert(Value::String(id));
    if let Some(rev) = orig_rev {
        map.entry("expected_revision").or_insert(rev);
    }
}

fn mutate_error(id: &str, error: ReadError, fmt: McpResultFormat) -> Value {
    if let Some(wire) = command_refusal_wire(id, &error) {
        return tool_res(true, wire, fmt);
    }
    if let ReadError::Auth(AuthError::Store(e)) = &error
        && e.code() == "STORE_UNAVAILABLE"
    {
        let d = is_lock_contention(e.sqlstate())
            .then(lock_contention_details)
            .unwrap_or_else(|| json!({}));
        let b = json!({"command_id":id,"command_outcome":"unknown","error":{"code":"STORE_UNAVAILABLE","details":d}});
        return tool_res(true, b, fmt);
    }
    tool_failure_for(error, fmt)
}
