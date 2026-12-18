use super::{
    aggregate::aggregate_report,
    board::{TemplateBoard, build_metadata, end_seeded_orchestration, read_task_revisions},
    client::AgentClient,
    discovery::measure_role_discovery,
    metrics::{BaselineReport, RunRecord, WorkflowRun},
    server::HarnessServer,
    v2_coord, v2_review, v2_worker,
};
use crate::identity_fixture::sign_command_as;
use checklist_domain::identity::encode_secret;
use reqwest::StatusCode;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgConnectOptions};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CorrectnessSummary {
    pub(super) lost_directions: u64,
    pub(super) duplicate_effects: u64,
    pub(super) stale_conflict_prevented: bool,
    pub(super) preflight_mutated_state: bool,
    pub(super) review_completed_to_done: bool,
    pub(super) all_steps_succeeded: bool,
}

impl CorrectnessSummary {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "lost_directions": self.lost_directions,
            "duplicate_effects": self.duplicate_effects,
            "stale_conflict_prevented": self.stale_conflict_prevented,
            "preflight_mutated_state": self.preflight_mutated_state,
            "review_completed_to_done": self.review_completed_to_done,
            "all_steps_succeeded": self.all_steps_succeeded,
        })
    }

    fn merge(&mut self, other: &Self) {
        self.lost_directions += other.lost_directions;
        self.duplicate_effects += other.duplicate_effects;
        self.stale_conflict_prevented &= other.stale_conflict_prevented;
        self.preflight_mutated_state |= other.preflight_mutated_state;
        self.review_completed_to_done &= other.review_completed_to_done;
        self.all_steps_succeeded &= other.all_steps_succeeded;
    }
}

pub(super) struct V2RunOutput {
    pub(super) report: BaselineReport,
    pub(super) correctness: CorrectnessSummary,
}

pub(super) async fn execute_v2(
    endpoint: PgConnectOptions,
    warmup_runs: usize,
    measured_runs: usize,
) -> V2RunOutput {
    assert!(measured_runs >= 1, "at least one measured run required");
    let template = TemplateBoard::build(endpoint).await;
    for _ in 0..warmup_runs {
        let _ = execute_one_v2_run(&template).await;
    }
    let (mut server_version, mut runs) = (String::new(), Vec::with_capacity(measured_runs));
    let mut correctness = CorrectnessSummary {
        lost_directions: 0,
        duplicate_effects: 0,
        stale_conflict_prevented: true,
        preflight_mutated_state: false,
        review_completed_to_done: true,
        all_steps_succeeded: true,
    };
    for _ in 0..measured_runs {
        let (ver, rec, checks) = execute_one_v2_run(&template).await;
        server_version = ver;
        runs.push(rec);
        correctness.merge(&checks);
    }
    let meta = build_metadata(
        server_version,
        template.postgres_version.clone(),
        warmup_runs,
        measured_runs,
    );
    let inputs = template.scenario_inputs.clone();
    template.cleanup().await;
    V2RunOutput {
        report: aggregate_report(meta, inputs, &runs),
        correctness,
    }
}

async fn execute_one_v2_run(template: &TemplateBoard) -> (String, RunRecord, CorrectnessSummary) {
    let (run_db, pool, store) = template.clone_run_db().await;
    let harness = HarnessServer::start(pool.clone(), store, template.identity).await;
    let mut w1 = harness.agent_creds("worker", &template.worker_creds);
    let mut coord = harness.agent_creds("coordinator", &template.coord_creds);
    let mut rev = harness.agent_creds("reviewer", &template.reviewer_creds);
    let discovery = vec![
        measure_role_discovery(&mut w1, &["worker"]).await,
        measure_role_discovery(&mut coord, &["worker", "orchestrator"]).await,
        measure_role_discovery(&mut rev, &["reviewer"]).await,
    ];
    drop(w1);
    let w2_creds = template.reenroll_worker(&harness.identity).await;
    let mut worker = harness.agent_creds("worker", &w2_creds);
    worker.prime_catalog_unmeasured().await;
    let (info, _) = worker.call_tool("ver", "service_info", json!({})).await;
    let ver = info["version"].as_str().unwrap_or("0.1.0").to_owned();
    let dir_id = send_owner_direction(template, &harness, &template.ticket_ids[12]).await;
    let (workflows, checks) = run_v2_workflows(
        template,
        &pool,
        &dir_id,
        (&mut coord, &mut worker, &mut rev),
    )
    .await;
    drop((worker, coord, rev, harness));
    pool.close().await;
    template.drop_db(&run_db).await;
    (
        ver,
        RunRecord {
            discovery,
            workflows,
        },
        checks,
    )
}

