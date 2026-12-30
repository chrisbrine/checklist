mod attachments;
#[cfg(test)]
mod file_scopes_tests;
mod integration_meta;
mod mutate;
#[cfg(test)]
mod tests;
use super::output::receipt_locator;
use super::*;
use attachments::metadata_representation;
use checklist_api::base::mcp::{
    recovery::apply_applied_raw, wire_format::maybe_compact_tool_result as tool_res,
};
use checklist_api_registry_core::{
    addressed_error_body, decorate_addressed_receipt, inject_raw_reconciliation,
    metrics::{RefusalSurface, server_metrics},
    wait_duration, wire_receipt,
};
use checklist_domain::catalog_rules::normalize_read;
#[cfg(test)]
use integration_meta::apply_check_start_meta;
use mutate::small_error_hint;
use tracing::Instrument as _;

pub(super) struct ToolCall<'a> {
    pub(super) access: &'a str,
    pub(super) name: &'a str,
    pub(super) meta: &'a Value,
    pub(super) raw: &'a str,
    pub(super) inbox_budget: InboxBudget,
    pub(super) ext: &'a Extensions,
    pub(super) transport: Option<&'a ReceiptWaitDeadline>,
    pub(super) result_format: McpResultFormat,
}

impl McpService {
    pub(super) async fn call_tool(
        &self,
        call: ToolCall<'_>,
        args: Value,
        output: &mut ToolOutput,
    ) -> Value {
        let (name, read_only) = (call.name, is_read_only_call(call.name, &args));
        let safe_tool = find_tool(name).map_or("unknown", |tool| tool.name);
        let span = tracing::info_span!(
            target: "checklist_server::mcp",
            "mcp_tool_call",
            tool = safe_tool,
            read_only,
        );
        let (reply, args) = self
            .dispatch_tool(call, args, output)
            .instrument(span)
            .await;
        let reply = decorate_reply(name, read_only, &args, reply, output.applied_receipt);
        output.call = Some((name.to_owned(), args));
        reply
    }
    async fn dispatch_tool(
        &self,
        call: ToolCall<'_>,
        mut args: Value,
        output: &mut ToolOutput,
    ) -> (Value, Value) {
        let (access, name, fmt) = (call.access, call.name, call.result_format);
        if let Some(refusal) = reject_integration_credentials(name, &args, fmt) {
            return (refusal, args);
        }
        let Some(tool) = find_tool(name) else {
            return (err_code("TOOL_UNAVAILABLE", fmt), args);
        };
        match self.permitted_tool(access, tool).await {
            Ok(true) => (),
            Ok(false) => return (err_code("FORBIDDEN", fmt), args),
            Err(error) => return (tool_failure_for(error.into(), fmt), args),
        }
        if name != "review_context"
            && let Err(details) = check_tool_arguments(tool, &args)
        {
            return (
                tool_failure_for(ReadError::Rule("INVALID_INPUT", details), fmt),
                args,
            );
        }
        if name == "attachment_read" && metadata_representation(&args) {
            return self.read_attachment_uncached(access, name, args, fmt).await;
        }
        if tool.read_only {
            normalize_read(name, &mut args);
            return self.read_tool(tool, args, call, output).await;
        }
        mutate::mutate_tool(self, tool, args, call, output).await
    }
    async fn read_tool(
        &self,
        tool: &Tool,
        args: Value,
        call: ToolCall<'_>,
        output: &mut ToolOutput,
    ) -> (Value, Value) {
        let (access, fmt) = (call.access, call.result_format);
        if matches!(tool.name, "history_list" | "session_inbox") {
            let reply = match self
                .raw_read(call.ext, access, tool.name, &args, call.inbox_budget)
                .await
            {
                Ok((data, permit)) => set_raw_held(output, data, permit),
                Err(error) => tool_failure_for(error, fmt),
            };
            return (reply, args);
        }
        let result = match tool.name {
            "service_info" => {
                self.core
                    .service_info(Some(access), args["project_id"].as_str())
                    .await
            }
            "command_status" | "operation_get" | "operation_wait" => {
                let reply = self.receipt_tool(&call, &args, output).await;
                return (reply, args);
            }
            "attachment_missing_list" | "storage_missing_list" => {
                return self
                    .read_attachment_uncached(access, tool.name, args, fmt)
                    .await;
            }
            _ => self.dispatch.read_named(access, tool.name, &args).await,
        };
        let reply = match result {
            Ok(data) => tool_res(false, data, fmt),
            Err(error) => tool_failure_for(error, fmt),
        };
        (reply, args)
    }
    async fn read_attachment_uncached(
        &self,
        access: &str,
        name: &str,
        args: Value,
        fmt: McpResultFormat,
    ) -> (Value, Value) {
        let id = &self.core.config().identity;
        let run: futures_util::future::BoxFuture<'_, (Value, Value)> =
            Box::pin(self.read_attachment_tool(access, name, args, fmt));
        id.without_mcp_scope(run).await
    }
    async fn receipt_tool(&self, call: &ToolCall<'_>, args: &Value, out: &mut ToolOutput) -> Value {
        let fmt = call.result_format;
        let wait = match receipt_wait(call.name, args) {
            Ok(w) => w,
            Err(e) => return tool_failure_for(e.into(), fmt),
        };
        let _slot = match wait.as_ref().map(|_| self.core.wait_slots().try_acquire()) {
            Some(Ok(s)) => Some(s),
            Some(Err(_)) => return err_code("OPERATION_WAIT_BUSY", fmt),
            None => None,
        };
        let locator = match receipt_locator(call.name, args) {
            Ok(l) => l,
            Err(e) => return tool_failure_for(e.into(), fmt),
        };
        let proj = args["project_id"].as_str();
        let awaited = self
            .dispatch
            .await_addressed(call.access, locator, proj, wait, call.transport)
            .await;
        out.authority = awaited.authority;
        let addr = awaited.address.as_ref();
        match awaited.result {
            Ok((receipt, Some(raw), _, _)) => {
                out.receipt_id = Some(receipt.command_id);
                let text = apply_applied_raw(inject_raw_reconciliation(raw, addr, Some("agent")));
                set_raw(out, text, true)
            }
            Ok((receipt, None, finished, waiting)) => {
                out.receipt_id = Some(receipt.command_id.clone());
                let (status, mut value) = wire_receipt(receipt, false, finished, waiting);
                decorate_addressed_receipt(
                    &mut value,
                    addr,
                    Some("agent"),
                    awaited.attachment_recovery,
                );
                settled_reply(status, value, fmt, out)
            }
            Err(error) => tool_res(true, addressed_error_body(&error, addr, Some("agent")), fmt),
        }
    }
}

