use super::{
    board::{COORD_NOTE_BODY, WORKER_REPLY_BODY},
    client::AgentClient,
    metrics::{StepSample, WorkflowRun},
    seed_tickets::synthetic_ticket_brief,
};
use serde_json::{Value, json};

pub(super) async fn run_resume_coordinator(
    coord: &mut AgentClient,
    project_id: &str,
    active_triage_id: &str,
) -> WorkflowRun {
    let mut steps = Vec::new();
    let (_, s1) = coord
        .call_tool("service_info", "service_info", json!({}))
        .await;
    steps.push(s1);
    let (listed, s2) = coord
        .call_tool(
            "triage_list",
            "triage_list",
            json!({"project_id": project_id}),
        )
        .await;
    steps.push(s2);
    let triage_rev = find_triage_revision(&listed, active_triage_id);
    let (_, s3) = coord
        .call_tool(
            "triage_orchestrate_checkpoint",
            "triage_orchestrate",
            json!({
                "project_id": project_id, "action": "checkpoint",
                "triage_id": active_triage_id, "expected_revision": triage_rev,
                "progress": "Synthetic coordinator resume checkpoint.",
            }),
        )
        .await;
    steps.push(s3);
    let (_, s4) = coord
        .call_tool(
            "session_inbox",
            "session_inbox",
            json!({"project_id": project_id}),
        )
        .await;
    steps.push(s4);
    WorkflowRun {
        id: "resume_coordinator".to_owned(),
        group: "resume".to_owned(),
        primary_role: "coordinator".to_owned(),
        steps,
    }
}

pub(super) async fn run_ticket_creation(
    coord: &mut AgentClient,
    project_id: &str,
    epic_id: &str,
) -> WorkflowRun {
    let mut steps = Vec::new();
    let (_, s1) = coord
        .call_tool("epic_list", "epic_list", json!({"project_id": project_id}))
        .await;
    let (_, s2) = coord
        .call_tool(
            "taxonomy_get",
            "taxonomy_get",
            json!({"project_id": project_id}),
        )
        .await;
    steps.extend([s1, s2]);
    create_and_refine_ticket(coord, project_id, epic_id, &mut steps).await;
    WorkflowRun {
        id: "ticket_creation".to_owned(),
        group: "ticket_creation".to_owned(),
        primary_role: "coordinator".to_owned(),
        steps,
    }
}

async fn create_and_refine_ticket(
    coord: &mut AgentClient,
    project_id: &str,
    epic_id: &str,
    steps: &mut Vec<StepSample>,
) {
    let (created, s3) = coord
        .call_tool(
            "task_create_draft",
            "task_create",
            json!({
                "project_id": project_id, "title": "Synthetic newly planned baseline ticket",
                "epic_id": epic_id, "kind": "work",
            }),
        )
        .await;
    steps.push(s3);
    let (edited, s4) = coord
        .call_tool(
            "task_edit_ready",
            "task_edit",
            json!({
                "project_id": project_id, "task_id": created["data"]["id"],
                "expected_revision": created["data"]["revision"],
                "patch": {
                    "brief": synthetic_ticket_brief(31),
                    "acceptance": [
                        "Synthetic new ticket criterion 1.",
                        "Synthetic new ticket criterion 2.",
                        "Synthetic new ticket criterion 3.",
                    ],
                    "readiness": "ready",
                }
            }),
        )
        .await;
    assert_eq!(edited["data"]["readiness"], "ready");
    steps.push(s4);
}

pub(super) async fn run_message_and_reply(
    coord: &mut AgentClient,
    worker: &mut AgentClient,
    project_id: &str,
    task_id: &str,
) -> WorkflowRun {
    let mut steps = Vec::new();
    let coord_msg_id = send_coord_note(coord, project_id, task_id, &mut steps).await;
    let reply_msg_id = worker_ack_and_reply(
        worker,
        project_id,
        (task_id, &coord_msg_id, &coord.session_id),
        &mut steps,
    )
    .await;
    finish_coord_message_steps(
        coord,
        project_id,
        (task_id, &coord_msg_id, &reply_msg_id),
        &mut steps,
    )
    .await;
    WorkflowRun {
        id: "message_and_reply".to_owned(),
        group: "message_and_reply".to_owned(),
        primary_role: "coordinator+worker".to_owned(),
        steps,
    }
}

