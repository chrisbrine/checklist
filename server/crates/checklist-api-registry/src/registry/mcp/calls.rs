mod attachments;
#[cfg(test)]
mod file_scopes_tests;
use super::output::{command_input, receipt_locator};
use super::*;
use attachments::{metadata_representation, object_mutation};
use checklist_api::base::mcp::{
    reconciliation::{is_lock_contention, lock_contention_details},
    recovery::apply_applied_raw,
    wire_format::maybe_compact_tool_result as tool_res,
};
use checklist_domain::catalog_rules::normalize_read;
use commands::{
    addressed_error_body, decorate_addressed_receipt, inject_raw_reconciliation, wire_receipt,
};

pub(super) struct ToolCall<'a> {
    pub(super) access: &'a str,
    pub(super) name: &'a str,
    pub(super) params: &'a Value,
    pub(super) raw: &'a str,
    pub(super) inbox_budget: InboxBudget,
    pub(super) transport: Option<&'a ReceiptWaitDeadline>,
    pub(super) result_format: McpResultFormat,
}

impl Registry {
    pub(super) async fn call_tool(&self, call: ToolCall<'_>, output: &mut ToolOutput) -> Value {
        let args = call.params.get("arguments").cloned().unwrap_or(json!({}));
        let (name, read_only) = (call.name, is_read_only_call(call.name, &args));
        let reply = self.dispatch_tool(call, args.clone(), output).await;
        let reply = decorate_reply(name, read_only, &args, reply, output.applied_receipt);
        output.call = Some((name.to_owned(), args));
        reply
    }
    async fn dispatch_tool(
        &self,
        call: ToolCall<'_>,
        mut args: Value,
        output: &mut ToolOutput,
    ) -> Value {
        let (access, name, fmt) = (call.access, call.name, call.result_format);
        let Some(tool) = find_tool(name) else {
            return err_code("TOOL_UNAVAILABLE", fmt);
        };
        match self.permitted_tool(access, tool).await {
            Ok(true) => (),
            Ok(false) => return err_code("FORBIDDEN", fmt),
            Err(error) => return tool_failure_for(error.into(), fmt),
        }
        if name != "review_context"
            && let Err(details) = check_tool_arguments(tool, &args)
        {
            return tool_failure_for(ReadError::Rule("INVALID_INPUT", details), fmt);
        }
        if name == "attachment_read" && metadata_representation(&args) {
            return self.read_attachment_uncached(access, name, args).await;
        }
        if tool.read_only {
            normalize_read(name, &mut args);
            return self.read_tool(tool, args, call, output).await;
        }
        self.mutate_tool(tool, args, call, output).await
    }
    async fn read_tool(
        &self,
        tool: &Tool,
        args: Value,
        call: ToolCall<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        let (access, fmt) = (call.access, call.result_format);
        if matches!(tool.name, "history_list" | "session_inbox") {
            let res = self
                .raw_read(access, tool.name, &args, call.inbox_budget)
                .await;
            return match res {
                Ok(data) => set_raw(output, data, false),
                Err(error) => tool_failure_for(error, fmt),
            };
        }
        let result = match tool.name {
            "service_info" => {
                self.service_info(Some(access), args["project_id"].as_str())
                    .await
            }
            "command_status" | "operation_get" | "operation_wait" => {
                return self.receipt_tool(&call, &args, output).await;
            }
            "attachment_missing_list" | "storage_missing_list" => {
                return self.read_attachment_uncached(access, tool.name, args).await;
            }
            _ => self.read_named(access, tool.name, &args).await,
        };
        match result {
            Ok(data) => tool_res(false, data, fmt),
            Err(error) => tool_failure_for(error, fmt),
        }
    }
    async fn read_attachment_uncached(&self, access: &str, name: &str, args: Value) -> Value {
        let id = &self.0.config.identity;
        id.without_mcp_scope(self.read_attachment_tool(access, name, args))
            .await
    }
    async fn receipt_tool(
        &self,
        call: &ToolCall<'_>,
        args: &Value,
        output: &mut ToolOutput,
    ) -> Value {
        let fmt = call.result_format;
        let wait = match receipt_wait(call.name, args) {
            Ok(wait) => wait,
            Err(error) => return tool_failure_for(error.into(), fmt),
        };
        let _slot = match wait.as_ref().map(|_| self.0.wait_slots.try_acquire()) {
            Some(Ok(slot)) => Some(slot),
            Some(Err(_)) => return err_code("OPERATION_WAIT_BUSY", fmt),
            None => None,
        };
        let locator = match receipt_locator(call.name, args) {
            Ok(locator) => locator,
            Err(error) => return tool_failure_for(error.into(), fmt),
        };
        let proj = args["project_id"].as_str();
        let awaited = self
            .await_addressed(call.access, locator, proj, wait, call.transport)
            .await;
        output.authority = awaited.authority;
        let addr = awaited.address.as_ref();
        match awaited.result {
            Ok((receipt, Some(raw), _, _)) => {
                output.receipt_id = Some(receipt.command_id);
                set_raw(
                    output,
                    apply_applied_raw(inject_raw_reconciliation(raw, addr, Some("agent"))),
                    true,
                )
            }
            Ok((receipt, None, finished, waiting)) => {
                output.receipt_id = Some(receipt.command_id.clone());
                let (status, mut value) = wire_receipt(receipt, false, finished, waiting);
                decorate_addressed_receipt(
                    &mut value,
                    addr,
                    Some("agent"),
                    awaited.attachment_recovery,
                );
                settled_reply(status, value, fmt, output)
            }
            Err(error) => tool_res(true, addressed_error_body(&error, addr, Some("agent")), fmt),
        }
    }
    async fn mutate_tool(
        &self,
        tool: &Tool,
        args: Value,
        call: ToolCall<'_>,
        output: &mut ToolOutput,
    ) -> Value {
        let (access, fmt) = (call.access, call.result_format);
        let input = match command_input(tool, args, &call) {
            Ok(input) => input,
            Err(error) => return tool_failure_for(error.into(), fmt),
        };
        let admission = call.params["_meta"]["checklist/command-admission"].as_str();
        let mutation = Mutation {
            command_id: &input.id,
            admission,
            signature: None,
        };
        if object_mutation(tool.name) {
            let m = &call.params["_meta"];
            let modes = (
                m["checklist/bounded-attachment-read"] == true,
                m["checklist/stream-attachment-read"] == true,
            );
            let run = self.attachment_tool(
                access,
                tool.name,
                (&input.project, input.args, modes),
                mutation,
                output,
            );
            return self.0.config.identity.without_mcp_scope(run).await;
        }
        let receipt = match self
            .dispatch_command(access, tool.name, &input, mutation)
            .await
        {
            Ok(receipt) => receipt,
            Err(error) => return mutate_error(&input.id, error, fmt),
        };
        output.receipt_id = Some(receipt.command_id.clone());
        if tool.name == "message_send" {
            match self
                .message_wire(access, input.project.as_deref(), &receipt)
                .await
            {
                Ok(Some(raw)) => return set_raw(output, apply_applied_raw(raw), true),
                Ok(None) => (),
                Err(error) => return tool_failure_for(error.into(), fmt),
            }
        }
        let (status, value) = wire_receipt(receipt, true, None, None);
        settled_reply(status, value, fmt, output)
    }
}

