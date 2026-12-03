use super::*;

pub(super) fn rpc_result(id: &Value, result: &str, sse: bool) -> String {
    if sse {
        format!("event: message\ndata: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}\n\n")
    } else {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}")
    }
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
        let mut response = match output.raw {
            Some(raw) => self.raw(ext, rpc_result(id, &raw, sse)),
            None if sse => self.raw(ext, rpc_result(id, &result.to_string(), true)),
            None => self.json(
                ext,
                &json!({"jsonrpc":"2.0","id":id,"result":result}),
                StatusCode::OK,
            ),
        };
        if !response.status().is_success() {
            let refusal = projection_refusal(&result, output.receipt_id.as_deref());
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
        response
    }
}

pub(super) fn projection_refusal(result: &Value, receipt_id: Option<&str>) -> Option<Value> {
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
        return Some(tool_result(true, commands::unavailable_receipt(id)));
    }
    (code == Some("RESULT_TOO_LARGE"))
        .then(|| tool_failure(ReadError::Rule("RESULT_TOO_LARGE", json!({}))))
}

pub(super) fn tool_failure(error: ReadError) -> Value {
    let (code, details) = match error {
        ReadError::Auth(AuthError::Store(Error::ReceiptUnavailable { command_id, .. })) => {
            return tool_result(true, commands::unavailable_receipt(&command_id));
        }
        ReadError::Auth(error) => (error.code(), json!({})),
        ReadError::Rule(code, details) => (code, details),
    };
    tool_result(true, json!({"error":{"code":code,"details":details}}))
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