async fn send_coord_note(
    coord: &mut AgentClient,
    project_id: &str,
    task_id: &str,
    steps: &mut Vec<StepSample>,
) -> String {
    let (prep, s1) = coord
        .call_tool(
            "message_mentions_prepare",
            "message_mentions_prepare",
            json!({"project_id": project_id, "task_id": task_id, "body": COORD_NOTE_BODY}),
        )
        .await;
    assert_eq!(prep["data"]["state"], "prepared", "mention prep: {prep}");
    steps.push(s1);
    let (sent, s2) = coord
        .call_tool(
            "message_send_note",
            "message_send",
            json!({
                "project_id": project_id, "task_id": task_id,
                "body": COORD_NOTE_BODY, "mention_target": prep["data"]["mention_target"],
            }),
        )
        .await;
    steps.push(s2);
    sent["data"]["id"]
        .as_str()
        .expect("coord msg id")
        .to_owned()
}

async fn worker_ack_and_reply(
    worker: &mut AgentClient,
    project_id: &str,
    (task_id, coord_msg_id, coord_session): (&str, &str, &str),
    steps: &mut Vec<StepSample>,
) -> String {
    let (w_inbox, s3) = worker
        .call_tool(
            "worker_session_inbox",
            "session_inbox",
            json!({"project_id": project_id}),
        )
        .await;
    steps.push(s3);
    let w_delivery = find_delivery_id(&w_inbox, coord_msg_id);
    let (_, s4) = worker
        .call_tool(
            "worker_message_ack",
            "message_ack",
            json!({"project_id": project_id, "delivery_id": w_delivery, "reaction": "looking"}),
        )
        .await;
    steps.push(s4);
    let (reply, s5) = worker
        .call_tool(
            "worker_message_reply",
            "message_send",
            json!({
                "project_id": project_id, "task_id": task_id, "reply_to": coord_msg_id,
                "recipient": {"kind": "session", "session_id": coord_session},
                "body": WORKER_REPLY_BODY,
            }),
        )
        .await;
    steps.push(s5);
    reply["data"]["id"]
        .as_str()
        .expect("reply msg id")
        .to_owned()
}

async fn finish_coord_message_steps(
    coord: &mut AgentClient,
    project_id: &str,
    (task_id, coord_msg_id, reply_msg_id): (&str, &str, &str),
    steps: &mut Vec<StepSample>,
) {
    let (_, s6) = coord
        .call_tool(
            "message_delivery_list",
            "message_delivery_list",
            json!({"project_id": project_id, "task_id": task_id, "message_id": coord_msg_id}),
        )
        .await;
    steps.push(s6);
    let (c_inbox, s7) = coord
        .call_tool(
            "coord_session_inbox",
            "session_inbox",
            json!({"project_id": project_id}),
        )
        .await;
    steps.push(s7);
    let c_delivery = find_delivery_id(&c_inbox, reply_msg_id);
    let (_, s8) = coord
        .call_tool(
            "coord_message_ack",
            "message_ack",
            json!({"project_id": project_id, "delivery_id": c_delivery, "reaction": "thumbs_up"}),
        )
        .await;
    steps.push(s8);
}

fn find_triage_revision(listed: &Value, triage_id: &str) -> i64 {
    listed["groups"]
        .as_array()
        .expect("triage_list groups array")
        .iter()
        .find(|row| row["id"] == triage_id)
        .and_then(|row| row["revision"].as_i64())
        .expect("active triage revision")
}

fn find_delivery_id(inbox: &Value, message_id: &str) -> String {
    inbox["deliveries"]
        .as_array()
        .expect("session_inbox deliveries array")
        .iter()
        .find(|row| row["message_id"] == message_id)
        .and_then(|row| row["id"].as_str())
        .unwrap_or_else(|| panic!("missing delivery for message {message_id} in {inbox}"))
        .to_owned()
}
