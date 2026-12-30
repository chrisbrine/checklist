//! Executes parsed packaged examples from `context-reuse-examples.md` against live
//! PostgreSQL 19 + HTTPS MCP, validates against live `tools/list`, and reports cold vs warm bytes.

use super::{
    docs::{PackagedExample, find_example, load_context_reuse_examples, substitute_placeholders},
    live_deltas::measure_deltas,
    live_env::{LiveEnv, TASK_MAIN, TRIAGE_MAIN},
    live_visibility::{
        VisibilityIds, assert_warm_resume_visibility, assert_warm_visibility,
        seed_triage_and_visibility, verify_refetch_invalidation_rules,
    },
    offline_schema::validate_packaged_examples,
};
use crate::suite_pass40_cl730::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) struct Measurement {
    pub(crate) technique: &'static str,
    pub(crate) cold_calls: usize,
    pub(crate) cold_bytes: usize,
    pub(crate) warm_calls: usize,
    pub(crate) warm_bytes: usize,
}

impl Measurement {
    fn to_json(&self) -> Value {
        let saved = self.cold_bytes.saturating_sub(self.warm_bytes);
        let pct = if self.cold_bytes == 0 {
            0.0
        } else {
            (saved as f64 / self.cold_bytes as f64) * 100.0
        };
        json!({
            "technique": self.technique,
            "cold_calls": self.cold_calls,
            "cold_bytes": self.cold_bytes,
            "warm_calls": self.warm_calls,
            "warm_bytes": self.warm_bytes,
            "reduction_pct": (pct * 10.0).round() / 10.0
        })
    }
}

pub(crate) async fn run() {
    let env = LiveEnv::start().await;
    let mut worker = env.mcp(&env.worker);
    let mut reviewer = env.mcp(&env.reviewer);

    let examples = load_context_reuse_examples();
    let live_schemas = env.live_schemas(&mut worker).await;
    validate_packaged_examples(&examples, &live_schemas);

    let vis = seed_triage_and_visibility(&env, &mut worker, &mut reviewer).await;
    let mut rows = Vec::new();
    measure_project_resolve(&env, &mut worker, &examples, &mut rows).await;
    let (versions, task_cur) =
        measure_task_context(&env, &mut worker, &examples, &vis, &mut rows).await;
    measure_work_resume(&env, &mut worker, &examples, (&versions, &vis), &mut rows).await;
    measure_my_work(&env, &mut worker, &examples, &mut rows).await;
    measure_task_list(&env, &mut worker, &examples, &mut rows).await;
    measure_triage_list(&env, &mut worker, &examples, &mut rows).await;
    let triage_cur = measure_deltas(&env, &mut worker, &examples, &task_cur, &mut rows).await;
    verify_refetch_invalidation_rules(&env, &mut worker, &versions, &triage_cur, &task_cur).await;
    print_metrics_table(&rows);
}

fn version_vars(versions: &Value) -> BTreeMap<&str, &str> {
    BTreeMap::from([
        ("<proj>", PROJECT),
        ("EX-12", TASK_MAIN),
        ("<brief-ver>", versions["brief"].as_str().unwrap()),
        ("<pins-ver>", versions["pins"].as_str().unwrap()),
        ("<policy-ver>", versions["policy"].as_str().unwrap()),
    ])
}

async fn measure_project_resolve(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    rows: &mut Vec<Measurement>,
) {
    let resolve_ex = find_example(examples, "project_resolve", "scope", |_| true);
    let (_, full_b, _) = env
        .call_measured(worker, "project_resolve", json!({"detail_level": "full"}))
        .await;
    let (_, scope_b, _) = env
        .call_measured(worker, "project_resolve", resolve_ex.args.clone())
        .await;
    assert!(scope_b < full_b);
    rows.push(Measurement {
        technique: "project_resolve_scope",
        cold_calls: 1,
        cold_bytes: full_b,
        warm_calls: 1,
        warm_bytes: scope_b,
    });
}

async fn measure_task_context(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    vis: &VisibilityIds,
    rows: &mut Vec<Measurement>,
) -> (Value, String) {
    let base_vars = BTreeMap::from([("<proj>", PROJECT), ("EX-12", TASK_MAIN)]);
    let cold_ex = find_example(examples, "task_context", "cold named read", |v| {
        v.get("context_versions").is_none()
    });
    let cold_args = substitute_placeholders(&cold_ex.args, &base_vars);
    let (cold_ctx, cold_b, _) = env.call_measured(worker, "task_context", cold_args).await;
    let versions = cold_ctx["project"]["context_versions"].clone();
    let task_cur = cold_ctx["changes_continuation"]["cursor"]
        .as_str()
        .expect("task changes cursor")
        .to_owned();

    let warm_ex = find_example(examples, "task_context", "warm context_versions", |v| {
        v.get("context_versions").is_some()
    });
    let warm_args = substitute_placeholders(&warm_ex.args, &version_vars(&versions));
    let (warm_ctx, warm_b, _) = env.call_measured(worker, "task_context", warm_args).await;
    assert_warm_visibility(&warm_ctx, vis);
    assert!(warm_b * 2 < cold_b, "warm={warm_b} cold={cold_b}");
    rows.push(Measurement {
        technique: "task_context_versions",
        cold_calls: 1,
        cold_bytes: cold_b,
        warm_calls: 1,
        warm_bytes: warm_b,
    });
    (versions, task_cur)
}

