use super::{
    client::AgentClient,
    metrics::{StepSample, WorkflowRun},
    seed_tickets::add_triage_member_step,
};
use serde_json::{Value, json};

pub(super) async fn run_triage_planning(
    coord: &mut AgentClient,
    project_id: &str,
    queued_tasks: &[(&str, i64); 3],
) -> WorkflowRun {
    let mut steps = Vec::new();
    let (triage_id, rev) =
        create_and_populate_triage(coord, project_id, queued_tasks, &mut steps).await;
    let started_rev = start_and_batch_triage(
        coord,
        project_id,
        (&triage_id, rev),
        queued_tasks,
        &mut steps,
    )
    .await;
    checkpoint_and_finish_triage(coord, project_id, &triage_id, started_rev, &mut steps).await;
    WorkflowRun {
        id: "triage_planning".to_owned(),
        group: "triage_planning".to_owned(),
        primary_role: "coordinator".to_owned(),
        steps,
    }
}

async fn create_and_populate_triage(
    coord: &mut AgentClient,
    project_id: &str,
    queued_tasks: &[(&str, i64); 3],
    steps: &mut Vec<StepSample>,
) -> (String, i64) {
    let (_, s1) = coord
        .call_tool(
            "triage_list",
            "triage_list",
            json!({"project_id": project_id}),
        )
        .await;
    steps.push(s1);
    let (created, s2) = coord
        .call_tool(
            "triage_create",
            "triage_create",
            json!({
                "project_id": project_id,
                "name": "Synthetic Planned Batch Triage",
                "purpose": "Baseline triage planning and batch claim workflow.",
            }),
        )
        .await;
    let triage_id = created["data"]["id"]
        .as_str()
        .expect("triage id")
        .to_owned();
    let mut rev = created["data"]["revision"].as_i64().expect("triage rev");
    steps.push(s2);
    for (idx, (task_id, _)) in queued_tasks.iter().enumerate() {
        let step_name = format!("group_membership_add_{}", idx + 1);
        let sample;
        (rev, sample) =
            add_triage_member_step(coord, &step_name, (project_id, &triage_id, task_id), rev).await;
        steps.push(sample);
    }
    (triage_id, rev)
}

async fn start_and_batch_triage(
    coord: &mut AgentClient,
    project_id: &str,
    (triage_id, rev): (&str, i64),
    queued_tasks: &[(&str, i64); 3],
    steps: &mut Vec<StepSample>,
) -> i64 {
    let (started, s_start) = coord
        .call_tool(
            "triage_orchestrate_start",
            "triage_orchestrate",
            json!({
                "project_id": project_id, "action": "start",
                "triage_id": triage_id, "expected_revision": rev,
                "progress": "Starting synthetic planned triage.",
            }),
        )
        .await;
    let triage_rev = started["data"]["revision"].as_i64().unwrap_or(rev + 1);
    steps.push(s_start);

    let task_entries: Vec<Value> = queued_tasks
        .iter()
        .map(|(id, r)| json!({"task_id": id, "expected_revision": r}))
        .collect();
    let (prep, s_prep) = coord
        .call_tool(
            "batch_prepare",
            "batch_prepare",
            json!({
                "project_id": project_id, "triage_id": triage_id,
                "expected_revision": triage_rev, "phase": "implementation", "tasks": task_entries,
            }),
        )
        .await;
    steps.push(s_prep);
    let batch = &prep["data"];
    let (_, s_claim) = coord
        .call_tool(
            "batch_claim",
            "batch_claim",
            json!({
                "project_id": project_id, "batch_id": batch["id"],
                "expected_revision": batch["revision"],
                "policy_revision": batch["policy_revision"],
            }),
        )
        .await;
    steps.push(s_claim);
    triage_rev
}

async fn checkpoint_and_finish_triage(
    coord: &mut AgentClient,
    project_id: &str,
    triage_id: &str,
    triage_rev: i64,
    steps: &mut Vec<StepSample>,
) {
    let (ckpt, s_ckpt) = coord
        .call_tool(
            "triage_orchestrate_checkpoint",
            "triage_orchestrate",
            json!({
                "project_id": project_id, "action": "checkpoint",
                "triage_id": triage_id, "expected_revision": triage_rev,
                "progress": "Batch claimed; recording synthetic orchestration checkpoint.",
            }),
        )
        .await;
    let next_rev = ckpt["data"]["revision"].as_i64().unwrap_or(triage_rev + 1);
    steps.push(s_ckpt);
    let (_, s_finish) = coord
        .call_tool(
            "triage_orchestrate_finish",
            "triage_orchestrate",
            json!({
                "project_id": project_id, "action": "finish",
                "triage_id": triage_id, "expected_revision": next_rev,
                "progress": "Synthetic triage planning pass complete.",
            }),
        )
        .await;
    steps.push(s_finish);
}
