use super::{
    board::WORKFLOW_ATTACHMENT_TEXT,
    client::AgentClient,
    metrics::{StepSample, WorkflowRun},
};
use serde_json::{Value, json};

pub(super) const OWNER_DIRECTION_MARKER: &str = "SYNTHETIC_OWNER_DIRECTION_DO_NOT_LOG";
pub(super) const OWNER_DIRECTION_BODY: &str =
    "SYNTHETIC_OWNER_DIRECTION_DO_NOT_LOG include resume timing evidence before submitting.";

pub(super) struct V2Claim {
    pub(super) task_id: String,
    pub(super) attempt_id: String,
    pub(super) attempt_revision: i64,
    pub(super) claim_token: String,
}

pub(super) struct V2Submitted {
    pub(super) task_id: String,
    pub(super) review_request_id: String,
}

pub(super) struct Rec<'a> {
    pub(super) c: &'a mut AgentClient,
    pub(super) steps: Vec<StepSample>,
}

impl<'a> Rec<'a> {
    pub(super) fn new(c: &'a mut AgentClient) -> Self {
        Self {
            c,
            steps: Vec::new(),
        }
    }

    pub(super) async fn tool(&mut self, name: &str, args: Value) -> Value {
        self.call(name, name, args).await
    }

    pub(super) async fn call(&mut self, step: &str, tool: &str, args: Value) -> Value {
        let (res, sample) = self.c.call_tool(step, tool, args).await;
        self.steps.push(sample);
        res
    }

    pub(super) async fn validate_read_only(
        &mut self,
        step: &str,
        proj: &str,
        op: &str,
        payload: &Value,
    ) -> bool {
        let args = json!({"project_id": proj, "operation": op, "payload": payload});
        let val = self.call(step, "work_validate", args).await;
        assert_eq!(
            (&val["valid"], &val["mutates_state"]),
            (&json!(true), &json!(false)),
            "{val}"
        );
        val["mutates_state"] != false
    }

    pub(super) fn finish(self, id: &str, group: &str, role: &str) -> WorkflowRun {
        WorkflowRun {
            id: id.into(),
            group: group.into(),
            primary_role: role.into(),
            steps: self.steps,
        }
    }
}

pub(super) async fn run_pickup_clean_v2(
    w: &mut AgentClient,
    proj: &str,
    target_id: &str,
) -> (V2Claim, WorkflowRun) {
    let mut r = Rec::new(w);
    let my_args = json!({"project_id": proj, "include_suggestions": true});
    let view = r.tool("my_work", my_args).await;
    let item = view["eligible_suggestions"]["items"]
        .as_array()
        .expect("suggestions")
        .iter()
        .find(|row| row["task_id"] == target_id)
        .unwrap_or_else(|| panic!("missing {target_id} in my_work: {view}"));
    assert_eq!(item["next_action"]["tool"], "work_claim", "{item}");
    let args = item["next_action"]["arguments"].clone();
    let claimed = r.tool("work_claim", args).await;
    let d = &claimed["data"];
    assert_eq!(d["task"]["status_category"], "active", "{claimed}");
    let claim = V2Claim {
        task_id: target_id.into(),
        attempt_id: d["id"].as_str().expect("id").into(),
        attempt_revision: d["revision"].as_i64().expect("rev"),
        claim_token: d["claim_token"].as_str().expect("tok").into(),
    };
    (claim, r.finish("pickup_clean_v2", "pickup", "worker"))
}

pub(super) async fn run_pickup_conflict_retry_v2(
    w: &mut AgentClient,
    proj: &str,
    target_id: &str,
) -> (bool, WorkflowRun) {
    let mut r = Rec::new(w);
    let stale = json!({"project_id": proj, "task_id": target_id, "expected_revision": 0});
    let (_, s1) =
        r.c.call_tool_expect_error(
            "work_claim_stale_conflict",
            "work_claim",
            stale,
            "REVISION_CONFLICT",
        )
        .await;
    r.steps.push(s1);
    let args = json!({"project_id": proj, "task_id": target_id});
    let res = r.call("work_resume_refresh", "work_resume", args).await;
    assert_eq!(res["resume_state"], "unclaimed", "{res}");
    let retry = res["next_permitted_action"]["arguments"].clone();
    let claimed = r.call("work_claim_retry", "work_claim", retry).await;
    assert_eq!(claimed["data"]["task"]["status_category"], "active");
    (
        true,
        r.finish("pickup_conflict_retry_v2", "pickup", "worker"),
    )
}

