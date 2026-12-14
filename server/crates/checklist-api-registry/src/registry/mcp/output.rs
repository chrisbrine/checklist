use super::*;
use checklist_api::base::mcp::recovery::{CallHint, decorate_with, format_tool_error};
pub(super) use checklist_api::base::mcp::{raw_tool_result, rpc_result, tool_result};
use checklist_api::base::receipt::{self, ReceiptFault, ReceiptKind, explained_receipt};
use checklist_domain::authority::FILE_SCOPE_PROOF_META;
use checklist_domain::catalog_rules::ignored_revision;
use checklist_domain::error_recovery::{intent_policy, write_outcome};

impl Registry {
    pub(super) fn render_result(
        &self,
        ext: &Extensions,
        id: &Value,
        sse: bool,
        result: Value,
        output: ToolOutput,
    ) -> Response {
        let authority = output.authority;
        let mut response = match output.raw {
            Some(raw) => self.raw(ext, rpc_result(id, &raw, sse)),
            None => self.raw(ext, rpc_result(id, &result.to_string(), sse)),
        };
        if !response.status().is_success() {
            let status = response.status();
            let raw_refusal = projection_refusal(&result, output.receipt_id.as_deref(), status);
            if let Some(r) = raw_refusal {
                let refusal =
                    decorate_projection(&result, output.call.as_ref(), output.applied_receipt, r);
                // The bounded refusal must still be delivered when the normal
                // output pool is exhausted. Only the caller's RPC ID is echoed.
                response = Response::new(Body::from(rpc_result(id, &refusal.to_string(), sse)));
                response
                    .extensions_mut()
                    .insert(super::super::BoundedRawOutput);
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                no_store(&mut response);
            }
        }
        if sse && response.status().is_success() {
            sse_headers(&mut response);
        }
        if let Some(authority) = authority {
            protect_response(&mut response, authority);
        }
        response
    }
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
        let kind = ReceiptKind::of_receipt(structured);
        return Some(tool_result(true, explained_receipt(id, fault, kind)));
    }
    (code == Some("RESULT_TOO_LARGE"))
        .then(|| tool_failure(ReadError::Rule("RESULT_TOO_LARGE", json!({}))))
}

/// Project a receipt reply: bulk rows go raw and batch members are bounded.
pub(super) fn settled_reply(
    status: StatusCode,
    mut value: Value,
    output: &mut ToolOutput,
) -> Value {
    if commands::is_bulk_receipt(&value) {
        if value["command_outcome"] == "succeeded" {
            output.applied_receipt = true;
            value["write_outcome"] = json!("applied");
        }
        let raw = commands::bulk_wire(value, super::super::BOUNDED_RAW_BYTES / 4);
        output.raw = Some(raw_tool_result(&raw));
        return Value::Null;
    }
    if !receipt::bound_receipt(&mut value) {
        output.applied_receipt = value["command_outcome"] == "succeeded";
        let id = value["command_id"].as_str().unwrap_or_default();
        let kind = ReceiptKind::of_receipt(&value);
        return tool_result(true, explained_receipt(id, ReceiptFault::TooLarge, kind));
    }
    tool_result(!status.is_success(), value)
}

pub(super) fn tool_failure(error: ReadError) -> Value {
    let (code, details) = match error {
        ReadError::Auth(AuthError::Store(Error::ReceiptUnavailable { command_id, cause })) => {
            let fault = ReceiptFault::from_cause(cause.code(), cause.sqlstate());
            let refusal = explained_receipt(&command_id, fault, ReceiptKind::Command);
            return tool_result(true, refusal);
        }
        ReadError::Auth(error) => (error.code(), json!({})),
        ReadError::Rule(code, details) => (code, details),
    };
    tool_result(true, json!({"error": format_tool_error(code, details)}))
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
        let w = write_outcome(code, out, det, err);
        let (retry, policy) = intent_policy(code.unwrap_or("OPERATION_ACCEPTED"), w, det, id);
        (json!(w), retry, json!(policy))
    });
    result
}

fn decorate_projection(
    original: &Value,
    call: Option<&(String, Value)>,
    applied_receipt: bool,
    refusal: Value,
) -> Value {
    let (tool, args) = call.map_or(("", &Value::Null), |(t, a)| (t.as_str(), a));
    let permanent = refusal["structuredContent"]["error"]["details"]["retryable"] == false;
    let succeeded = applied_receipt
        || (original["isError"] == false
            && original["structuredContent"]["command_outcome"] == "succeeded");
    decorate_reply(tool, false, args, refusal, permanent && succeeded)
}

