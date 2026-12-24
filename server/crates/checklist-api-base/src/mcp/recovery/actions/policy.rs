//! Policy-acknowledgment and checkpoint-required MCP error recovery builders (CL-722).

use super::super::{
    CallHint,
    builders::{action, scoped_list, task_context_action, task_selector},
    reads::task_or_batch_read,
    targets::safe_id,
};
use super::templates::{InputSpec, agent_judgment, attach_template_metadata, command_tpl};
use serde_json::{Map, Value, json};

pub(super) fn policy_ack_next_action(
    hint: &CallHint<'_>,
    code: &str,
    details: &Value,
) -> Option<Value> {
    let project = safe_id(&hint.args["project_id"])?;
    let Some(attempt) = safe_id(&hint.args["attempt_id"]) else {
        return Some(task_or_batch_read(
            hint,
            "Read current claim and policy state before retrying as a new intent.",
        ));
    };
    let mut read = match task_selector(hint.args, details, None) {
        Some(task) => task_context_action(
            project,
            task,
            "Read current task context and pending project policy rules before checkpointing or acknowledging.",
        ),
        None => scoped_list(
            "policy_get",
            project,
            "Read current project policy and policy_revision before checkpointing or acknowledging.",
        ),
    };
    let is_ack = code == "POLICY_ACK_REQUIRED"
        && details["next_tool"].as_str() == Some("policy_acknowledge");
    let (tpl, miss) = build_policy_template(project, attempt, is_ack);
    let next_read = read.clone();
    attach_template_metadata(
        &mut read,
        next_read,
        Some(tpl),
        miss,
        agent_judgment(
            "Review updated project policy rules via next_read, then supply your local claim_token and required input to proceed.",
        ),
        true,
    );
    Some(read)
}

fn build_policy_template(project: &str, attempt: &str, is_ack: bool) -> (Value, Vec<Value>) {
    let tool = if is_ack {
        "policy_acknowledge"
    } else {
        "work_checkpoint"
    };
    let mut args = Map::new();
    args.insert("project_id".into(), json!(project));
    args.insert("attempt_id".into(), json!(attempt));
    let cmd = action(
        tool,
        "command",
        args,
        "Supply your active local claim_token and required fields with this command as a new intent.",
    );
    let second = if is_ack {
        (
            "reason",
            "agent_authored_policy_ack_reason",
            "Confirm you reviewed the updated project rules and supply an acknowledgment reason.",
        )
    } else {
        (
            "progress",
            "agent_authored_progress_summary",
            "Record current work progress before calling policy_acknowledge.",
        )
    };
    let miss = vec![
        InputSpec {
            field: "claim_token",
            supplied_by: "caller_session_state",
            source: "local_claim_state_or_work_resume",
            description: "Supply the claim_token from your local claim state; never echo credentials in recovery.",
        }
        .into_json(),
        InputSpec {
            field: second.0,
            supplied_by: "agent",
            source: second.1,
            description: second.2,
        }
        .into_json(),
        InputSpec {
            field: "policy_revision",
            supplied_by: "prior_read",
            source: "policy_get.policy_revision",
            description: "Verify the current project policy revision and rules via policy_get or task_context.",
        }
        .into_json(),
    ];
    (command_tpl(&cmd, true), miss)
}