pub(super) async fn run_resume_worker_v2(
    w: &mut AgentClient,
    proj: &str,
    active_id: &str,
    dir_id: &str,
) -> (u64, WorkflowRun) {
    let mut r = Rec::new(w);
    let res = r
        .tool(
            "work_resume",
            json!({"project_id": proj, "task_id": active_id}),
        )
        .await;
    assert_eq!(
        (&res["read_only"], &res["resume_state"]),
        (&json!(true), &json!("valid_continuation")),
        "{res}"
    );
    let found = res["new_directions"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|d| d["id"] == dir_id));
    assert!(found, "direction lost in work_resume: {res}");
    let (tk_args, mut ack_args) = extract_resume_actions(&res, dir_id);
    let taken = r.tool("work_takeover", tk_args).await;
    let att = &taken["data"];
    let ckpt_args = json!({
        "project_id": proj, "attempt_id": att["id"], "claim_token": att["claim_token"],
        "expected_revision": att["revision"], "direction_ids": [dir_id],
        "progress": "Recovered claim and addressed owner direction.",
        "next_step": "Record timing evidence and submit.", "next_responsible_role": "implementer",
        "remaining_steps": ["Record timing evidence", "Submit"],
        "handoff": {"summary": "Owner direction incorporated after work_resume."},
    });
    let ckpt = r.tool("work_checkpoint", ckpt_args).await;
    assert_eq!(
        ckpt["data"]["changes_since_prior"]["has_changes"], true,
        "{ckpt}"
    );
    ack_args["stage"] = json!("addressed");
    ack_args["response_ref"] = json!({"kind": "checkpoint", "id": ckpt["data"]["checkpoint_id"]});
    let acked = r
        .call("message_ack_addressed", "message_ack", ack_args)
        .await;
    assert_eq!(acked["data"]["state"], "addressed", "{acked}");
    (
        u64::from(!found),
        r.finish("resume_worker_v2", "resume", "worker"),
    )
}

fn extract_resume_actions(res: &Value, dir_id: &str) -> (Value, Value) {
    let dir_delivery = res["missed_notes"]
        .as_array()
        .expect("missed_notes")
        .iter()
        .find(|n| n["message_id"] == dir_id)
        .expect("direction delivery")["delivery_id"]
        .clone();
    let acts = res["recovery_actions"]
        .as_array()
        .expect("recovery_actions");
    let tk_args = acts
        .iter()
        .find(|a| a["tool"] == "work_takeover")
        .expect("takeover")["arguments"]
        .clone();
    let ack_args = acts
        .iter()
        .find(|a| a["tool"] == "message_ack" && a["arguments"]["delivery_id"] == dir_delivery)
        .expect("direction ack")["arguments"]
        .clone();
    (tk_args, ack_args)
}

pub(super) async fn run_submission_v2(
    w: &mut AgentClient,
    proj: &str,
    claim: &V2Claim,
) -> (V2Submitted, bool, WorkflowRun) {
    let mut r = Rec::new(w);
    let ckpt_args = json!({
        "project_id": proj, "attempt_id": claim.attempt_id, "claim_token": claim.claim_token,
        "expected_revision": claim.attempt_revision, "progress": "V2 implementation complete.",
        "next_step": "Preflight and submit", "next_responsible_role": "reviewer",
        "remaining_steps": ["Attach report", "Validate and submit"],
    });
    r.tool("work_checkpoint", ckpt_args).await;
    let body = WORKFLOW_ATTACHMENT_TEXT.as_bytes();
    let (up_id, sha, s2) =
        r.c.stage_upload(
            "stage_report_upload",
            proj,
            &claim.task_id,
            "synthetic-report.txt",
            body,
        )
        .await;
    r.steps.push(s2);
    let att_args = json!({
        "project_id": proj, "task_id": claim.task_id, "staged_upload": up_id,
        "name": "synthetic-report.txt", "mode": "managed", "expected_sha256": sha,
    });
    let att = r.tool("attachment_add", att_args).await;
    let att_id = att["data"]["id"].as_str().expect("att id").to_owned();
    let (sub, mutated) = prepare_validate_submit(&mut r, proj, claim, (&att_id, &sha)).await;
    (
        sub,
        mutated,
        r.finish("submission_v2", "submission", "worker"),
    )
}

async fn prepare_validate_submit(
    r: &mut Rec<'_>,
    proj: &str,
    claim: &V2Claim,
    (att_id, sha): (&str, &str),
) -> (V2Submitted, bool) {
    let prep = r
        .tool(
            "work_submit_prepare",
            json!({"project_id": proj, "task_id": claim.task_id}),
        )
        .await;
    let mut draft = prep["draft_submission"].clone();
    let refs = json!([{"kind": "attachment", "attachment_id": att_id, "sha256": sha}, {"kind": "check", "name": "synthetic_suite"}]);
    for row in draft["acceptance_evidence"]
        .as_array_mut()
        .expect("acc rows")
    {
        row["evidence_refs"] = refs.clone();
    }
    draft["evidence_manifest"]["checks"] = json!([{"name": "synthetic_suite", "result": "passed"}]);
    draft["claim_token"] = json!(claim.claim_token);
    draft["final_report"] = json!("Synthetic v2 submission report.");
    let mutated = r
        .validate_read_only("work_validate_submit", proj, "work_submit", &draft)
        .await;
    draft["project_id"] = json!(proj);
    let res = r.tool("work_submit", draft).await;
    assert_eq!(res["data"]["task"]["status_category"], "review", "{res}");
    let sub = V2Submitted {
        task_id: claim.task_id.clone(),
        review_request_id: res["data"]["review_request_ids"][0]
            .as_str()
            .expect("rr id")
            .into(),
    };
    (sub, mutated)
}
