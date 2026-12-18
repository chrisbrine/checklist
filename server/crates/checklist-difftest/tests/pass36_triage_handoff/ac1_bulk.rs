//! AC 1 (bulk): Prove `task_bulk_edit` preview, membership change, stale apply
//! (`BULK_CONFLICT` / `MEMBERSHIP_CONFLICT`, zero partial assignment), non-orchestrator guard
//! (`TRIAGE_ORCHESTRATED`), and guarded `task_bulk_undo` (`REVISION_CONFLICT`, clean restore,
//! and `UNDO_CONFLICT` with zero partial undo).

use super::bootstrap::{TASK_B1, TASK_B2, TRIAGE_MAIN, TRIAGE_OTHER, TRIAGE_PLAN};
use super::env::{Env, PROJECT, Value, json};

pub(crate) async fn run(env: &Env) {
    let preview = verify_preview_zero_mutation(env).await;
    verify_stale_apply_zero_partial_assignment(env, &preview).await;
    verify_non_orchestrator_guard(env).await;
    let applied_cmd_id = apply_fresh_bulk_membership_move(env).await;
    verify_guarded_undo_restore(env, &applied_cmd_id).await;
    verify_undo_conflict_zero_partial_undo(env).await;
}

async fn verify_preview_zero_mutation(env: &Env) -> Value {
    let tasks = task_selections(env, &[TASK_B1, TASK_B2]).await;
    let preview = env
        .ok(
            &env.team.coord_a,
            "task_bulk_edit",
            json!({
                "project_id": PROJECT,
                "changes": {"kind": "triage", "triage_id": TRIAGE_PLAN, "action": "add"},
                "tasks": tasks,
                "preview": true
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(preview["affected_count"], 2, "{preview}");
    assert_eq!(preview["rows"][0]["eligible"], true);
    assert_eq!(preview["rows"][1]["eligible"], true);
    assert_triage_members(env, TRIAGE_PLAN, &[]).await;
    preview
}

async fn verify_stale_apply_zero_partial_assignment(env: &Env, preview: &Value) {
    let b1_before = task_rev(env, TASK_B1).await;
    // Intervening membership move on TASK_B2 after preview invalidates its snapshot.
    env.add_to_triage(&env.team.worker_c, TRIAGE_OTHER, TASK_B2)
        .await;

    let mut tasks = task_selections(env, &[TASK_B1, TASK_B2]).await;
    attach_snapshots(&mut tasks, preview);
    let refused = env
        .err(
            &env.team.coord_a,
            "task_bulk_edit",
            json!({
                "project_id": PROJECT,
                "changes": {"kind": "triage", "triage_id": TRIAGE_PLAN, "action": "add"},
                "tasks": tasks,
                "preview": false
            }),
        )
        .await;
    assert_eq!(refused["error"]["code"], "BULK_CONFLICT", "{refused}");
    let rows = &refused["error"]["details"]["rows"];
    assert_eq!(rows[0]["eligible"], true, "B1 row was eligible: {refused}");
    assert_eq!(rows[1]["code"], "MEMBERSHIP_CONFLICT", "{refused}");
    assert_ne!(
        rows[1]["current_membership"],
        preview["rows"][1]["current_membership"]
    );

    // Zero partial assignment: neither B1 nor B2 moved to TRIAGE_PLAN.
    assert_triage_members(env, TRIAGE_PLAN, &[]).await;
    assert_triage_members(env, TRIAGE_OTHER, &[TASK_B2]).await;
    assert_eq!(
        task_rev(env, TASK_B1).await,
        b1_before,
        "B1 revision must stay unchanged"
    );
}

async fn verify_non_orchestrator_guard(env: &Env) {
    env.ok(
        &env.team.coord_a,
        "triage_orchestrate",
        json!({
            "project_id": PROJECT, "triage_id": TRIAGE_MAIN,
            "action": "start", "expected_revision": 1
        }),
    )
    .await;
    let tasks = task_selections(env, &[TASK_B1]).await;
    let preview = env
        .ok(
            &env.team.worker_c,
            "task_bulk_edit",
            json!({
                "project_id": PROJECT,
                "changes": {"kind": "triage", "triage_id": TRIAGE_MAIN, "action": "add"},
                "tasks": tasks,
                "preview": true
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(preview["affected_count"], 0);
    assert_eq!(
        preview["rows"][0]["code"], "TRIAGE_ORCHESTRATED",
        "{preview}"
    );
}

async fn apply_fresh_bulk_membership_move(env: &Env) -> String {
    let cmd_id = apply_bulk_move_to(env, TRIAGE_PLAN).await;
    let other = triage_view(env, TRIAGE_OTHER).await;
    assert_eq!(
        other["archived"], true,
        "emptied plan must auto-archive: {other}"
    );
    cmd_id
}

async fn verify_guarded_undo_restore(env: &Env, original_cmd_id: &str) {
    let tasks = task_selections(env, &[TASK_B1, TASK_B2]).await;
    let preview = env
        .ok(
            &env.team.coord_a,
            "task_bulk_undo",
            json!({
                "project_id": PROJECT, "original_command_id": original_cmd_id,
                "tasks": tasks, "preview": true
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(preview["affected_count"], 2, "{preview}");
    assert_triage_members(env, TRIAGE_PLAN, &[TASK_B1, TASK_B2]).await;

    // Guarded refusal with stale revision on TASK_B2: zero partial undo!
    let mut stale = tasks.clone();
    stale[1]["expected_revision"] = json!(999);
    let stale_err = env
        .err(
            &env.team.coord_a,
            "task_bulk_undo",
            json!({
                "project_id": PROJECT, "original_command_id": original_cmd_id,
                "tasks": stale, "preview": false
            }),
        )
        .await;
    assert_eq!(stale_err["error"]["code"], "BULK_CONFLICT", "{stale_err}");
    assert_eq!(
        stale_err["error"]["details"]["rows"][1]["code"],
        "REVISION_CONFLICT"
    );
    assert_triage_members(env, TRIAGE_PLAN, &[TASK_B1, TASK_B2]).await;

    // Clean guarded undo restores B1 to ungrouped and B2 to TRIAGE_OTHER (unarchived).
    let restored = env
        .ok(
            &env.team.coord_a,
            "task_bulk_undo",
            json!({
                "project_id": PROJECT, "original_command_id": original_cmd_id,
                "tasks": tasks, "preview": false
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(restored["affected_count"], 2, "{restored}");
    assert_triage_members(env, TRIAGE_PLAN, &[]).await;
    assert_triage_members(env, TRIAGE_OTHER, &[TASK_B2]).await;
    assert_eq!(triage_view(env, TRIAGE_OTHER).await["archived"], false);
}

async fn verify_undo_conflict_zero_partial_undo(env: &Env) {
    // Emptying TRIAGE_PLAN during undo auto-archived it; create a fresh plan for the UNDO_CONFLICT check.
    let plan2 = env
        .ok(
            &env.team.coord_a,
            "triage_create",
            json!({"project_id": PROJECT, "name": "Pass 36 Undo Conflict Plan"}),
        )
        .await["data"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cmd2 = apply_bulk_move_to(env, &plan2).await;
    let plan = triage_view(env, &plan2).await;
    let b2_rev = task_rev(env, TASK_B2).await;
    // Intervening membership update on TASK_B2 guards undo with UNDO_CONFLICT.
    env.ok(
        &env.team.worker_c,
        "group_membership",
        json!({
            "project_id": PROJECT, "group_id": plan2, "task_id": TASK_B2,
            "action": "update", "expected_revision": plan["revision"],
            "expected_task_revision": b2_rev
        }),
    )
    .await;
    let tasks = task_selections(env, &[TASK_B1, TASK_B2]).await;
    let err = env
        .err(
            &env.team.coord_a,
            "task_bulk_undo",
            json!({
                "project_id": PROJECT, "original_command_id": cmd2,
                "tasks": tasks, "preview": false
            }),
        )
        .await;
    assert_eq!(err["error"]["code"], "BULK_CONFLICT", "{err}");
    assert_eq!(err["error"]["details"]["rows"][0]["eligible"], true);
    assert_eq!(err["error"]["details"]["rows"][1]["code"], "UNDO_CONFLICT");
    // Zero partial undo: both tickets remain in the new plan.
    assert_triage_members(env, &plan2, &[TASK_B1, TASK_B2]).await;
}

async fn apply_bulk_move_to(env: &Env, target_triage: &str) -> String {
    let mut tasks = task_selections(env, &[TASK_B1, TASK_B2]).await;
    let fresh = env
        .ok(
            &env.team.coord_a,
            "task_bulk_edit",
            json!({
                "project_id": PROJECT,
                "changes": {"kind": "triage", "triage_id": target_triage, "action": "add"},
                "tasks": tasks,
                "preview": true
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(fresh["affected_count"], 2, "{fresh}");
    attach_snapshots(&mut tasks, &fresh);
    let applied = env
        .ok(
            &env.team.coord_a,
            "task_bulk_edit",
            json!({
                "project_id": PROJECT,
                "changes": {"kind": "triage", "triage_id": target_triage, "action": "add"},
                "tasks": tasks,
                "preview": false
            }),
        )
        .await;
    assert_eq!(applied["data"]["affected_count"], 2, "{applied}");
    assert_triage_members(env, target_triage, &[TASK_B1, TASK_B2]).await;
    applied["command_id"].as_str().unwrap().to_owned()
}

async fn task_selections(env: &Env, ids: &[&str]) -> Vec<Value> {
    let mut out = Vec::with_capacity(ids.len());
    for &id in ids {
        let rev = task_rev(env, id).await;
        out.push(json!({"task_id": id, "expected_revision": rev}));
    }
    out
}

async fn task_rev(env: &Env, task_id: &str) -> i64 {
    env.ok(
        &env.team.coord_a,
        "task_get",
        json!({"project_id": PROJECT, "task_id": task_id}),
    )
    .await["revision"]
        .as_i64()
        .unwrap()
}

fn attach_snapshots(tasks: &mut [Value], preview: &Value) {
    let rows = preview["rows"].as_array().unwrap();
    for (task, row) in tasks.iter_mut().zip(rows) {
        assert_eq!(task["task_id"], row["task_id"]);
        task["expected_membership"] = row["current_membership"].clone();
    }
}

async fn triage_view(env: &Env, triage_id: &str) -> Value {
    env.ok(
        &env.team.coord_a,
        "triage_list",
        json!({
            "project_id": PROJECT, "triage_id": triage_id,
            "detail_level": "full", "include_archived": true
        }),
    )
    .await["groups"][0]
        .clone()
}

async fn assert_triage_members(env: &Env, triage_id: &str, expected: &[&str]) {
    let view = triage_view(env, triage_id).await;
    let actual = view["task_ids"].as_array().unwrap();
    assert_eq!(
        actual.len(),
        expected.len(),
        "triage {triage_id} members: {view}"
    );
    for &id in expected {
        assert!(actual.iter().any(|v| v == id), "missing {id} in {view}");
    }
}
