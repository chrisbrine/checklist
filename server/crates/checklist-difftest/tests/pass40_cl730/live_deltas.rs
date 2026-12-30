//! Cursor-based changed-member and event-delta measurements for CL-730.

use super::{
    docs::{PackagedExample, find_example, substitute_placeholders},
    live_env::{LiveEnv, TASK_MAIN, TASK_SECOND, TRIAGE_MAIN},
    live_metrics::Measurement,
};
use crate::suite_pass40_cl730::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::json;
use std::collections::BTreeMap;

pub(crate) async fn measure_deltas(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    task_cur: &str,
    rows: &mut Vec<Measurement>,
) -> String {
    let base_vars = BTreeMap::from([("<proj>", PROJECT), ("EX-T4", TRIAGE_MAIN)]);
    let ov_base = find_example(examples, "triage_overview", "baseline", |v| {
        v.get("since_cursor").is_none()
    });
    let (ov_cold, ov_cold_b, _) = env
        .call_measured(
            worker,
            "triage_overview",
            substitute_placeholders(&ov_base.args, &base_vars),
        )
        .await;
    let snap_cur = ov_cold["snapshot_cursor"]
        .as_str()
        .expect("snapshot_cursor");
    let tr_resume = env
        .ok(
            worker,
            "work_resume",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN}),
        )
        .await;
    let tr_ch_cur = tr_resume["changes_continuation"]["cursor"]
        .as_str()
        .expect("triage changes cursor");
    mutate_one_member_and_main(env, worker).await;
    measure_overview_delta(env, worker, examples, (snap_cur, ov_cold_b), rows).await;
    measure_changes_delta(env, worker, examples, (task_cur, tr_ch_cur), rows).await;
    snap_cur.to_owned()
}

async fn mutate_one_member_and_main(env: &LiveEnv, worker: &mut Mcp) {
    let c2 = env
        .ok(
            worker,
            "work_claim",
            json!({"project_id": PROJECT, "task_id": TASK_SECOND, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}),
        )
        .await["data"]
        .clone();
    env.ok(
        worker,
        "work_checkpoint",
        json!({"project_id": PROJECT, "attempt_id": c2["id"], "claim_token": c2["claim_token"], "progress": "Single member changed"}),
    )
    .await;
    let main_rev = env
        .ok(
            worker,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_MAIN}),
        )
        .await["revision"]
        .as_i64()
        .unwrap();
    env.ok(
        worker,
        "task_edit",
        json!({"project_id": PROJECT, "task_id": TASK_MAIN, "expected_revision": main_rev, "patch": {"priority": "urgent"}}),
    )
    .await;
}

async fn measure_overview_delta(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    (snap_cur, ov_cold_b): (&str, usize),
    rows: &mut Vec<Measurement>,
) {
    let ov_delta_ex = find_example(examples, "triage_overview", "changed_only", |v| {
        v["changed_only"] == true
    });
    let vars = BTreeMap::from([
        ("<proj>", PROJECT),
        ("EX-T4", TRIAGE_MAIN),
        ("<snapshot-cursor>", snap_cur),
    ]);
    let (ov_warm, ov_warm_b, _) = env
        .call_measured(
            worker,
            "triage_overview",
            substitute_placeholders(&ov_delta_ex.args, &vars),
        )
        .await;
    let changed = ov_warm["members"].as_array().unwrap().len();
    assert!((1..=2).contains(&changed), "{ov_warm}");
    assert!(ov_warm_b < ov_cold_b);
    rows.push(Measurement {
        technique: "triage_overview_changed_only",
        cold_calls: 1,
        cold_bytes: ov_cold_b,
        warm_calls: 1,
        warm_bytes: ov_warm_b,
    });
}

async fn measure_changes_delta(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    (task_cur, tr_ch_cur): (&str, &str),
    rows: &mut Vec<Measurement>,
) {
    let hist_ex = find_example(examples, "history_list", "explicit history", |_| true);
    let ch_task_ex = find_example(examples, "changes_list", "task last_resume", |v| {
        v["start_from"] == "last_resume"
    });
    let task_vars = BTreeMap::from([
        ("<proj>", PROJECT),
        ("EX-12", TASK_MAIN),
        ("<changes-cursor>", task_cur),
    ]);
    let (hist_full, _, _) = env
        .call_measured(
            worker,
            "history_list",
            substitute_placeholders(&hist_ex.args, &task_vars),
        )
        .await;
    assert!(!hist_full["events"].as_array().unwrap().is_empty());
    let (ch_hist, ch_hist_b, _) = env
        .call_measured(
            worker,
            "changes_list",
            json!({"project_id": PROJECT, "task_id": TASK_MAIN, "start_from": "beginning_of_history", "limit": 50}),
        )
        .await;
    let (ch_task, ch_task_b, _) = env
        .call_measured(
            worker,
            "changes_list",
            substitute_placeholders(&ch_task_ex.args, &task_vars),
        )
        .await;
    let hist_count = ch_hist["count"].as_u64().unwrap();
    let delta_count = ch_task["count"].as_u64().unwrap();
    assert!(
        delta_count >= 1 && delta_count < hist_count,
        "delta_count={delta_count} hist_count={hist_count}"
    );
    assert!(
        ch_task_b < ch_hist_b,
        "changes_list delta={ch_task_b} full_history={ch_hist_b}"
    );
    verify_triage_changes_cursor(env, worker, examples, tr_ch_cur).await;
    rows.push(Measurement {
        technique: "changes_list_cursor_delta",
        cold_calls: 1,
        cold_bytes: ch_hist_b,
        warm_calls: 1,
        warm_bytes: ch_task_b,
    });
}

async fn verify_triage_changes_cursor(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    tr_ch_cur: &str,
) {
    let ch_triage_ex = find_example(examples, "changes_list", "triage cursor", |v| {
        v.get("triage_id").is_some()
    });
    let vars = BTreeMap::from([
        ("<proj>", PROJECT),
        ("EX-T4", TRIAGE_MAIN),
        ("<changes-cursor>", tr_ch_cur),
    ]);
    let (ch_tr, _, _) = env
        .call_measured(
            worker,
            "changes_list",
            substitute_placeholders(&ch_triage_ex.args, &vars),
        )
        .await;
    assert!(ch_tr["count"].as_u64().unwrap() >= 1, "{ch_tr}");
}