async fn measure_work_resume(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    (versions, vis): (&Value, &VisibilityIds),
    rows: &mut Vec<Measurement>,
) {
    let resume_ex = find_example(examples, "work_resume", "warm resume", |_| true);
    let (_, cold_b, _) = env
        .call_measured(
            worker,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_MAIN}),
        )
        .await;
    let (warm, warm_b, _) = env
        .call_measured(
            worker,
            "work_resume",
            substitute_placeholders(&resume_ex.args, &version_vars(versions)),
        )
        .await;
    assert_warm_resume_visibility(&warm, vis);
    assert!(
        warm_b < cold_b && cold_b - warm_b >= 5_000,
        "work_resume warm={warm_b} cold={cold_b}"
    );
    rows.push(Measurement {
        technique: "work_resume_versions",
        cold_calls: 1,
        cold_bytes: cold_b,
        warm_calls: 1,
        warm_bytes: warm_b,
    });
}

async fn measure_my_work(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    rows: &mut Vec<Measurement>,
) {
    let vars = BTreeMap::from([("<proj>", PROJECT)]);
    let mw_ex = find_example(examples, "my_work", "scoped", |_| true);
    let (_, broad_b, _) = env
        .call_measured(worker, "my_work", json!({"include_suggestions": true}))
        .await;
    let (scoped, scoped_b, _) = env
        .call_measured(
            worker,
            "my_work",
            substitute_placeholders(&mw_ex.args, &vars),
        )
        .await;
    assert!(
        scoped["eligible_suggestions"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(scoped_b < broad_b);
    rows.push(Measurement {
        technique: "my_work_scoped",
        cold_calls: 1,
        cold_bytes: broad_b,
        warm_calls: 1,
        warm_bytes: scoped_b,
    });
}

async fn measure_task_list(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    rows: &mut Vec<Measurement>,
) {
    let vars = BTreeMap::from([("<proj>", PROJECT), ("EX-T4", TRIAGE_MAIN)]);
    let tl_ex = find_example(examples, "task_list", "selected fields", |v| {
        v.get("triage_id").is_some()
    });
    let (_, full_b, _) = env
        .call_measured(
            worker,
            "task_list",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN, "detail_level": "full", "limit": 25}),
        )
        .await;
    let (sel, sel_b, _) = env
        .call_measured(
            worker,
            "task_list",
            substitute_placeholders(&tl_ex.args, &vars),
        )
        .await;
    let row0 = sel["tasks"][0].as_object().expect("task row");
    assert_eq!(
        row0.len(),
        6,
        "expected id,key,revision + 3 fields: {row0:?}"
    );
    assert!(sel_b * 2 < full_b, "task_list sel={sel_b} full={full_b}");
    rows.push(Measurement {
        technique: "task_list_fields",
        cold_calls: 1,
        cold_bytes: full_b,
        warm_calls: 1,
        warm_bytes: sel_b,
    });
}

async fn measure_triage_list(
    env: &LiveEnv,
    worker: &mut Mcp,
    examples: &[PackagedExample],
    rows: &mut Vec<Measurement>,
) {
    let vars = BTreeMap::from([("<proj>", PROJECT)]);
    let tr_ex = find_example(examples, "triage_list", "unarchived", |_| true);
    let (all, all_b, _) = env
        .call_measured(
            worker,
            "triage_list",
            json!({"project_id": PROJECT, "include_archived": true}),
        )
        .await;
    let (active, active_b, _) = env
        .call_measured(
            worker,
            "triage_list",
            substitute_placeholders(&tr_ex.args, &vars),
        )
        .await;
    assert_eq!(all["groups"].as_array().unwrap().len(), 163);
    assert_eq!(active["groups"].as_array().unwrap().len(), 4);
    assert!(
        active_b * 10 < all_b,
        "triage_list active={active_b} all={all_b}"
    );
    rows.push(Measurement {
        technique: "triage_list_unarchived",
        cold_calls: 1,
        cold_bytes: all_b,
        warm_calls: 1,
        warm_bytes: active_b,
    });
}

fn print_metrics_table(rows: &[Measurement]) {
    let cold_total: usize = rows.iter().map(|r| r.cold_bytes).sum();
    let warm_total: usize = rows.iter().map(|r| r.warm_bytes).sum();
    let cold_calls: usize = rows.iter().map(|r| r.cold_calls).sum();
    let warm_calls: usize = rows.iter().map(|r| r.warm_calls).sum();
    let table: Vec<Value> = rows.iter().map(Measurement::to_json).collect();
    println!(
        "CL730_LIVE_METRICS {}",
        json!({
            "rows": table,
            "totals": {
                "cold_calls": cold_calls,
                "cold_bytes": cold_total,
                "warm_calls": warm_calls,
                "warm_bytes": warm_total,
                "reduction_pct": (((cold_total - warm_total) as f64 / cold_total as f64) * 1000.0).round() / 10.0
            }
        })
    );
}
