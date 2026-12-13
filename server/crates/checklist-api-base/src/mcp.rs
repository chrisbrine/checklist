//! MCP transport facts shared by the registry routes.
use axum::http::HeaderMap;

pub const MODERN: &str = "2026-07-28";
pub const STATUS_URI: &str = "checklist://service/status";

/// A modern status read (`service_info` or the status resource) answers while
/// maintenance holds the writer fence. The exchange refuses headers that differ
/// from the JSON-RPC body, so these headers cannot select another tool.
pub fn status_request(headers: &HeaderMap) -> bool {
    let header = |name| {
        let mut values = headers.get_all(name).iter();
        let first = values.next()?.to_str().ok();
        values.next().is_none().then_some(first).flatten()
    };
    header("mcp-protocol-version") == Some(MODERN)
        && matches!(
            (header("mcp-method"), header("mcp-name")),
            (Some("tools/call"), Some("service_info")) | (Some("resources/read"), Some(STATUS_URI))
        )
}
