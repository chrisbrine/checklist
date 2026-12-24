//! Classifies MCP POSTs that only read, so a dropped connection may retry them.
use reqwest::Method;
use serde::Deserialize;

/// Tools whose calls change nothing on the server.
const READ_ONLY_MCP_TOOLS: &[&str] = &[
    "service_info",
    "project_list",
    "project_resolve",
    "my_work",
    "work_resume",
    "changes_list",
    "task_list",
    "task_get",
    "task_context",
    "task_find_related",
    "work_impact_preview",
    "triage_list",
    "epic_list",
    "relation_list",
    "taxonomy_get",
    "policy_get",
    "project_settings_get",
    "attachment_list",
    "review_context",
    "review_prepare_assessment",
    "work_submit_prepare",
    "work_validate",
    "session_inbox",
    "command_status",
    "operation_get",
    "operation_wait",
];

#[derive(Deserialize)]
struct McpPostProbe<'a> {
    method: Option<&'a str>,
    params: Option<McpParamsProbe<'a>>,
}

#[derive(Deserialize)]
struct McpParamsProbe<'a> {
    name: Option<&'a str>,
}

fn header_str<'a>(request: &'a reqwest::Request, name: &str) -> Option<&'a str> {
    let mut values = request.headers().get_all(name).iter();
    let first = values.next()?.to_str().ok();
    values.next().is_none().then_some(first).flatten()
}

pub(super) fn is_read_only_mcp_post(request: &reqwest::Request) -> bool {
    if *request.method() != Method::POST || request.url().path() != "/mcp" {
        return false;
    }
    if let Some(method) = header_str(request, "mcp-method") {
        return is_read_only_mcp_method(method, header_str(request, "mcp-name"));
    }
    let Some(bytes) = request.body().and_then(reqwest::Body::as_bytes) else {
        return false;
    };
    let Ok(body) = serde_json::from_slice::<McpPostProbe<'_>>(bytes) else {
        return false;
    };
    body.method
        .is_some_and(|method| is_read_only_mcp_method(method, body.params.and_then(|p| p.name)))
}

fn is_read_only_mcp_method(method: &str, tool: Option<&str>) -> bool {
    let read_only_call = method == "tools/call" && tool.is_some_and(is_read_only_tool);
    read_only_call
        || matches!(
            method,
            "ping" | "tools/list" | "resources/list" | "resources/read"
        )
}

fn is_read_only_tool(tool: &str) -> bool {
    READ_ONLY_MCP_TOOLS.contains(&tool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_tools_are_a_typed_list_of_distinct_names() {
        let mut names = READ_ONLY_MCP_TOOLS.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), READ_ONLY_MCP_TOOLS.len());
        assert!(
            names
                .iter()
                .all(|name| !name.is_empty() && !name.contains(' '))
        );
        assert!(is_read_only_mcp_method(
            "tools/call",
            Some("operation_wait")
        ));
        for tool in ["my_work", "work_resume", "changes_list"] {
            assert!(is_read_only_mcp_method("tools/call", Some(tool)), "{tool}");
        }
        assert!(!is_read_only_mcp_method("tools/call", Some("task_create")));
        assert!(!is_read_only_mcp_method(
            "tools/call",
            Some("task_list task_get")
        ));
        assert!(!is_read_only_mcp_method("tools/call", None));
        assert!(is_read_only_mcp_method("ping", None));
    }
}
