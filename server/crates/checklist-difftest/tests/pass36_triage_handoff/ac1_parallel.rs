//! AC 1 (parallel & reservations): Prove `triage_parallel_suggest` agrees with
//! `work_reservations_preview` and actual signed `work_claim` reservations/conflicts.

use super::bootstrap::{TASK_T1, TASK_T2, TASK_T3, TASK_T4, TASK_T5, TRIAGE_MAIN};
use super::env::{Env, PROJECT, Value, find_task_row, json};
use checklist_domain::authority::Access;

pub(crate) struct ClaimedState {
    pub(crate) t1_claim: (String, String),
    pub(crate) t2_claim: (String, String),
    pub(crate) t4_claim: (String, String),
}

pub(crate) async fn run(env: &Env) -> ClaimedState {
    setup_triage_and_prereqs(env).await;
    let proposals = proposed_scopes();
    verify_pre_claim_agreement(env, &proposals).await;
    let (t1_claim, t2_claim) = claim_parallel_wave_and_verify_conflict(env).await;
    verify_post_claim_agreement(env, &proposals, &t2_claim.0).await;
    let t4_claim = claim_waiting_ticket_and_verify_prereq_block(env).await;
    ClaimedState {
        t1_claim,
        t2_claim,
        t4_claim,
    }
}

async fn setup_triage_and_prereqs(env: &Env) {
    let coord_a = &env.team.coord_a;
    env.ok(
        coord_a,
        "triage_orchestrate",
        json!({
            "project_id": PROJECT, "triage_id": TRIAGE_MAIN,
            "action": "start", "expected_revision": 1
        }),
    )
    .await;
    for tid in [TASK_T1, TASK_T2, TASK_T3, TASK_T4, TASK_T5] {
        env.add_to_triage(coord_a, TRIAGE_MAIN, tid).await;
    }
    env.link_prereq(coord_a, TASK_T5, TASK_T1, true).await;
    env.link_prereq(coord_a, TASK_T5, TASK_T2, true).await;
}

fn proposed_scopes() -> Value {
    json!([
        {
            "task_id": TASK_T1,
            "file_scopes": [
                {"path": "/approved/src/alpha.rs", "access": "write"},
                {"path": "/approved/src/common.rs", "access": "read"}
            ],
            "lane_scopes": [{"lane_id": "test", "units": 1}]
        },
        {
            "task_id": TASK_T2,
            "file_scopes": [{"path": "/approved/src/shared.rs", "access": "write"}],
            "lane_scopes": [{"lane_id": "build", "units": 1}]
        },
        {
            "task_id": TASK_T3,
            "file_scopes": [
                {"path": "/approved/src/shared.rs", "access": "write"},
                {"path": "/approved/src/common.rs", "access": "read"}
            ]
        },
        {
            "task_id": TASK_T4,
            "file_scopes": [{"path": "/approved/src/waiter.rs", "access": "write"}]
        }
    ])
}

async fn verify_pre_claim_agreement(env: &Env, proposals: &Value) {
    let coord_a = &env.team.coord_a;
    let preview = env
        .ok(
            coord_a,
            "work_reservations_preview",
            json!({"project_id": PROJECT, "proposals": proposals}),
        )
        .await;
    let suggest = env
        .ok(
            coord_a,
            "triage_parallel_suggest",
            json!({
                "project_id": PROJECT, "triage_id": TRIAGE_MAIN,
                "proposed_scopes": proposals, "max_parallel": 4
            }),
        )
        .await;
    assert_pre_claim_preview(&preview);
    assert_pre_claim_suggest(&suggest, preview["reservation_digest"].as_str().unwrap());
}

fn assert_pre_claim_preview(preview: &Value) {
    assert_eq!(preview["preview_only"], true);
    assert_eq!(preview["grants_authority"], false);
    assert_eq!(preview["combinations_status"], "conflicts_found");
    let conflicts = preview["conflicts"].as_array().unwrap();
    assert!(
        conflicts.iter().any(|c| {
            c["kind"] == "file_write_overlap"
                && c["resource"]["path_a"] == "/approved/src/shared.rs"
                && pair_matches(&c["pair"], TASK_T2, TASK_T3)
        }),
        "expected T2/T3 write overlap: {preview}"
    );
    let read_ok = preview["read_sharing"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["resource"]["path_a"] == "/approved/src/common.rs");
    assert!(
        read_ok,
        "expected T1/T3 read sharing on common.rs: {preview}"
    );
    let t1_status = find_task_row(&preview["task_statuses"], TASK_T1);
    let t4_status = find_task_row(&preview["task_statuses"], TASK_T4);
    assert_eq!(t1_status["status"], "confirmed_safe");
    assert_eq!(t4_status["status"], "confirmed_safe");
}

