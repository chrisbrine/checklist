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
        let mut catalog = Vec::new();
        let actions: Vec<_> = tools().iter().map(|tool| tool.actions.clone()).collect();
        let (project, permitted) = self
            .0
            .config
            .identity
            .agent_catalog_permissions(access, &actions)
            .await?;
        for (tool, permitted) in tools().iter().zip(permitted) {
            if permitted || tool.name == "service_info" {
                catalog.push(tool.definition());
            }
        }
        let mut result = json!({"tools": catalog});
        if let Some(project) = project {
            result["_meta"]["checklist/workspace-project"] = json!(project);
        }
        Ok(result)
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
