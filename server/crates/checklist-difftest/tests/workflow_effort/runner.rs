use super::{
    aggregate::aggregate_report,
    board::{TemplateBoard, build_metadata, end_seeded_orchestration, read_task_revisions},
    client::AgentClient,
    coord_flows,
    discovery::measure_role_discovery,
    metrics::{BaselineReport, RunRecord},
    review_flows,
    server::HarnessServer,
    triage_flows, worker_flows,
};
use sqlx::{PgPool, postgres::PgConnectOptions};

pub(super) async fn execute_baseline(
    endpoint: PgConnectOptions,
    warmup_runs: usize,
    measured_runs: usize,
) -> BaselineReport {
    assert!(measured_runs >= 1, "at least one measured run required");
    let template = TemplateBoard::build(endpoint).await;
    for _ in 0..warmup_runs {
        let _ = execute_one_run(&template).await;
    }
    let mut server_version = String::new();
    let mut runs = Vec::with_capacity(measured_runs);
    for _ in 0..measured_runs {
        let (ver, record) = execute_one_run(&template).await;
        server_version = ver;
        runs.push(record);
    }
    let metadata = build_metadata(
        server_version,
        template.postgres_version.clone(),
        warmup_runs,
        measured_runs,
    );
    let scenario_inputs = template.scenario_inputs.clone();
    template.cleanup().await;
    aggregate_report(metadata, scenario_inputs, &runs)
}

async fn execute_one_run(template: &TemplateBoard) -> (String, RunRecord) {
    let (run_db, pool, store) = template.clone_run_db().await;
    let harness = HarnessServer::start(pool.clone(), store, template.identity).await;
    let mut worker_v1 = harness.agent_creds("worker", &template.worker_creds);
    let mut coord = harness.agent_creds("coordinator", &template.coord_creds);
    let mut reviewer = harness.agent_creds("reviewer", &template.reviewer_creds);

    let discovery = vec![
        measure_role_discovery(&mut worker_v1, &["worker"]).await,
        measure_role_discovery(&mut coord, &["worker", "orchestrator"]).await,
        measure_role_discovery(&mut reviewer, &["reviewer"]).await,
    ];
    drop(worker_v1);

    let worker_v2_creds = template.reenroll_worker(&harness.identity).await;
    let mut worker = harness.agent_creds("worker", &worker_v2_creds);
    worker.prime_catalog_unmeasured().await;

    let (server_version, workflows) =
        run_all_workflows(template, &pool, &mut coord, &mut worker, &mut reviewer).await;

    drop(worker);
    drop(coord);
    drop(reviewer);
    drop(harness);
    pool.close().await;
    template.drop_db(&run_db).await;

    (
        server_version,
        RunRecord {
            discovery,
            workflows,
        },
    )
}

async fn run_all_workflows(
    template: &TemplateBoard,
    pool: &PgPool,
    coord: &mut AgentClient,
    worker: &mut AgentClient,
    reviewer: &mut AgentClient,
) -> (String, Vec<super::metrics::WorkflowRun>) {
    let proj = &template.project_id;
    let wf_resume_worker =
        worker_flows::run_resume_worker(worker, proj, &template.ticket_ids[12]).await;
    let wf_resume_coord =
        coord_flows::run_resume_coordinator(coord, proj, &template.active_triage_id).await;
    let (claim, server_version, wf_pickup_clean) =
        worker_flows::run_pickup_clean(worker, proj, &template.ticket_ids[0]).await;
    let wf_pickup_retry =
        worker_flows::run_pickup_conflict_retry(worker, proj, &template.ticket_ids[1]).await;
    let wf_ticket_create = coord_flows::run_ticket_creation(coord, proj, &template.epics[0]).await;
    let wf_msg_reply =
        coord_flows::run_message_and_reply(coord, worker, proj, &claim.task_id).await;

    end_seeded_orchestration(pool, proj, &template.active_triage_id).await;
    let batch_tasks = read_task_revisions(
        pool,
        proj,
        [
            template.ticket_ids[2].as_str(),
            template.ticket_ids[3].as_str(),
            template.ticket_ids[4].as_str(),
        ],
    )
    .await;
    let wf_triage = triage_flows::run_triage_planning(coord, proj, &batch_tasks).await;
    let (submitted, wf_submit) = worker_flows::run_submission(worker, proj, &claim).await;
    let wf_review = review_flows::run_review(reviewer, proj, &submitted).await;

    (
        server_version,
        vec![
            wf_pickup_clean,
            wf_pickup_retry,
            wf_resume_worker,
            wf_resume_coord,
            wf_ticket_create,
            wf_msg_reply,
            wf_triage,
            wf_submit,
            wf_review,
        ],
    )
}
