//! End-to-end PG 19 + MCP tests for CL-654 (work_reservations_preview).

use super::harness::*;

pub(crate) async fn run(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    verify_cross_project_before_local_reservations(env, mcp_a, mcp_b).await;
    let (att_a, tok_a) = seed_local_reservations(env, mcp_a).await;
    let digest_before = verify_conflicts_paths_read_sharing_and_triage(env, mcp_a).await;
    verify_lanes_unknown_and_atomic_scope_preservation(env, mcp_a, mcp_b, (&att_a, &tok_a, &digest_before)).await;
}

async fn verify_cross_project_before_local_reservations(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    // Project A has ZERO active file reservations yet; foreign Project B holds a protected write on fixture-namespace.
    let (att_b, _, _) = env.claim_ticket(mcp_b, OTHER_PROJECT, TASK_B1, json!([]), json!([])).await;
    env.insert_file_reservation(OTHER_PROJECT, &att_b, 0, ("write", "fixture-namespace", "/workspace/shared.rs")).await;

    let preview = env.ok(mcp_a, "work_reservations_preview", json!({
        "project_id": PROJECT,
        "proposals": [{"task_id": TASK_A2, "file_scopes": [{"path": "/workspace/shared.rs", "access": "write"}]}]
    })).await;
    let cross = preview["conflicts"].as_array().unwrap().iter().find(|c| c["kind"] == "protected_resource_conflict").expect("protected conflict without explicit storage_id");
    assert_eq!(cross["holder"]["redacted"], true);
    let txt = cross.to_string();
    assert!(!txt.contains(OTHER_PROJECT) && !txt.contains(TASK_B1) && !txt.contains("Beta"));
}

