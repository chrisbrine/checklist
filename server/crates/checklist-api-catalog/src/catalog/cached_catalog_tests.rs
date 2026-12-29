//! The cached catalog publishes the same `tools/list` bytes as building every
//! definition again on each call, for every grant scope.

use super::*;
use checklist_api::base::{
    limits::{MIB, encode_mcp_rpc},
    mcp::wire_format::{McpResultFormat, encode_mcp_output_budgeted},
};
use checklist_domain::catalog_rules::lift_top_level_combinators;

/// `tools/list` as built before definitions were cached: each call re-read the wire
/// definition, re-applied the publishing transforms, and serialized the whole object.
fn previous_catalog_result(project: Option<String>, permitted: &[bool]) -> Value {
    let mut wire = schema::parse_wire_definitions();
    let mut catalog = Vec::new();
    for (tool, permitted) in families::collect_raw_tools().iter().zip(permitted) {
        let mut definition = tool.source_definition(wire.remove(tool.name));
        lift_top_level_combinators(tool.name, &mut definition);
        if *permitted || tool.name == "service_info" {
            catalog.push(definition);
        }
    }
    let mut result = json!({"tools": catalog});
    if let Some(project) = project {
        result["_meta"]["checklist/workspace-project"] = json!(project);
    }
    result
}

/// Grant masks over `tools()`: everything, nothing, each role's tools, read-only tools,
/// and an irregular subset.
fn grant_scopes() -> Vec<(String, Vec<bool>)> {
    let registered = tools();
    let mut roles: Vec<&str> = registered
        .iter()
        .flat_map(|tool| tool.actions.iter().map(|action| action.role))
        .collect();
    roles.sort_unstable();
    roles.dedup();
    let mut scopes = vec![
        ("all".to_owned(), vec![true; registered.len()]),
        ("none".to_owned(), vec![false; registered.len()]),
        (
            "read-only".to_owned(),
            registered.iter().map(|tool| tool.read_only).collect(),
        ),
        (
            "every third".to_owned(),
            (0..registered.len()).map(|index| index % 3 == 1).collect(),
        ),
    ];
    for role in roles {
        let permitted = registered
            .iter()
            .map(|tool| tool.actions.iter().any(|action| action.role == role))
            .collect();
        scopes.push((format!("role {role}"), permitted));
    }
    scopes
}

/// Both envelopes agree for both transports and for a number and a string request ID.
fn assert_same_envelopes(cached: &str, previous: &Value, case: &str) {
    for id in [json!(7), json!("list-\"quoted\"")] {
        for sse in [false, true] {
            let mut null = Value::Null;
            let budgeted = encode_mcp_output_budgeted(
                &id,
                (sse, McpResultFormat::LegacyDual),
                false,
                &mut null,
                Some(cached),
                (16 * MIB, None),
            )
            .expect("cached tools/list fits budget");
            assert_eq!(
                budgeted.text,
                encode_mcp_rpc(&id, previous, sse),
                "{case}, sse {sse}"
            );
        }
    }
}

#[test]
fn cached_tools_list_is_byte_identical_to_the_previous_construction() {
    let projects = [
        None,
        Some("a3854aea-b62c-4fbc-b86b-40ce4a4f0cd6".to_owned()),
    ];
    for (scope, permitted) in grant_scopes() {
        for project in &projects {
            let case = format!("{scope} with {project:?}");
            let cached = catalog_result(project.clone(), &permitted);
            let previous = previous_catalog_result(project.clone(), &permitted);
            assert_eq!(cached, previous.to_string(), "{case}");
            assert_same_envelopes(&cached, &previous, &case);
        }
    }
}

#[test]
fn service_info_is_listed_without_any_grant() {
    let none = vec![false; tools().len()];
    let listed: Value = serde_json::from_str(&catalog_result(None, &none)).unwrap();
    let names: Vec<_> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["service_info"]);
}

#[test]
fn published_definitions_are_built_once_and_leave_the_wire_map() {
    assert!(std::ptr::eq(tools(), tools()));
    let actions = families::tool_actions();
    assert!(std::ptr::eq(actions, families::tool_actions()));
    assert_eq!(actions.len(), tools().len());
    let grants = |actions: &[AgentAction]| {
        actions
            .iter()
            .map(|action| (action.method, action.capability, action.role))
            .collect::<Vec<_>>()
    };
    for (tool, actions) in tools().iter().zip(actions) {
        assert_eq!(grants(actions), grants(&tool.actions), "{}", tool.name);
        assert!(
            schema::wire_definition(tool.name).is_none(),
            "{} keeps a second wire copy",
            tool.name
        );
    }
    assert!(schema::wire_definition("agent_resolve").is_some());
    assert!(schema::wire_definition("agent_message_send").is_some());
}

#[test]
fn write_tools_keep_only_argument_names_and_read_tools_keep_their_schema() {
    let submit = find_tool("work_submit").unwrap();
    let arguments = submit.schema["properties"].as_object().unwrap();
    assert!(arguments.contains_key("evidence_manifest"));
    assert!(arguments.values().all(Value::is_null));
    let task_list = find_tool("task_list").unwrap();
    assert!(task_list.schema["properties"]["project_id"].is_object());
}

#[test]
fn submission_tools_publish_check_outcomes_and_explain_labels() {
    for name in ["work_submit", "batch_submit"] {
        let tool = find_tool(name).unwrap().definition();
        let description = tool["description"].as_str().unwrap();
        assert!(description.contains("passed, failed or not_run"));
        assert!(description.contains("descriptive text in label"));
    }
    let submit = find_tool("work_submit").unwrap().definition();
    let fields = &submit["inputSchema"]["properties"]["evidence_manifest"]["properties"];
    let check = &fields["checks"]["items"]["properties"];
    assert_eq!(
        check["result"]["enum"],
        json!(["passed", "failed", "not_run"])
    );
    assert_eq!(check["label"]["type"], "string");
}

#[test]
fn shared_catalog_caches_assembled_json_by_permission_bitset() {
    let registered = tools();
    let worker: Vec<bool> = registered
        .iter()
        .map(|tool| tool.actions.iter().any(|action| action.role == "worker"))
        .collect();
    let first = catalog_result_shared(None, &worker);
    let second = catalog_result_shared(None, &worker);
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(&*first, catalog_result(None, &worker));

    let project = Some("proj-cache-test".to_owned());
    let first_p = catalog_result_shared(project.clone(), &worker);
    let second_p = catalog_result_shared(project.clone(), &worker);
    assert!(std::sync::Arc::ptr_eq(&first_p, &second_p));
    assert_eq!(&*first_p, catalog_result(project, &worker));
}
