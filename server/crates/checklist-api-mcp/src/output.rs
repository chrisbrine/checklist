use super::*;
use checklist_api::base::BoundedRawOutput;
use checklist_api::base::framing::FrameBudget;
use checklist_api::base::mcp::reconciliation::{is_lock_contention, lock_contention_details};
use checklist_api::base::mcp::recovery::{CallHint, decorate_with, format_tool_error};
pub(super) use checklist_api::base::mcp::tool_result;
use checklist_api::base::mcp::wire_format::{
    self as wf, WireEncodeError, maybe_compact_tool_result as tool_res,
};
use checklist_api::base::receipt::{self, ReceiptFault, ReceiptKind, explained_receipt};
use checklist_api_registry_core::{
    bulk_wire, held_response, is_bulk_receipt,
    metrics::{RefusalSurface, server_metrics},
};
use checklist_domain::{authority, catalog_rules, error_recovery};

impl McpService {
    pub(super) fn render_result(
        &self,
        ext: &Extensions,
        id: &Value,
        wire_fmt: (bool, McpResultFormat),
        mut result: Value,
        mut output: ToolOutput,
    ) -> Response {
        let (auth, raw, _raw_permit) = (
            output.authority.take(),
            output.raw.take(),
            output.raw_permit.take(),
        );
        let (is_tool, budget) = (output.call.is_some(), ext.get::<FrameBudget>());
        let encoded = wf::encode_mcp_output_budgeted(
            id,
            wire_fmt,
            is_tool,
            &mut result,
            raw.as_ref().map(RawPayload::as_str),
            (BOUNDED_RAW_BYTES, budget),
        );
        drop(_raw_permit);
        let mut res = match encoded {
            Ok(charged) => match charged.permit {
                Some(permit) => self.core.raw_held(charged.text, permit),
                None => self.core.raw(ext, charged.text),
            },
            Err(WireEncodeError::TooLarge) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Err(WireEncodeError::Busy) => StatusCode::TOO_MANY_REQUESTS.into_response(),
        };
        let status = res.status();
        let refusal = (!status.is_success())
            .then(|| projection_refusal(&result, output.receipt_id.as_deref(), status))
            .flatten()
            .or_else(|| {
                (is_tool && status == StatusCode::PAYLOAD_TOO_LARGE)
                    .then(|| tool_failure(ReadError::Rule("RESULT_TOO_LARGE", json!({}))))
            });
        if let Some(refusal) = refusal {
            res = refusal_response(
                id,
                wire_fmt,
                decorate_projection(&result, &output, refusal),
                budget,
            );
        }
        wf::apply_wire_headers(&mut res, wire_fmt.0, wire_fmt.1);
        if let Some(authority) = auth {
            protect_response(&mut res, authority);
        }
        res
    }
}

fn refusal_response(
    id: &Value,
    wire: (bool, McpResultFormat),
    dec: Value,
    budget: Option<&FrameBudget>,
) -> Response {
    let charged = wf::encode_bounded_refusal_budgeted(id, wire, dec, budget);
    if let Some(permit) = charged.permit {
        return held_response(charged.text.into_bytes(), permit, "application/json");
    }
    let mut fallback = ([(header::CONTENT_TYPE, "application/json")], charged.text).into_response();
    fallback.extensions_mut().insert(BoundedRawOutput);
    no_store(&mut fallback);
    fallback
}

pub(super) fn protect_response(response: &mut Response, authority: StreamAuthority) {
    let extensions = response.extensions_mut();
    let authority = match extensions.remove::<StreamAuthority>() {
        Some(other) => combined_authority(authority, other),
        None => authority,
    };
    extensions.insert(authority);
}
pub(super) fn combined_authority(
    first: StreamAuthority,
    second: StreamAuthority,
) -> StreamAuthority {
    StreamAuthority::new(move || {
        let (first, second) = (first.clone(), second.clone());
        async move { first.check().await && second.check().await }
    })
}

pub(super) fn projection_refusal(
    result: &Value,
    receipt_id: Option<&str>,
    status: StatusCode,
) -> Option<Value> {
    let structured = &result["structuredContent"];
    let code = (result["isError"] == true)
        .then(|| structured["error"]["code"].as_str())
        .flatten();
    if code == Some("COMMAND_RESULT_EXPIRED") {
        return Some(tool_failure(Error::ResultExpired.into()));
    }
    let receipt_id = receipt_id.or_else(|| {
        (code == Some("RECEIPT_UNAVAILABLE"))
            .then(|| structured["command_id"].as_str())
            .flatten()
    });
    if let Some(id) = receipt_id {
        let fault = ReceiptFault::from_status(status);
        let body = explained_receipt(id, fault, ReceiptKind::of_receipt(structured));
        return Some(tool_result(true, body));
    }
    (code == Some("RESULT_TOO_LARGE"))
        .then(|| tool_failure(ReadError::Rule("RESULT_TOO_LARGE", json!({}))))
}