pub(super) fn receipt_locator(name: &str, args: &Value) -> Result<ReceiptLocator, Error> {
    if name == "command_status" {
        args["command_id"]
            .as_str()
            .ok_or(Error::InvalidInput)
            .and_then(str::parse)
            .map(ReceiptLocator::Command)
    } else {
        args["operation_id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .map(ReceiptLocator::Operation)
            .ok_or(Error::InvalidInput)
    }
}

pub(super) fn command_input(
    tool: &Tool,
    params: &Value,
    raw: &str,
) -> Result<commands::Input, Error> {
    let transport_id = params["_meta"]
        .get("checklist/command-id")
        .map(|value| {
            value
                .as_str()
                .ok_or(Error::InvalidInput)?
                .parse::<CommandId>()
        })
        .transpose();
    let mut input = commands::Input::decode_mcp(
        tool.name,
        raw.as_bytes(),
        transport_id?,
        ignored_revision(tool.name, tool.read_only),
    )?;
    input.file_scope_proof = params["_meta"].get(FILE_SCOPE_PROOF_META).cloned();
    Ok(input)
}

#[cfg(test)]
#[test]
fn raw_reply_keeps_the_source_encoding_in_both_copies() {
    let source = r#"{"deliveries":[{"message":{"content":{"amount":1.2300e+03}}}]}"#;
    let result = raw_tool_result(source);
    let wire: BTreeMap<String, &RawValue> = serde_json::from_str(&result).unwrap();
    assert_eq!(wire["structuredContent"].get(), source);
    let content: Value = serde_json::from_str(wire["content"].get()).unwrap();
    assert_eq!(content, json!([{"type":"text","text":source}]));
}

#[cfg(test)]
#[tokio::test]
async fn composed_egress_checks_every_captured_authority() {
    for (outer, inner) in [(true, true), (true, false), (false, true)] {
        let mut response = Response::new(Body::from("bounded response"));
        protect_response(
            &mut response,
            StreamAuthority::new(move || async move { inner }),
        );
        protect_response(
            &mut response,
            StreamAuthority::new(move || async move { outer }),
        );
        let proof = response.extensions().get::<StreamAuthority>().unwrap();
        assert_eq!(proof.check().await, outer && inner);
    }
}

#[cfg(test)]
#[test]
fn raw_committed_receipt_hitting_413_is_classified_as_applied_do_not_retry() {
    let cmd = Uuid::new_v4().to_string();
    let bulk_data = json!({"kind": "task_bulk_edit", "rows": []});
    let mut output = ToolOutput::default();
    let ok_body = json!({"command_id": cmd, "command_outcome": "succeeded", "data": bulk_data});
    let reply = settled_reply(StatusCode::OK, ok_body, &mut output);
    assert!(reply.is_null() && output.raw.is_some() && output.applied_receipt);

    let call = ("task_bulk_edit".to_owned(), json!({"project_id": "proj-1"}));
    let refusal = projection_refusal(&reply, Some(&cmd), StatusCode::PAYLOAD_TOO_LARGE).unwrap();
    let decorated = decorate_projection(&reply, Some(&call), output.applied_receipt, refusal);
    let data = &decorated["structuredContent"];
    assert_eq!(data["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(data["write_outcome"], "applied");
    assert_eq!(data["recovery"]["write_outcome"], "applied");
    assert_eq!(data["recovery"]["retry"]["retryable"], false);
    assert_eq!(data["recovery"]["retry"]["intent_policy"], "do_not_retry");

    let busy = projection_refusal(&reply, Some(&cmd), StatusCode::SERVICE_UNAVAILABLE).unwrap();
    let transient = decorate_projection(&reply, Some(&call), output.applied_receipt, busy);
    assert_eq!(transient["structuredContent"]["write_outcome"], "unknown");
    assert_eq!(
        transient["structuredContent"]["recovery"]["retry"]["intent_policy"],
        "reconcile_original_intent"
    );

    let mut failed_out = ToolOutput::default();
    let rej_body = json!({"command_id": cmd, "command_outcome": "rejected", "data": bulk_data});
    let _ = settled_reply(StatusCode::CONFLICT, rej_body, &mut failed_out);
    assert!(!failed_out.applied_receipt);
}