async fn seed_local_reservations(env: &Pass33Env, mcp_a: &mut Mcp) -> (String, String) {
    env.add_to_triage(mcp_a, PROJECT, TRIAGE_A, TASK_A1).await;
    env.add_to_triage(mcp_a, PROJECT, TRIAGE_A, TASK_A2).await;
    let tr_rev = env.ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await["groups"][0]["revision"].as_i64().unwrap();
    env.ok(mcp_a, "triage_orchestrate", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": tr_rev})).await;
    let (att_a, tok_a, _) = env.claim_ticket(mcp_a, PROJECT, TASK_A1, json!([]), json!([{"lane_id": "build", "units": 1}, {"lane_id": "test", "units": 1}])).await;
    env.insert_file_reservation(PROJECT, &att_a, 10, ("write", "fixture-namespace", "/src/core/engine.rs")).await;
    env.insert_file_reservation(PROJECT, &att_a, 11, ("read", "fixture-namespace", "/src/shared.rs")).await;
    env.ok(mcp_a, "work_checkpoint", json!({
        "project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a,
        "progress": "Holding engine.rs", "waiting_for_resource": "db-lock"
    })).await;
    (att_a, tok_a)
}

async fn verify_conflicts_paths_read_sharing_and_triage(env: &Pass33Env, mcp_a: &mut Mcp) -> String {
    let preview = env.ok(mcp_a, "work_reservations_preview", json!({
        "project_id": PROJECT,
        "proposals": [
            {
                "task_id": TASK_A2,
                "file_scopes": [
                    {"path": "src//core/./engine.rs", "access": "write"},
                    {"path": "/src/shared.rs", "access": "read"}
                ],
                "lane_scopes": [{"lane_id": "build", "units": 1}],
                "shared_resources": ["db-lock"]
            },
            {
                "task_id": TASK_A3,
                "file_scopes": [{"path": "/src/core2/other.rs", "access": "write"}, {"path": "/src/shared.rs", "access": "read"}]
            }
        ]
    })).await;
    assert_eq!((&preview["preview_only"], &preview["grants_authority"], &preview["combinations_status"]), (&json!(true), &json!(false), &json!("conflicts_found")));
    let conflicts = preview["conflicts"].as_array().unwrap();
    let has_file = conflicts.iter().any(|c| c["kind"] == "file_write_overlap" && c["resource"]["proposed_path"] == "/src/core/engine.rs");
    let has_lane = conflicts.iter().any(|c| c["kind"] == "lane_capacity_exceeded" && c["resource"]["lane_id"] == "build");
    let has_shared = conflicts.iter().any(|c| c["kind"] == "shared_resource_conflict" && c["resource"]["name"] == "db-lock");
    let has_read = preview["read_sharing"].as_array().unwrap().iter().any(|s| s["resource"]["proposed_path"] == "/src/shared.rs");
    assert_eq!((has_file, has_lane, has_shared, has_read), (true, true, true, true));

    assert_eq!(env.err(mcp_a, "work_reservations_preview", json!({
        "project_id": PROJECT,
        "proposals": [{"task_id": TASK_A2, "file_scopes": [{"path": "../escape.rs", "access": "write"}]}]
    })).await["error"]["code"], "INVALID_INPUT");

    let tr_prev = env.ok(mcp_a, "work_reservations_preview", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await;
    let a1_status = tr_prev["task_statuses"].as_array().unwrap().iter().find(|s| s["task_id"] == TASK_A1).unwrap();
    let a2_status = tr_prev["task_statuses"].as_array().unwrap().iter().find(|s| s["task_id"] == TASK_A2).unwrap();
    assert_eq!((&a1_status["scope_known"], &a2_status["scope_known"], a1_status["normalized_file_scopes"].as_array().unwrap().len()), (&json!(true), &json!(false), 2));
    preview["reservation_digest"].as_str().unwrap().to_owned()
}

async fn verify_lanes_unknown_and_atomic_scope_preservation(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, (att_a, tok_a, digest_before): (&str, &str, &str),
) {
    verify_unknown_and_aggregate_lanes(env, mcp_a).await;
    verify_directories_and_atomic_preservation(env, mcp_a, mcp_b, (att_a, tok_a, digest_before)).await;
}

async fn verify_unknown_and_aggregate_lanes(env: &Pass33Env, mcp_a: &mut Mcp) {
    let unk = env.ok(mcp_a, "work_reservations_preview", json!({
        "project_id": PROJECT,
        "proposals": [{"task_id": TASK_A2}, {"task_id": TASK_A3, "file_scopes": []}]
    })).await;
    assert_eq!((&unk["combinations_status"], unk["unknown_scopes"].as_array().unwrap().len(), unk["safe_pairs"].as_array().unwrap().is_empty()), (&json!("unknown_scope"), 2, true));

    let lane_agg = env.ok(mcp_a, "work_reservations_preview", json!({
        "project_id": PROJECT,
        "proposals": [
            {"task_id": TASK_A2, "file_scopes": [{"path": "/src/a2.rs", "access": "write"}], "lane_scopes": [{"lane_id": "test", "units": 1}]},
            {"task_id": TASK_A3, "file_scopes": [{"path": "/src/a3.rs", "access": "write"}], "lane_scopes": [{"lane_id": "test", "units": 1}]}
        ]
    })).await;
    let has_test_lane = lane_agg["conflicts"].as_array().unwrap().iter().any(|c| c["kind"] == "lane_capacity_exceeded" && c["resource"]["lane_id"] == "test" && c["resource"]["active_used"] == 1);
    assert_eq!((&lane_agg["combinations_status"], has_test_lane), (&json!("conflicts_found"), true));
}

async fn verify_directories_and_atomic_preservation(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, (att_a, tok_a, digest_before): (&str, &str, &str),
) {
    let dir_check = env.ok(mcp_a, "work_reservations_preview", json!({
        "project_id": PROJECT,
        "proposals": [
            {"task_id": TASK_A2, "file_scopes": [{"path": "/src/core", "access": "write"}]},
            {"task_id": TASK_A3, "file_scopes": [{"path": "/src/core2/engine.rs", "access": "write"}]}
        ]
    })).await;
    let has_dir = dir_check["conflicts"].as_array().unwrap().iter().any(|c| c["pair"][0] == TASK_A2);
    assert_eq!((has_dir, &dir_check["task_statuses"][1]["status"]), (true, &json!("confirmed_safe")));

    let (att_b, tok_b, _) = env.claim_ticket(mcp_b, PROJECT, TASK_A2, json!([]), json!([{"lane_id": "test", "units": 1}])).await;
    let adj_err = env.err(mcp_b, "work_scope_adjust", json!({
        "project_id": PROJECT, "attempt_id": att_b, "claim_token": tok_b,
        "file_scopes": [], "lane_scopes": [{"lane_id": "build", "units": 1}]
    })).await;
    let a3_rev = env.ok(mcp_b, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A3})).await["revision"].as_i64().unwrap();
    let claim_err = env.err(mcp_b, "work_claim", json!({
        "project_id": PROJECT, "task_id": TASK_A3, "phase": "implementation",
        "expected_revision": a3_rev, "file_scopes": [], "lane_scopes": [{"lane_id": "test", "units": 1}]
    })).await;
    assert_eq!((&adj_err["error"]["code"], &claim_err["error"]["code"]), (&json!("LANE_FULL"), &json!("LANE_FULL")));

    env.ok(mcp_a, "work_scope_adjust", json!({"project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a, "file_scopes": [], "lane_scopes": []})).await;
    let after = env.ok(mcp_a, "work_reservations_preview", json!({
        "project_id": PROJECT, "proposals": [{"task_id": TASK_A3, "file_scopes": [{"path": "/src/core/engine.rs", "access": "write"}]}]
    })).await;
    assert_ne!(digest_before, after["reservation_digest"].as_str().unwrap());
}