async fn run_v2_workflows(
    t: &TemplateBoard,
    pool: &PgPool,
    dir_id: &str,
    (coord, worker, rev): (&mut AgentClient, &mut AgentClient, &mut AgentClient),
) -> (Vec<WorkflowRun>, CorrectnessSummary) {
    let p = &t.project_id;
    let (lost_dirs, wf_rw) =
        v2_worker::run_resume_worker_v2(worker, p, &t.ticket_ids[12], dir_id).await;
    let wf_rc = v2_coord::run_resume_coordinator_v2(coord, p, &t.active_triage_id).await;
    let (claim, wf_pk) = v2_worker::run_pickup_clean_v2(worker, p, &t.ticket_ids[0]).await;
    let (stale_ok, wf_rt) =
        v2_worker::run_pickup_conflict_retry_v2(worker, p, &t.ticket_ids[1]).await;
    let wf_cr = v2_coord::run_ticket_creation_v2(coord, p, &t.epics[0]).await;
    let (m_dups, wf_mg) =
        v2_coord::run_message_and_reply_v2(pool, coord, worker, p, &claim.task_id).await;
    end_seeded_orchestration(pool, p, &t.active_triage_id).await;
    let ids = [
        t.ticket_ids[2].as_str(),
        t.ticket_ids[3].as_str(),
        t.ticket_ids[4].as_str(),
    ];
    let tasks = read_task_revisions(pool, p, ids).await;
    let (t_dups, wf_tr) =
        v2_coord::run_triage_planning_v2(pool, coord, p, &t.active_triage_id, &tasks).await;
    let (sub, sub_mut, wf_sb) = v2_worker::run_submission_v2(worker, p, &claim).await;
    let (rev_mut, done_ok, wf_rv) = v2_review::run_review_v2(rev, p, &sub).await;
    let checks = CorrectnessSummary {
        lost_directions: lost_dirs,
        duplicate_effects: m_dups + t_dups,
        stale_conflict_prevented: stale_ok,
        preflight_mutated_state: sub_mut || rev_mut,
        review_completed_to_done: done_ok,
        all_steps_succeeded: true,
    };
    (
        vec![
            wf_pk, wf_rt, wf_rw, wf_rc, wf_cr, wf_mg, wf_tr, wf_sb, wf_rv,
        ],
        checks,
    )
}

async fn send_owner_direction(t: &TemplateBoard, h: &HarnessServer, task_id: &str) -> String {
    let args = json!({"task_id": task_id, "body": v2_worker::OWNER_DIRECTION_BODY, "requires_action": true});
    let signed = sign_command_as(
        &h.identity,
        &t.owner.creds,
        &t.owner.key,
        "message_send",
        Some(&t.project_id),
        &args,
    )
    .await;
    let mut body = args;
    body["project_id"] = json!(t.project_id);
    let (m, p) = (signed.mutation(), &signed.headers);
    let url = format!("{}/v1/commands/message_send", h.origin);
    let resp = h
        .edge_client
        .post(&url)
        .bearer_auth(&t.owner.creds.access_token)
        .header("checklist-command-id", m.command_id)
        .header("checklist-command-admission", m.admission.unwrap())
        .header("checklist-device-id", &p.device_id)
        .header("checklist-challenge-id", p.challenge_id.to_string())
        .header("checklist-signature", encode_secret(p.signature.as_bytes()))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .expect("owner direction HTTP");
    assert_eq!(resp.status(), StatusCode::OK, "owner direction status");
    let parsed: Value = serde_json::from_slice(&resp.bytes().await.expect("body")).expect("json");
    parsed["data"]["id"]
        .as_str()
        .expect("owner direction id")
        .to_owned()
}
