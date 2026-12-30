//! Acceptance [2]: default unarchived `triage_list` (4 active vs 159 archived),
//! historical Triage lookup, assigned-work `my_work` avoiding unrelated suggestions,
//! explicit queue & cross-project discovery, and cold vs warm MCP client measurements.

use super::env::{Cl719Env, TASK_OTHER, TASK_PLANNED, TASK_WORK, TRIAGE_ACTIVE, TRIAGE_ARCHIVED};
use crate::suite_pass39_cl719::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

const OFFLOAD_10K: usize = 10 * 1024;
const OFFLOAD_16K: usize = 16 * 1024;

struct StartupSummary {
    calls: usize,
    payload_bytes: usize,
    rpc_bytes: usize,
    offloads_10k: usize,
    offloads_16k: usize,
}

impl StartupSummary {
    fn record(&mut self, data_bytes: usize, rpc_bytes: usize) {
        self.calls += 1;
        self.payload_bytes += data_bytes;
        self.rpc_bytes += rpc_bytes;
        if data_bytes > OFFLOAD_10K {
            self.offloads_10k += 1;
        }
        if data_bytes > OFFLOAD_16K {
            self.offloads_16k += 1;
        }
    }

    fn as_json(&self, label: &str) -> Value {
        json!({
            "scenario": label,
            "calls": self.calls,
            "payload_bytes": self.payload_bytes,
            "rpc_bytes": self.rpc_bytes,
            "offloads_over_10k": self.offloads_10k,
            "offloads_over_16k": self.offloads_16k
        })
    }
}

pub(super) async fn run() {
    let env = Cl719Env::new().await;
    let mut mcp = env.mcp(&env.folder_worker);
    seed_assigned_work(&env, &mut mcp).await;
    verify_triage_list_defaults_and_history(&env, &mut mcp).await;
    verify_my_work_assigned_and_queue(&env, &mut mcp).await;
    verify_my_work_cross_project(&env, &mut mcp).await;
    measure_cold_and_warm_startup(&env, &mut mcp).await;
}

async fn seed_assigned_work(env: &Cl719Env, mcp: &mut Mcp) {
    sqlx::query(
        "UPDATE checklist.tickets SET assigned_session_id=$2 WHERE project_id=$1 AND id=$3",
    )
    .bind(PROJECT)
    .bind(&env.folder_worker.issuer_id)
    .bind(TASK_PLANNED)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    env.ok(mcp, "triage_orchestrate", json!({"project_id": PROJECT, "triage_id": TRIAGE_ACTIVE, "action": "start", "expected_revision": 1})).await;
    let claim = env
        .ok(mcp, "work_claim", json!({"project_id": PROJECT, "task_id": TASK_WORK, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}))
        .await;
    env.ok(mcp, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": claim["data"]["id"], "claim_token": claim["data"]["claim_token"], "progress": "Assigned work active"})).await;
}

async fn verify_triage_list_defaults_and_history(env: &Cl719Env, mcp: &mut Mcp) {
    let default_list = env
        .ok(mcp, "triage_list", json!({"project_id": PROJECT}))
        .await;
    let groups = default_list["groups"].as_array().unwrap();
    assert_eq!(
        groups.len(),
        4,
        "default triage_list must omit 159 archived groups: {default_list}"
    );
    assert!(groups.iter().all(|g| g["archived"] == false));

    let all_list = env
        .ok(
            mcp,
            "triage_list",
            json!({"project_id": PROJECT, "include_archived": true}),
        )
        .await;
    assert_eq!(all_list["groups"].as_array().unwrap().len(), 163);

    let by_id = env
        .ok(
            mcp,
            "triage_list",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_ARCHIVED}),
        )
        .await;
    assert_eq!(by_id["groups"].as_array().unwrap().len(), 1, "{by_id}");
    assert_eq!(by_id["groups"][0]["archived"], true);

    let by_key = env
        .ok(
            mcp,
            "triage_list",
            json!({"project_id": PROJECT, "key": "CL719-T10"}),
        )
        .await;
    assert_eq!(by_key["groups"][0]["id"], TRIAGE_ARCHIVED, "{by_key}");
}

