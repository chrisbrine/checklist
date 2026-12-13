use super::*;
use checklist_api::base::receipt::{self, ReceiptFault, ReceiptKind, explained_receipt};

pub(super) fn rpc_result(id: &Value, result: &str, sse: bool) -> String {
    let id = id.to_string();
    let (prefix, suffix) = if sse {
        (
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":",
            "}\n\n",
        )
    } else {
        ("{\"jsonrpc\":\"2.0\",\"id\":", "}")
    };
    let mid = ",\"result\":";
    let mut out =
        String::with_capacity(prefix.len() + id.len() + mid.len() + result.len() + suffix.len());
    out.push_str(prefix);
    out.push_str(&id);
    out.push_str(mid);
    out.push_str(result);
    out.push_str(suffix);
    out
}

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
            let refusal = projection_refusal(&result, output.receipt_id.as_deref(), status);
            if let Some(refusal) = refusal {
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
        let raw = commands::bulk_wire(value, super::super::BOUNDED_RAW_BYTES / 4);
        output.raw = Some(raw_tool_result(&raw));
        return Value::Null;
    }
    if !receipt::bound_receipt(&mut value) {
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
    tool_result(true, json!({"error":tool_error(code, details)}))
}

fn tool_error(code: &str, mut details: Value) -> Value {
    let message = details
        .get_mut("valid_fields")
        .and_then(Value::as_array_mut)
        .map(|fields| {
            fields.sort_unstable_by(|left, right| left.as_str().cmp(&right.as_str()));
            let valid = fields
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            format!("Unknown field name. Valid fields: {valid}.")
        });
    let mut error = json!({"code":code,"details":details});
    if let Some(message) = message {
        error["message"] = json!(message);
    }
    error
}

pub(super) fn tool_result(error: bool, data: Value) -> Value {
    json!({"isError":error,"content":[{"type":"text","text":data.to_string()}],"structuredContent":data})
}

pub(super) fn raw_tool_result(data: &str) -> String {
    let text = serde_json::to_string(data).expect("serialization of a string is infallible");
    format!(
        "{{\"isError\":false,\"content\":[{{\"type\":\"text\",\"text\":{text}}}],\"structuredContent\":{data}}}"
    )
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
