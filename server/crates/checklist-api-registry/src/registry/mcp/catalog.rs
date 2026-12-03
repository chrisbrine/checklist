use super::*;

pub(super) fn read_action(method: &'static str) -> AgentAction {
    AgentAction {
        method,
        capability: if method == "project_settings_get" {
            "settings_read"
        } else {
            method
        },
        role: if matches!(
            method,
            "review_context" | "review_prepare" | "review_batch_inputs"
        ) {
            "reviewer"
        } else {
            "worker"
        },
        permission: Permission::Read,
    }
}

pub(super) fn tool_actions(tool: &Tool) -> Vec<AgentAction> {
    match tool.name {
        "service_info" => Vec::new(),
        "session_inbox" => pickup_actions("session_inbox").into(),
        "session_list" => ["worker", "reviewer", "orchestrator"]
            .map(|role| AgentAction {
                role,
                ..read_action("session_list")
            })
            .into(),
        "command_status" | "operation_get" | "operation_wait" => {
            ["worker", "reviewer", "orchestrator"]
                .into_iter()
                .map(|role| AgentAction {
                    role,
                    ..read_action("project_list")
                })
                .collect()
        }
        _ if tool.read_only => vec![read_action(tool.name)],
        _ => commands::agent_actions(tool.name),
    }
}

/// Capabilities required to observe the complete catalog for one role.
pub fn catalog_capabilities(role: &str) -> std::collections::BTreeSet<&'static str> {
    tools()
        .iter()
        .flat_map(tool_actions)
        .filter(|action| action.role == role)
        .map(|action| action.capability)
        .collect()
}

impl Registry {
    pub(super) async fn catalog(&self, access: &str) -> Result<Vec<Value>, AuthError> {
        let mut catalog = Vec::new();
        let actions: Vec<_> = tools().iter().map(tool_actions).collect();
        let permitted = self
            .0
            .config
            .identity
            .agent_catalog_permissions(access, &actions)
            .await?;
        for (tool, permitted) in tools().iter().zip(permitted) {
            if permitted || tool.name == "service_info" {
                catalog.push(json!({
                    "name":tool.name,
                    "description":description(tool.name),
                    "inputSchema":tool.schema,
                    "annotations":{"readOnlyHint":tool.read_only,"openWorldHint":false},
                }));
            }
        }
        Ok(catalog)
    }

    pub(super) async fn permitted_tool(
        &self,
        access: &str,
        tool: &Tool,
    ) -> Result<bool, AuthError> {
        if tool.name == "service_info" {
            return Ok(true);
        }
        Ok(self
            .0
            .config
            .identity
            .agent_catalog_permissions(access, &[tool_actions(tool)])
            .await?[0])
    }
}

fn description(name: &str) -> &str {
    match name {
        "service_info" => "Read Checklist connection status.",
        "message_send" => {
            "Save a note in the scoped project. Supply a ticket, Triage, Epic or exact recipient session when relevant."
        }
        "message_mentions_prepare" => {
            "Resolve ordinary ticket-note tags in the current project and prepare the exact draft for pickup routing."
        }
        "codex_thread_start" => {
            "Prepare one call to the agent's own codex_app.create_thread in its enrolled workspace."
        }
        "session_attach_task" => {
            "Attach the calling verified session to an open ticket without claiming or assigning it."
        }
        "command_status" => "Read the durable receipt for the original command UUID.",
        "policy_preview" => "Validate project rules and preview their effect without writing.",
        "policy_propose" => "Save a project policy proposal with its preview digest.",
        "policy_apply" => {
            "Apply revised project rules or an unchanged proposal at the current project revision."
        }
        "policy_acknowledge" => {
            "Acknowledge the pending rules for your claim after a fresh checkpoint."
        }
        "session_list" => "List project sessions, optionally scoped to one ticket.",
        "session_update" => {
            "Record an observation for your verified session at its current revision."
        }
        "operation_get" | "operation_wait" => {
            "Read the exact durable operation and its original result."
        }
        _ => name,
    }
}