async fn verify_my_work_assigned_and_queue(env: &Cl719Env, mcp: &mut Mcp) {
    // Named / assigned work in selected project avoids unrelated suggestions & archived Triages.
    let assigned = env.ok(mcp, "my_work", json!({"project_id": PROJECT})).await;
    assert_eq!(assigned["scope"]["include_suggestions"], false);
    assert_eq!(assigned["scope"]["project_count"], 1);
    assert_eq!(assigned["active_claims"].as_array().unwrap().len(), 1);
    assert_eq!(assigned["planned_assignments"].as_array().unwrap().len(), 1);
    assert_eq!(assigned["coordination"].as_array().unwrap().len(), 1);
    assert!(
        assigned["eligible_suggestions"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Opt-in queue discovery returns ready unclaimed suggestions in selected project.
    let queue = env
        .ok(
            mcp,
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": true, "limit": 10}),
        )
        .await;
    assert_eq!(queue["scope"]["include_suggestions"], true);
    assert_eq!(
        queue["eligible_suggestions"]["items"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
    assert_eq!(queue["eligible_suggestions"]["has_more"], true);
}

async fn verify_my_work_cross_project(env: &Cl719Env, mcp: &mut Mcp) {
    // Opt-in cross-project discovery (project_id omitted) spans both authorized projects.
    let cross = env
        .ok(
            mcp,
            "my_work",
            json!({"include_suggestions": true, "limit": 50}),
        )
        .await;
    assert_eq!(cross["scope"]["explicit_scope"], false);
    assert_eq!(cross["scope"]["project_count"], 2);
    assert!(
        cross["eligible_suggestions"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["task_id"] == TASK_OTHER)
    );
}

async fn run_sequence(
    env: &Cl719Env,
    mcp: &mut Mcp,
    calls: &[(&str, Value)],
) -> (StartupSummary, Value) {
    let mut summary = StartupSummary {
        calls: 0,
        payload_bytes: 0,
        rpc_bytes: 0,
        offloads_10k: 0,
        offloads_16k: 0,
    };
    let mut last = Value::Null;
    for (tool, args) in calls {
        let (data, data_b, rpc_b) = env.call_measured(mcp, tool, args.clone()).await;
        summary.record(data_b, rpc_b);
        last = data;
    }
    (summary, last)
}

fn startup_calls(broad: bool, versions: Option<&Value>) -> Vec<(&'static str, Value)> {
    let mut ctx_args = json!({"project_id": PROJECT, "task_id": TASK_WORK});
    if let Some(v) = versions {
        ctx_args["context_versions"] = v.clone();
    }
    let mut calls = vec![
        (
            "project_resolve",
            if broad {
                json!({"detail_level": "full"})
            } else {
                json!({})
            },
        ),
        (
            "my_work",
            if broad {
                json!({"include_suggestions": true})
            } else {
                json!({"project_id": PROJECT})
            },
        ),
        (
            "triage_list",
            if broad {
                json!({"project_id": PROJECT, "include_archived": true})
            } else {
                json!({"project_id": PROJECT})
            },
        ),
        ("task_context", ctx_args.clone()),
    ];
    if broad || versions.is_some() {
        calls.push(("work_resume", ctx_args));
    }
    calls
}

async fn measure_cold_and_warm_startup(env: &Cl719Env, mcp: &mut Mcp) {
    let (legacy, _) = run_sequence(env, mcp, &startup_calls(true, None)).await;
    let (cold, ctx) = run_sequence(env, mcp, &startup_calls(false, None)).await;
    let versions = ctx["project"]["context_versions"].clone();
    let (warm, _) = run_sequence(env, mcp, &startup_calls(false, Some(&versions))).await;
    assert!(
        cold.payload_bytes * 2 < legacy.payload_bytes
            && warm.payload_bytes * 5 < legacy.payload_bytes,
        "legacy={} cold={} warm={}",
        legacy.payload_bytes,
        cold.payload_bytes,
        warm.payload_bytes
    );
    assert_eq!((warm.offloads_10k, warm.offloads_16k), (0, 0));
    println!(
        "CL719_E2E_METRICS {}",
        json!({
            "legacy_broad_cold": legacy.as_json("legacy_broad_cold"),
            "cl719_lightweight_cold": cold.as_json("cl719_lightweight_cold"),
            "cl719_lightweight_warm": warm.as_json("cl719_lightweight_warm")
        })
    );
}
