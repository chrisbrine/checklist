use super::*;

/// Capabilities required to observe the complete catalog for one role.
pub fn catalog_capabilities(role: &str) -> std::collections::BTreeSet<&'static str> {
    tools()
        .iter()
        .flat_map(|tool| &tool.actions)
        .filter(|action| action.role == role)
        .map(|action| action.capability)
        .collect()
}

pub(in crate::registry) fn known_agent_capability(name: &str) -> bool {
    name == checklist_domain::identity::CODEX_HANDOFF_REPORT_CAPABILITY
        || tools()
            .iter()
            .flat_map(|tool| &tool.actions)
            .chain(commands::agent_actions(name).iter())
            .any(|action| action.capability == name)
}

impl Registry {
    pub(super) async fn catalog(&self, access: &str) -> Result<Value, AuthError> {
        let identity = &self.0.config.identity;
        let (project, permitted) = identity
            .agent_catalog_permissions(access, families::tool_actions())
            .await?;
        let catalog: Vec<Value> = tools()
            .iter()
            .zip(permitted)
            .filter(|(tool, allowed)| *allowed || tool.name == "service_info")
            .map(|(tool, _)| tool.published.clone())
            .collect();
        let mut result = json!({"tools": catalog});
        if let Some(project) = project {
            result["_meta"]["checklist/workspace-project"] = json!(project);
        }
        Ok(result)
    }
    pub(super) async fn permitted_tool(&self, token: &str, tool: &Tool) -> Result<bool, AuthError> {
        if tool.name == "service_info" {
            return Ok(true);
        }
        let identity = &self.0.config.identity;
        let (_, permissions) = identity
            .agent_catalog_permissions(token, std::slice::from_ref(&tool.actions))
            .await?;
        Ok(permissions[0])
    }
}

#[cfg(test)]
#[test]
fn reviewer_communication_grants_match_dispatch() {
    for name in [
        "message_mentions_prepare",
        "human_request_create",
        "human_request_revise",
        "human_request_cancel",
    ] {
        let tool = tools().iter().find(|tool| tool.name == name).unwrap();
        let grants = |actions: &[AgentAction]| {
            actions
                .iter()
                .map(|action| {
                    (
                        action.method,
                        action.capability,
                        action.role,
                        action.permission.as_str(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let expected = [
            (name, name, "worker", "write"),
            (name, name, "reviewer", "write"),
        ];
        assert_eq!(grants(&tool.actions), expected);
        assert_eq!(grants(&commands::agent_actions(name)), expected);
    }
}

#[cfg(test)]
#[test]
fn source_submission_catalog_advertises_the_native_capture_digest() {
    let registered = tools();
    let submit = registered
        .iter()
        .find(|tool| tool.name == "work_submit")
        .unwrap();
    let definition = submit.definition();
    let source = &definition["inputSchema"]["properties"]["evidence_manifest"]["properties"]["source_capture"];
    assert_eq!(source["properties"]["sha256"]["type"], "string");
    assert_eq!(source["properties"]["sha256"]["pattern"], "^[a-f0-9]{64}$");
    assert_eq!(source["required"], json!(["capture_id"]));
}

#[cfg(test)]
#[test]
fn catalog_family_snapshot() {
    let registered = tools();
    assert!(
        registered
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name)
    );
    let snapshot: Vec<_> = registered
        .iter()
        .map(|tool| {
            let mut definition = tool.definition();
            assert_eq!(definition["annotations"]["readOnlyHint"], tool.read_only);
            let fields = definition["inputSchema"]["properties"].as_object().unwrap();
            assert!(
                fields
                    .keys()
                    .all(|field| tool.schema["properties"].get(field).is_some())
            );
            definition["roles"] = json!(
                tool.actions
                    .iter()
                    .map(|action| action.role)
                    .collect::<Vec<_>>()
            );
            definition
        })
        .collect();
    println!("CATALOG_FAMILY_SNAPSHOT {}", json!(snapshot));
}

#[cfg(test)]
#[test]
fn static_catalog_reuses_cached_definitions_with_byte_identical_wire_output() {
    let first = tools();
    let second = tools();
    assert!(std::ptr::eq(first, second));
    assert!(std::ptr::eq(
        families::tool_actions(),
        families::tool_actions()
    ));

    let mut wire = schema::parse_wire_definitions();
    let raw_tools = families::collect_raw_tools();
    assert_eq!(first.len(), raw_tools.len());

    let mut fresh_definitions = Vec::with_capacity(raw_tools.len());
    for (cached, raw) in first.iter().zip(raw_tools) {
        assert_eq!(cached.name, raw.name);
        assert!(std::ptr::eq(
            &cached.published,
            &find_tool(cached.name).unwrap().published
        ));
        assert!(
            schema::wire_definition(cached.name).is_none(),
            "published tool {} must not stay in duplicate wire cache",
            cached.name
        );
        let mut fresh = raw.source_definition_with(wire.remove(raw.name));
        checklist_domain::catalog_rules::lift_top_level_combinators(raw.name, &mut fresh);
        fresh_definitions.push(fresh);
    }

    let cached_payload = json!({
        "tools": first.iter().map(|tool| tool.published.clone()).collect::<Vec<_>>()
    });
    let fresh_payload = json!({"tools": fresh_definitions});
    assert_eq!(
        serde_json::to_vec(&cached_payload).unwrap(),
        serde_json::to_vec(&fresh_payload).unwrap(),
        "pre-computed tools/list wire payload must be byte-identical"
    );
    assert!(schema::wire_definition("agent_resolve").is_some());
    assert!(schema::wire_definition("agent_message_send").is_some());

    let submit = find_tool("work_submit").unwrap();
    assert!(
        submit.schema["properties"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_null)
    );
    let task_list = find_tool("task_list").unwrap();
    assert!(task_list.schema["properties"]["project_id"].is_object());
}
