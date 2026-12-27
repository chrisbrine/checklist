//! Shared workspace page decoders delegated to `checklist-wire-people` and `checklist-wire-overview`.

#[cfg(target_arch = "wasm32")]
type DecodeError = wasm_bindgen::JsError;
#[cfg(not(target_arch = "wasm32"))]
type DecodeError = &'static str;

type Decoded = Result<String, DecodeError>;

fn map_err(message: &'static str) -> DecodeError {
    #[cfg(target_arch = "wasm32")]
    return DecodeError::new(message);
    #[cfg(not(target_arch = "wasm32"))]
    message
}

macro_rules! workspace_export {
    ($name:ident, $js:ident, $implementation:path) => {
        #[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen(js_name = $js))]
        pub fn $name(response: &str, scope: &str) -> Decoded {
            $implementation(response, scope).map_err(map_err)
        }
    };
}

workspace_export!(
    decode_agents_roster,
    decodeAgentsRoster,
    checklist_wire_people::decode_agents_roster
);
workspace_export!(
    decode_agents,
    decodeAgents,
    checklist_wire_people::decode_agents
);
workspace_export!(
    decode_agent_received,
    decodeAgentReceived,
    checklist_wire_people::decode_agent_received
);
workspace_export!(
    decode_workspace_activity,
    decodeWorkspaceActivity,
    checklist_wire_people::decode_workspace_activity
);
workspace_export!(
    decode_project_detail,
    decodeProjectDetail,
    checklist_wire_overview::decode_project_info
);
workspace_export!(
    decode_workspace_overview,
    decodeWorkspaceOverview,
    checklist_wire_overview::decode_workspace_overview
);
workspace_export!(
    decode_workspace_overview_group,
    decodeWorkspaceOverviewGroup,
    checklist_wire_overview::decode_workspace_overview_group
);
workspace_export!(
    decode_workspace_summary,
    decodeWorkspaceSummary,
    checklist_wire_overview::decode_workspace_summary
);
