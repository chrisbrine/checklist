//! MCP transport facts and framing shared by the registry routes.

pub mod reconciliation;
pub mod recovery;
pub mod wire_format;
use axum::{
    http::{HeaderMap, HeaderValue, header},
    response::Response,
};
use serde_json::{Value, json};

pub const MODERN: &str = "2026-07-28";
pub const STATUS_URI: &str = "checklist://service/status";

/// A modern status read (`service_info` or the status resource) answers while
/// maintenance holds the writer fence. The exchange refuses headers that differ
/// from the JSON-RPC body, so these headers cannot select another tool.
pub fn status_request(headers: &HeaderMap) -> bool {
    header_single(headers, "mcp-protocol-version") == Some(MODERN)
        && matches!(
            (
                header_single(headers, "mcp-method"),
                header_single(headers, "mcp-name"),
            ),
            (Some("tools/call"), Some("service_info")) | (Some("resources/read"), Some(STATUS_URI))
        )
}

pub fn accepts_only_sse(headers: &HeaderMap) -> bool {
    let accepts: Vec<&str> = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|kind| kind.split(';').next())
        .map(str::trim)
        .collect();
    accepts.contains(&"text/event-stream")
        && !accepts.contains(&"application/json")
        && !accepts.contains(&"*/*")
}

pub fn modern_headers(headers: &HeaderMap, method: &str, params: &Value) -> bool {
    if headers.get_all("mcp-session-id").iter().next().is_some()
        || header_single(headers, "mcp-method") != Some(method)
        || params["_meta"]["io.modelcontextprotocol/protocolVersion"] != MODERN
    {
        return false;
    }
    let expected = match method {
        "tools/call" => params["name"].as_str(),
        "resources/read" => params["uri"].as_str(),
        _ => None,
    };
    let mut values = headers.get_all("mcp-name").iter();
    let actual = match (values.next(), values.next()) {
        (None, _) => Some(None),
        (Some(v), None) => v.to_str().ok().map(Some),
        (Some(_), Some(_)) => None,
    };
    actual == Some(expected)
}

#[cfg(test)]
pub(crate) fn rpc_result(id: &Value, result: &str, sse: bool) -> String {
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

pub fn tool_result(error: bool, data: Value) -> Value {
    json!({"isError":error,"content":[{"type":"text","text":data.to_string()}],"structuredContent":data})
}

#[cfg(test)]
pub(crate) fn raw_tool_result(data: &str) -> String {
    let text = serde_json::to_string(data).expect("serialization of a string is infallible");
    format!(
        "{{\"isError\":false,\"content\":[{{\"type\":\"text\",\"text\":{text}}}],\"structuredContent\":{data}}}"
    )
}

pub fn resource(uri: &str, name: &str) -> Value {
    json!({"uri":uri,"name":name,"mimeType":"application/json"})
}

pub fn sse_headers(response: &mut Response) {
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

fn header_single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?.to_str().ok();
    values.next().is_none().then_some(first).flatten()
}

pub(crate) use checklist_wire::json_input::{has_top_level_json_key, is_empty_json_object};

/// Prepend `"write_outcome":"applied"` to a raw succeeded command JSON object
/// without re-parsing exact numeric literals in `data`.
pub fn apply_applied_raw(raw: String) -> String {
    if !raw.starts_with('{') || has_top_level_json_key(&raw, "write_outcome") {
        return raw;
    }
    if is_empty_json_object(&raw) {
        return "{\"write_outcome\":\"applied\"}".into();
    }
    raw.replacen('{', "{\"write_outcome\":\"applied\",", 1)
}
