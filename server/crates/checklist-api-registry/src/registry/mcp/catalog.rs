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
    /// The serialized `tools/list` result for `access`.
    pub(super) async fn catalog(&self, access: &str) -> Result<String, AuthError> {
        let (project, permitted) = self
            .0
            .config
            .identity
            .agent_catalog_permissions(access, families::tool_actions())
            .await?;
        Ok(catalog_result(project, &permitted))
    }

    pub(super) async fn permitted_tool(
        &self,
        access: &str,
        tool: &Tool,
    ) -> Result<bool, AuthError> {
        if tool.name == "service_info" {
            return Ok(true);
        }
        let (_, permissions) = self
            .0
            .config
            .identity
            .agent_catalog_permissions(access, std::slice::from_ref(&tool.actions))
            .await?;
        Ok(permissions[0])
    }
}

/// The `tools/list` result: `service_info` and each permitted tool, joined from the
/// definitions serialized once at start. The bytes equal the serialized object
/// `{"_meta": {"checklist/workspace-project": project}, "tools": [...]}`, whose keys
/// serialize in sorted order; `_meta` is present only with a workspace project.
fn catalog_result(project: Option<String>, permitted: &[bool]) -> String {
    let listed: Vec<&str> = tools()
        .iter()
        .zip(permitted)
        .filter(|(tool, allowed)| **allowed || tool.name == "service_info")
        .map(|(tool, _)| tool.published.as_str())
        .collect();
    let bytes: usize = listed.iter().map(|definition| definition.len() + 1).sum();
    let mut result = String::with_capacity(bytes + 128);
    result.push('{');
    if let Some(project) = project {
        result.push_str("\"_meta\":");
        result.push_str(&json!({"checklist/workspace-project": project}).to_string());
        result.push(',');
    }
    result.push_str("\"tools\":[");
    for (index, definition) in listed.into_iter().enumerate() {
        if index > 0 {
            result.push(',');
        }
        result.push_str(definition);
    }
    result.push_str("]}");
    result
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
mod cached_catalog_tests;
#[cfg(test)]
mod discovery_tests;
#[cfg(test)]
mod rule_gate_tests;
#[cfg(test)]
mod visibility_tests;