fn err_code(code: &str, fmt: McpResultFormat) -> Value {
    server_metrics().record_refusal(RefusalSurface::Mcp, code);
    tool_res(true, json!({"error":{"code":code,"details":{}}}), fmt)
}

pub(super) fn reject_integration_credentials(
    name: &str,
    args: &Value,
    fmt: McpResultFormat,
) -> Option<Value> {
    if !(name.starts_with("integration_") || name.starts_with("external_item_")) {
        return None;
    }
    checklist_api_integrations::sanitize::reject_raw_credentials_in_json(args)
        .err()
        .map(|err| tool_failure_for(err.into_read_error(), fmt))
}

fn set_raw_held(
    output: &mut ToolOutput,
    raw: String,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
) -> Value {
    output.raw_permit = permit;
    set_raw(output, raw, false)
}

fn set_raw(output: &mut ToolOutput, raw: String, applied: bool) -> Value {
    output.applied_receipt |= applied;
    output.raw = Some(RawPayload::Owned(raw));
    Value::Null
}

fn is_read_only_call(name: &str, args: &Value) -> bool {
    find_tool(name).is_some_and(|t| t.read_only)
        || (name == "attachment_read" && metadata_representation(args))
}

fn check_tool_arguments(tool: &Tool, args: &Value) -> Result<(), Value> {
    checklist_domain::catalog_rules::validate_arguments(&tool.schema, args)
}

pub(super) fn receipt_wait(name: &str, args: &Value) -> Result<Option<Duration>, Error> {
    if name != "operation_wait" {
        return Ok(None);
    }
    let s = args
        .get("timeout_seconds")
        .map_or(Some(45.0), Value::as_f64);
    s.and_then(|v| wait_duration(v).ok())
        .map(Some)
        .ok_or(Error::InvalidInput)
}