fn err_code(code: &str, fmt: McpResultFormat) -> Value {
    tool_res(true, json!({"error":{"code":code,"details":{}}}), fmt)
}

fn set_raw(output: &mut ToolOutput, raw: String, applied: bool) -> Value {
    output.applied_receipt |= applied;
    output.raw = Some(raw);
    Value::Null
}

fn mutate_error(id: &str, error: ReadError, fmt: McpResultFormat) -> Value {
    if let Some(wire) = commands::command_refusal_wire(id, &error) {
        return tool_res(true, wire, fmt);
    }
    if let ReadError::Auth(AuthError::Store(e)) = &error
        && e.code() == "STORE_UNAVAILABLE"
    {
        let details = is_lock_contention(e.sqlstate())
            .then(lock_contention_details)
            .unwrap_or_else(|| json!({}));
        return tool_res(
            true,
            json!({"command_id":id,"command_outcome":"unknown","error":{"code":"STORE_UNAVAILABLE","details":details}}),
            fmt,
        );
    }
    tool_failure_for(error, fmt)
}

fn is_read_only_call(name: &str, args: &Value) -> bool {
    find_tool(name).is_some_and(|tool| tool.read_only)
        || (name == "attachment_read" && metadata_representation(args))
}

fn check_tool_arguments(tool: &Tool, args: &Value) -> Result<(), Value> {
    checklist_domain::catalog_rules::validate_arguments(&tool.schema, args)
}

#[cfg(test)]
#[test]
fn metadata_attachment_read_is_read_only_and_never_stamped_applied() {
    let dec = |a: &Value, r| {
        let ro = is_read_only_call("attachment_read", a);
        decorate_reply("attachment_read", ro, a, r, false)["structuredContent"].take()
    };
    let meta = json!({"project_id": "p", "representation": "metadata"});
    for a in [json!({"project_id": "p"}), meta] {
        assert!(is_read_only_call("attachment_read", &a));
        assert!(
            dec(&a, tool_result(false, json!({})))
                .get("write_outcome")
                .is_none()
        );
        let nf = tool_failure(ReadError::Rule("NOT_FOUND", json!({"field": "id"})));
        assert_eq!(dec(&a, nf)["write_outcome"], "rejected_before_execution");
    }
    let orig = json!({"project_id": "p", "representation": "original"});
    let ok = tool_result(false, json!({"command_outcome": "succeeded"}));
    assert!(!is_read_only_call("attachment_read", &orig));
    assert_eq!(dec(&orig, ok)["write_outcome"], "applied");
}

#[cfg(test)]
#[test]
fn every_scoped_tool_rejects_present_invalid_projects() {
    let bad = json!([null, 7, true, {}, [], "", "a\n", "p".repeat(513)]);
    for tool in tools()
        .iter()
        .filter(|t| t.schema["properties"].get("project_id").is_some())
    {
        assert!(check_tool_arguments(tool, &json!({"project_id":"old-project-id"})).is_ok());
        assert!(check_tool_arguments(tool, &json!({})).is_ok());
        for project in bad.as_array().unwrap() {
            let err = check_tool_arguments(tool, &json!({"project_id":project})).unwrap_err();
            assert_eq!(err["field"], "project_id", "{}", tool.name);
        }
    }
}

pub(super) fn receipt_wait(name: &str, args: &Value) -> Result<Option<Duration>, Error> {
    if name != "operation_wait" {
        return Ok(None);
    }
    let seconds = args
        .get("timeout_seconds")
        .map_or(Some(45.0), Value::as_f64);
    seconds
        .and_then(|s| commands::wait_duration(s).ok())
        .map(Some)
        .ok_or(Error::InvalidInput)
}