pub(super) fn settled_reply(
    status: StatusCode,
    mut value: Value,
    format: McpResultFormat,
    output: &mut ToolOutput,
) -> Value {
    if is_bulk_receipt(&value) {
        if value["command_outcome"] == "succeeded" {
            output.applied_receipt = true;
            value["write_outcome"] = json!("applied");
        }
        output.raw = Some(RawPayload::Owned(bulk_wire(value, BOUNDED_RAW_BYTES / 4)));
        return Value::Null;
    }
    if !receipt::bound_receipt(&mut value) {
        output.applied_receipt = value["command_outcome"] == "succeeded";
        let id = value["command_id"].as_str().unwrap_or_default();
        let err = explained_receipt(id, ReceiptFault::TooLarge, ReceiptKind::of_receipt(&value));
        return tool_res(true, err, format);
    }
    if !status.is_success()
        && let Some(code) = value["error"]["code"].as_str()
    {
        server_metrics().record_refusal(RefusalSurface::Mcp, code);
    }
    tool_res(!status.is_success(), value, format)
}

pub(super) fn tool_failure(error: ReadError) -> Value {
    tool_failure_for(error, McpResultFormat::LegacyDual)
}

pub(super) fn tool_failure_for(error: ReadError, format: McpResultFormat) -> Value {
    let (code, details) = match error {
        ReadError::Auth(AuthError::Store(Error::ReceiptUnavailable { command_id, cause })) => {
            server_metrics().record_refusal(RefusalSurface::Mcp, "RECEIPT_UNAVAILABLE");
            let fault = ReceiptFault::from_cause(cause.code(), cause.sqlstate());
            let body = explained_receipt(&command_id, fault, ReceiptKind::Command);
            return tool_res(true, body, format);
        }
        ReadError::Auth(AuthError::Store(e)) if is_lock_contention(e.sqlstate()) => {
            (e.code(), lock_contention_details())
        }
        ReadError::Auth(error) => (error.code(), json!({})),
        ReadError::Rule(code, details) => (code, details),
    };
    server_metrics().record_refusal(RefusalSurface::Mcp, code);
    let body = json!({"error": format_tool_error(code, details)});
    tool_res(true, body, format)
}

pub(super) fn decorate_reply(
    tool: &str,
    read_only: bool,
    args: &Value,
    mut result: Value,
    applied: bool,
) -> Value {
    let hint = CallHint {
        tool,
        read_only,
        args,
    };
    decorate_with(&mut result, &hint, applied, |code, out, det, err, id| {
        let w = error_recovery::write_outcome(code, out, det, err);
        let c = code.unwrap_or("OPERATION_ACCEPTED");
        let (retry, pol) = error_recovery::intent_policy(c, w, det, id);
        (json!(w), retry, json!(pol))
    });
    result
}

fn decorate_projection(original: &Value, output: &ToolOutput, refusal: Value) -> Value {
    let (t, a) = output
        .call
        .as_ref()
        .map_or(("", &Value::Null), |(t, a)| (t.as_str(), a));
    let perm = refusal["structuredContent"]["error"]["details"]["retryable"] == false;
    let ok = output.applied_receipt
        || (original["isError"] == false
            && original["structuredContent"]["command_outcome"] == "succeeded");
    decorate_reply(t, false, a, refusal, perm && ok)
}

