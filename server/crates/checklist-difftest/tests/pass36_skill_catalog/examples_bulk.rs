//! Refusal recovery assertions and bulk membership examples for CL-662.

use super::harness::{SkillCatalogEnv, TASK_BULK, TRIAGE_ID};
use crate::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

pub(crate) struct ExpectRecovery<'a> {
    pub(crate) code: &'a str,
    pub(crate) write_outcome: &'a str,
    pub(crate) retryable: bool,
    pub(crate) intent_policy: &'a str,
    pub(crate) next_tool: Option<&'a str>,
}

pub(crate) fn assert_refusal_recovery(err: &Value, expected: ExpectRecovery<'_>) {
    assert_eq!(err["error"]["code"], expected.code, "{err}");
    assert_eq!(
        err["write_outcome"], expected.write_outcome,
        "write_outcome mismatch for {}: {err}",
        expected.code
    );
    let rec = &err["recovery"];
    assert_eq!(
        rec["write_outcome"], expected.write_outcome,
        "recovery.write_outcome mismatch for {}: {err}",
        expected.code
    );
    assert_eq!(
        rec["retry"]["retryable"], expected.retryable,
        "recovery.retry.retryable mismatch for {}: {err}",
        expected.code
    );
    assert_eq!(
        rec["retry"]["intent_policy"], expected.intent_policy,
        "recovery.retry.intent_policy mismatch for {}: {err}",
        expected.code
    );
    if let Some(tool) = expected.next_tool {
        assert_eq!(
            rec["next_action"]["tool"], tool,
            "recovery.next_action.tool mismatch for {}: {err}",
            expected.code
        );
    }
}

/// (e) Bulk membership: `triage_orchestrate(action="start")`, `task_bulk_edit(preview=true)`,
/// stale `expected_membership` refusal (`BULK_CONFLICT` / `MEMBERSHIP_CONFLICT`), then atomic
/// `preview=false` apply echoing verbatim `current_membership`.
pub(crate) async fn run_bulk_membership_examples(env: &SkillCatalogEnv, mcp: &mut Mcp) {
    let (t2_rev, mem) = start_triage_and_preview_bulk(env, mcp).await;
    apply_bulk_membership_with_conflict_check(env, mcp, t2_rev, &mem).await;
}

async fn start_triage_and_preview_bulk(env: &SkillCatalogEnv, mcp: &mut Mcp) -> (i64, String) {
    let tr = env
        .ok(
            mcp,
            "triage_list",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_ID}),
        )
        .await;
    let tr_rev = tr["groups"][0]["revision"].as_i64().unwrap();
    env.ok(
        mcp,
        "triage_orchestrate",
        json!({
            "project_id": PROJECT, "triage_id": TRIAGE_ID, "action": "start", "expected_revision": tr_rev
        }),
    )
    .await;

    let t2 = env
        .ok(
            mcp,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_BULK}),
        )
        .await;
    let t2_rev = t2["revision"].as_i64().unwrap();
    let preview = env
        .ok(
            mcp,
            "task_bulk_edit",
            json!({
                "project_id": PROJECT,
                "preview": true,
                "tasks": [{"task_id": "P36-2", "expected_revision": t2_rev}],
                "changes": {"kind": "triage", "triage_id": "P36-T1", "action": "add"}
            }),
        )
        .await;
    let mem = preview["data"]["rows"][0]["current_membership"]
        .as_str()
        .expect("preview current_membership")
        .to_owned();
    (t2_rev, mem)
}

async fn apply_bulk_membership_with_conflict_check(
    env: &SkillCatalogEnv,
    mcp: &mut Mcp,
    t2_rev: i64,
    mem: &str,
) {
    let conflict = env
        .err(
            mcp,
            "task_bulk_edit",
            json!({
                "project_id": PROJECT,
                "preview": false,
                "tasks": [{"task_id": "P36-2", "expected_revision": t2_rev, "expected_membership": "stale-membership-token"}],
                "changes": {"kind": "triage", "triage_id": "P36-T1", "action": "add"}
            }),
        )
        .await;
    assert_refusal_recovery(
        &conflict,
        ExpectRecovery {
            code: "BULK_CONFLICT",
            write_outcome: "stale_inputs",
            retryable: true,
            intent_policy: "new_intent_after_change",
            next_tool: None,
        },
    );
    assert!(
        conflict.to_string().contains("MEMBERSHIP_CONFLICT"),
        "{conflict}"
    );

    let applied = env
        .ok(
            mcp,
            "task_bulk_edit",
            json!({
                "project_id": PROJECT,
                "preview": false,
                "tasks": [{"task_id": "P36-2", "expected_revision": t2_rev, "expected_membership": mem}],
                "changes": {"kind": "triage", "triage_id": "P36-T1", "action": "add"}
            }),
        )
        .await;
    assert_eq!(applied["command_outcome"], "succeeded", "{applied}");
    assert_eq!(applied["data"]["affected_count"], 1, "{applied}");
}