fn assert_pre_claim_suggest(suggest: &Value, preview_digest: &str) {
    assert_eq!(suggest["read_only"], true);
    assert_eq!(suggest["grants_authority"], false);
    assert_eq!(suggest["claims_created"], 0);
    assert_eq!(suggest["reservation_digest"], preview_digest);
    assert!(has_task(&suggest["blocked_pickup"], TASK_T5), "{suggest}");
    let groups = suggest["suggested_groups"].as_array().unwrap();
    assert!(
        groups.len() >= 2,
        "T2 and T3 must split into waves: {suggest}"
    );
    for g in groups {
        let ids = member_ids(g);
        assert!(
            !(ids.contains(&TASK_T2) && ids.contains(&TASK_T3)),
            "conflicting T2 and T3 must never share a wave: {g}"
        );
    }
    let w1 = member_ids(&groups[0]);
    assert!(w1.contains(&TASK_T1) && w1.contains(&TASK_T2), "{groups:?}");
    assert_eq!(groups[0]["confirmed_conflict_free"], true);
}

async fn claim_parallel_wave_and_verify_conflict(
    env: &Env,
) -> ((String, String), (String, String)) {
    let t1_claim = env
        .scoped_claim_ok(
            &env.team.worker_a,
            TASK_T1,
            &[
                ("src/alpha.rs", Access::Write),
                ("src/common.rs", Access::Read),
            ],
            json!([{"lane_id": "test", "units": 1}]),
        )
        .await;
    let t2_claim = env
        .scoped_claim_ok(
            &env.team.worker_b,
            TASK_T2,
            &[("src/shared.rs", Access::Write)],
            json!([{"lane_id": "build", "units": 1}]),
        )
        .await;
    let conflict = env
        .scoped_claim_err_code(
            &env.team.worker_c,
            TASK_T3,
            &[
                ("src/shared.rs", Access::Write),
                ("src/common.rs", Access::Read),
            ],
            json!([]),
        )
        .await;
    assert_eq!(
        conflict, "SCOPE_CONFLICT",
        "real claim must reject T3 overlap with T2"
    );
    let t3 = env
        .ok(
            &env.team.coord_a,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_T3}),
        )
        .await;
    assert!(
        t3["active_attempt_id"].is_null(),
        "refused claim leaves T3 unclaimed"
    );
    (t1_claim, t2_claim)
}

async fn verify_post_claim_agreement(env: &Env, proposals: &Value, t2_attempt: &str) {
    let coord_a = &env.team.coord_a;
    let post_prev = env
        .ok(
            coord_a,
            "work_reservations_preview",
            json!({
                "project_id": PROJECT,
                "proposals": [proposals[2].clone(), proposals[3].clone()]
            }),
        )
        .await;
    let active_hit = post_prev["conflicts"].as_array().unwrap().iter().any(|c| {
        c["source"] == "active_reservation"
            && c["kind"] == "file_write_overlap"
            && c["pair"][0] == TASK_T3
            && c["holder"]["attempt_id"] == t2_attempt
    });
    assert!(
        active_hit,
        "post-claim preview must cite T2 active reservation: {post_prev}"
    );
    assert_eq!(
        find_task_row(&post_prev["task_statuses"], TASK_T4)["status"],
        "confirmed_safe"
    );

    let post_sug = env
        .ok(
            coord_a,
            "triage_parallel_suggest",
            json!({
                "project_id": PROJECT, "triage_id": TRIAGE_MAIN,
                "proposed_scopes": proposals, "max_parallel": 4
            }),
        )
        .await;
    let t3_excluded = post_sug["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["task_id"] == TASK_T3 && e["category"] == "active_resource_conflict");
    assert!(
        t3_excluded,
        "post-claim suggest must exclude T3 for active conflict: {post_sug}"
    );
    let w1 = member_ids(&post_sug["suggested_groups"][0]);
    assert!(
        w1.contains(&TASK_T4) && !w1.contains(&TASK_T3),
        "{post_sug}"
    );
}

async fn claim_waiting_ticket_and_verify_prereq_block(env: &Env) -> (String, String) {
    let t4_claim = env
        .scoped_claim_ok(
            &env.team.worker_c,
            TASK_T4,
            &[("src/waiter.rs", Access::Write)],
            json!([]),
        )
        .await;
    let t5 = env
        .ok(
            &env.team.worker_a,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_T5}),
        )
        .await;
    let dep_err = env
        .err_code(
            &env.team.worker_a,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": TASK_T5, "phase": "implementation",
                "expected_revision": t5["revision"]
            }),
        )
        .await;
    assert_eq!(dep_err, "DEPENDENCY_UNSATISFIED");
    t4_claim
}

fn pair_matches(pair: &Value, a: &str, b: &str) -> bool {
    (pair[0] == a && pair[1] == b) || (pair[0] == b && pair[1] == a)
}

fn has_task(arr: &Value, task_id: &str) -> bool {
    arr.as_array()
        .into_iter()
        .flatten()
        .any(|v| v["task_id"] == task_id)
}

fn member_ids(group: &Value) -> Vec<&str> {
    group["members"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["task_id"].as_str())
        .collect()
}