pub(super) fn receipt_locator(name: &str, args: &Value) -> Result<ReceiptLocator, Error> {
    if name == "command_status" {
        let id = args["command_id"].as_str().ok_or(Error::InvalidInput)?;
        return id.parse().map(ReceiptLocator::Command);
    }
    let id = args["operation_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok());
    id.map(ReceiptLocator::Operation).ok_or(Error::InvalidInput)
}

pub(super) fn command_input(tool: &Tool, args: Value, call: &ToolCall<'_>) -> Result<Input, Error> {
    let meta = call.meta;
    let tid = meta
        .get("checklist/command-id")
        .map(|id| id.as_str().ok_or(Error::InvalidInput)?.parse::<CommandId>())
        .transpose()?;
    let ignore = catalog_rules::ignored_revision(tool.name, tool.read_only);
    let mut input = Input::from_mcp_value(tool.name, args, call.raw, tid, ignore)?;
    input.file_scope_proof = meta.get(authority::FILE_SCOPE_PROOF_META).cloned();
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_reply_keeps_the_source_encoding_in_both_copies() {
        let src = r#"{"deliveries":[{"message":{"content":{"amount":1.2300e+03}}}]}"#;
        let (fmt, mut null) = ((false, McpResultFormat::LegacyDual), Value::Null);
        let budget = FrameBudget::default();
        let charged = wf::encode_mcp_output_budgeted(
            &json!(1),
            fmt,
            true,
            &mut null,
            Some(src),
            (4096, Some(&budget)),
        )
        .unwrap();
        let permit = charged.permit.expect("budgeted wire holds permit");
        assert!(permit.num_permits() >= charged.text.capacity());
        let env: BTreeMap<String, &RawValue> = serde_json::from_str(&charged.text).unwrap();
        let wire: BTreeMap<String, &RawValue> = serde_json::from_str(env["result"].get()).unwrap();
        assert_eq!(wire["structuredContent"].get(), src);
        let content: Value = serde_json::from_str(wire["content"].get()).unwrap();
        assert_eq!(content, json!([{"type":"text","text":src}]));
    }

    async fn check_composed_egress(outer: bool, inner: bool) {
        let mut res = Response::new(Body::from("bounded response"));
        protect_response(
            &mut res,
            StreamAuthority::new(move || std::future::ready(inner)),
        );
        protect_response(
            &mut res,
            StreamAuthority::new(move || std::future::ready(outer)),
        );
        let proof = res.extensions().get::<StreamAuthority>().unwrap();
        assert_eq!(proof.check().await, outer && inner);
    }

    #[tokio::test]
    async fn composed_egress_checks_every_captured_authority() {
        check_composed_egress(true, true).await;
        check_composed_egress(true, false).await;
        check_composed_egress(false, true).await;
    }

    #[test]
    fn raw_committed_receipt_hitting_413_is_classified_as_applied_do_not_retry() {
        let (cmd, fmt) = (Uuid::new_v4().to_string(), McpResultFormat::LegacyDual);
        let bulk = json!({"kind": "task_bulk_edit", "rows": []});
        let mut out = ToolOutput::default();
        let ok = json!({"command_id": cmd, "command_outcome": "succeeded", "data": bulk});
        let reply = settled_reply(StatusCode::OK, ok, fmt, &mut out);
        assert!(reply.is_null() && out.raw.is_some() && out.applied_receipt);
        out.call = Some(("task_bulk_edit".to_owned(), json!({"project_id": "proj-1"})));
        let dec = |st| {
            let r = projection_refusal(&reply, Some(&cmd), st).unwrap();
            decorate_projection(&reply, &out, r)["structuredContent"].take()
        };
        let d = dec(StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(d["error"]["code"], "RECEIPT_UNAVAILABLE");
        assert_eq!(d["write_outcome"], "applied");
        assert_eq!(d["recovery"]["write_outcome"], "applied");
        assert_eq!(d["recovery"]["retry"]["retryable"], false);
        assert_eq!(d["recovery"]["retry"]["intent_policy"], "do_not_retry");
        let tr = dec(StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(tr["write_outcome"], "unknown");
        assert_eq!(
            tr["recovery"]["retry"]["intent_policy"],
            "reconcile_original_intent"
        );
        let mut failed_out = ToolOutput::default();
        let rej = json!({"command_id": cmd, "command_outcome": "rejected", "data": bulk});
        let _ = settled_reply(StatusCode::CONFLICT, rej, fmt, &mut failed_out);
        assert!(!failed_out.applied_receipt);
    }

    #[test]
    fn pending_notes_and_direct_rpc_encoding_preserve_wire_contract() {
        use checklist_api::base::limits::{MIB, encode_mcp_rpc};
        use checklist_store_communication_service::communication::attach_pending_notes;
        let mut reply = tool_result(false, json!({"task": {"id": "t-1"}}));
        let notes = json!({"schema_version": 1, "status": "pending_pickup", "items": [], "has_more": false, "skipped_malformed": 0, "count_system": 1});
        attach_pending_notes(&mut reply, notes.clone());
        for sse in [false, true] {
            let enc = encode_mcp_rpc(&json!(9), &reply, sse);
            let mut null = Value::Null;
            let reply_text = reply.to_string();
            let budgeted = wf::encode_mcp_output_budgeted(
                &json!(9),
                (sse, McpResultFormat::LegacyDual),
                false,
                &mut null,
                Some(&reply_text),
                (16 * MIB, None),
            )
            .unwrap();
            assert_eq!(enc, budgeted.text);
            let body = enc
                .strip_prefix("event: message\ndata: ")
                .and_then(|r| r.strip_suffix("\n\n"))
                .unwrap_or(&enc);
            let wire: Value = serde_json::from_str(body).unwrap();
            let sc = &wire["result"]["structuredContent"];
            assert_eq!(sc["_checklist"]["pending_notes"], notes);
            assert_eq!(wire["result"]["content"].as_array().unwrap().len(), 2);
        }
    }
}
