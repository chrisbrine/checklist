use super::*;

fn standard_tool(name: &'static str, read_only: bool, fields: &[&str], required: &[&str]) -> Tool {
    let mut properties = Map::new();
    for field in fields {
        let value = match *field {
            "command_id" | "operation_id" => json!({"type":"string","format":"uuid"}),
            "object_version" => json!({"type":"integer","minimum":1}),
            "offset" => json!({"type":"integer","minimum":0}),
            "length" if name == "attachment_read" => json!({
                "type":"integer","minimum":1,"maximum":checklist_objects::versions::MAX_RANGE_BYTES
            }),
            "representation" if name == "attachment_read" => json!({"enum":["original","preview"]}),
            "sort_order" => json!({"type":"integer"}),
            "timeout_seconds" => json!({"type":"number","minimum":0}),
            "limit"
            | "expected_revision"
            | "expected_task_revision"
            | "revision"
            | "settings_revision"
            | "acceptance_revision" => json!({"type":"integer","minimum":0}),
            "include_archived" | "cleanup" | "archived" | "blocking" | "include_unrecorded"
            | "required" | "preview" => json!({"type":"boolean"}),
            "changes" if name == "task_bulk_edit" => json!({"type":"object"}),
            "observation" if name == "session_update" => json!({"type":["string","object"]}),
            "fields" | "tag_ids" | "direction_ids" => {
                json!({"type":"array","items":{"type":"string"}})
            }
            "recipient" => {
                json!({"type":"object","properties":{"kind":{"const":"session"},"session_id":{"type":"string"}},
                "required":["kind","session_id"],"additionalProperties":false})
            }
            "selections" if name == "message_mentions_prepare" => mention_selections(),
            "members" | "file_scopes" | "lane_scopes" | "findings" | "questions"
            | "file_requests" | "relations" | "aliases" | "tasks" | "changes" => {
                json!({"type":"array","items":{"type":"object"}})
            }
            "content"
            | "expected_member_revisions"
            | "expected_task_revisions"
            | "view"
            | "archive_storage"
            | "evidence_manifest"
            | "evidence"
            | "policy" => json!({"type":"object"}),
            _ => json!({"type":"string"}),
        };
        properties.insert((*field).into(), value);
    }
    Tool {
        name,
        read_only,
        schema: json!({
            "type":"object","properties":properties,"required":required,"additionalProperties":false
        }),
    }
}

pub(super) fn tools() -> &'static [Tool] {
    static TOOLS: OnceLock<Vec<Tool>> = OnceLock::new();
    TOOLS.get_or_init(build_tools)
}

fn mention_selections() -> Value {
    let identifier = json!({"type":"string","minLength":1,"maxLength":4000});
    json!({"type":"array","maxItems":50,"items":{
        "type":"object","required":["start","end","target"],"additionalProperties":false,
        "properties":{
            "start":{"type":"integer","minimum":0,"maximum":65536},
            "end":{"type":"integer","minimum":1,"maximum":65536},
            "target":{"oneOf":[
                {"type":"object","required":["kind","task_id"],"additionalProperties":false,
                 "properties":{"kind":{"const":"ticket"},"task_id":identifier}},
                {"type":"object","required":["kind","session_id","authorization_generation"],
                 "additionalProperties":false,
                 "properties":{"kind":{"const":"session"},"session_id":identifier,
                               "authorization_generation":identifier}},
            ]},
        },
    }})
}

fn build_tools() -> Vec<Tool> {
    let mut tools = vec![standard_tool("service_info", true, &[], &[])];
    for &name in READS {
        let (fields, required) = read_fields(name);
        tools.push(standard_tool(name, true, fields, required));
    }
    add_message_tools(&mut tools);
    for (name, fields) in workflow_commands() {
        let mut fields = fields.to_vec();
        fields.extend(["command_id", "project_id"]);
        tools.push(standard_tool(
            name,
            false,
            &fields,
            &["command_id", "project_id"],
        ));
    }
    for (name, required, optional) in additional_commands() {
        let mut required = required.to_vec();
        required.extend(["command_id", "project_id"]);
        let mut fields = required.clone();
        fields.extend(*optional);
        tools.push(standard_tool(name, false, &fields, &required));
    }
    tools.extend(
        checklist_api_http::media_authoring::worker_tools().map(|(method, schema)| Tool {
            name: method.name(),
            read_only: method.read(),
            schema,
        }),
    );
    tools.extend(
        checklist_api_http::media_intake::worker_tools().map(|(method, schema)| Tool {
            name: method.name(),
            read_only: method.name() == "media_intake_get",
            schema,
        }),
    );
    tools.extend(
        checklist_api_http::media_decisions::worker_tools().map(|(method, schema)| Tool {
            name: method.name(),
            read_only: method.read(),
            schema,
        }),
    );
    tools.sort_unstable_by_key(|tool| tool.name);
    tools
}

type CommandSchema = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

mod additional;
mod workflow;
use additional::additional_commands;
use workflow::workflow_commands;
type WorkflowSchema = (&'static str, &'static [&'static str]);

fn add_message_tools(tools: &mut Vec<Tool>) {
    tools.push(standard_tool(
        "message_send",
        false,
        &[
            "command_id",
            "project_id",
            "task_id",
            "triage_id",
            "epic_id",
            "body",
            "recipient",
            "kind",
            "reply_to",
            "mention_target",
            "owner_request_ref",
            "audience",
            "correction_of",
            "content",
        ],
        &["command_id", "project_id", "body"],
    ));
    tools.push(standard_tool(
        "message_mentions_prepare",
        false,
        &[
            "command_id",
            "project_id",
            "task_id",
            "body",
            "reply_to",
            "selections",
        ],
        &["command_id", "project_id", "task_id", "body"],
    ));
    tools.push(standard_tool(
        "message_ack",
        false,
        &[
            "command_id",
            "project_id",
            "delivery_id",
            "stage",
            "reaction",
        ],
        &["command_id", "project_id", "delivery_id"],
    ));
}

mod read_fields;
use read_fields::read_fields;
type CommandFields = (&'static [&'static str], &'static [&'static str]);
