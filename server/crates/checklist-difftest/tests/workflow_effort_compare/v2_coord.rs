use super::{
    board::{COORD_NOTE_BODY, WORKER_REPLY_BODY, read_task_revisions},
    client::AgentClient,
    metrics::{StepSample, WorkflowRun},
    seed_tickets::synthetic_ticket_brief,
    v2_worker::Rec,
};
use serde_json::{Value, json};
use sqlx::PgPool;

pub(super) async fn run_resume_coordinator_v2(
    coord: &mut AgentClient,
    proj: &str,
    triage_id: &str,
) -> WorkflowRun {
    let mut r = Rec::new(coord);
    let my_args = json!({"project_id": proj, "include_suggestions": false});
    r.tool("my_work", my_args).await;
    let ov_args = json!({"project_id": proj, "triage_id": triage_id});
    let ov = r.tool("triage_overview", ov_args).await;
    assert_eq!(ov["triage"]["id"], triage_id, "{ov}");
    r.finish("resume_coordinator_v2", "resume", "coordinator")
}

pub(super) async fn run_ticket_creation_v2(
    coord: &mut AgentClient,
    proj: &str,
    epic_id: &str,
) -> WorkflowRun {
    let mut r = Rec::new(coord);
    let args = json!({
        "project_id": proj, "title": "Synthetic newly planned v2 Ready ticket",
        "epic_id": epic_id, "kind": "work", "readiness": "ready", "brief": synthetic_ticket_brief(31),
        "acceptance": ["Synthetic new ticket criterion 1.", "Synthetic new ticket criterion 2.", "Synthetic new ticket criterion 3."],
    });
    let created = r.call("task_create_ready", "task_create", args).await;
    assert_eq!(created["data"]["readiness"], "ready", "{created}");
    r.finish("ticket_creation_v2", "ticket_creation", "coordinator")
}

pub(super) async fn run_message_and_reply_v2(
    pool: &PgPool,
    coord: &mut AgentClient,
    worker: &mut AgentClient,
    proj: &str,
    task_id: &str,
) -> (u64, WorkflowRun) {
    let mut r = Rec::new(coord);
    let p_args = json!({"project_id": proj, "task_id": task_id, "body": COORD_NOTE_BODY});
    let prep = r.tool("message_mentions_prepare", p_args).await;
    assert_eq!(prep["data"]["state"], "prepared", "{prep}");
    let send_args = json!({
        "project_id": proj, "task_id": task_id, "body": COORD_NOTE_BODY,
        "mention_target": prep["data"]["mention_target"], "purpose": "question",
        "action_requested": "Confirm synthetic status", "expects_reply": true,
    });
    let sent = r
        .call(
            "message_send_expects_reply",
            "message_send",
            send_args.clone(),
        )
        .await;
    let msg_id = sent["data"]["id"].as_str().expect("msg id").to_owned();
    let mut replay = send_args;
    replay["command_id"] = sent["command_id"].clone();
    let (reply_id, w_steps) = worker_reply(worker, proj, (task_id, &msg_id, &r.c.session_id)).await;
    r.steps.extend(w_steps);
    let in_args = json!({"project_id": proj, "task_id": task_id, "view": "actionable"});
    let c_in = r
        .call("coord_inbox_actionable", "session_inbox", in_args)
        .await;
    let ack = json!({"project_id": proj, "delivery_id": find_delivery(&c_in, &reply_id), "reaction": "thumbs_up"});
    r.call("coord_message_ack", "message_ack", ack).await;
    let dups = verify_replay_dedup(pool, r.c, proj, &msg_id, replay).await;
    (
        dups,
        r.finish(
            "message_and_reply_v2",
            "message_and_reply",
            "coordinator+worker",
        ),
    )
}

async fn worker_reply(
    worker: &mut AgentClient,
    proj: &str,
    (task_id, msg_id, coord_session): (&str, &str, &str),
) -> (String, Vec<StepSample>) {
    let mut r = Rec::new(worker);
    let in_args = json!({"project_id": proj, "task_id": task_id, "view": "actionable"});
    let inbox = r
        .call("worker_inbox_actionable", "session_inbox", in_args)
        .await;
    let ack = json!({"project_id": proj, "delivery_id": find_delivery(&inbox, msg_id), "reaction": "looking"});
    r.call("worker_message_ack", "message_ack", ack).await;
    let rep_args = json!({
        "project_id": proj, "task_id": task_id, "reply_to": msg_id,
        "recipient": {"kind": "session", "session_id": coord_session}, "body": WORKER_REPLY_BODY,
    });
    let rep = r
        .call("worker_message_reply", "message_send", rep_args)
        .await;
    (
        rep["data"]["id"].as_str().expect("reply id").to_owned(),
        r.steps,
    )
}

async fn verify_replay_dedup(
    pool: &PgPool,
    coord: &mut AgentClient,
    proj: &str,
    msg_id: &str,
    replay_args: Value,
) -> u64 {
    let id = coord.alloc_id();
    let req = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "message_send", "arguments": replay_args}});
    let replayed = coord.raw_exchange(req).await;
    assert_ne!(
        replayed["result"]["isError"], true,
        "replay error: {replayed}"
    );
    let same = replayed["result"]["structuredContent"]["data"]["id"].as_str() == Some(msg_id);
    let sql = "SELECT count(*) FROM checklist.deliveries WHERE project_id = $1 AND message_id = $2";
    let count: i64 = sqlx::query_scalar(sql)
        .bind(proj)
        .bind(msg_id)
        .fetch_one(pool)
        .await
        .expect("count");
    let dups = u64::from(!same) + (count.saturating_sub(1) as u64);
    assert_eq!(dups, 0, "replay created duplicate delivery: count={count}");
    dups
}

pub(super) async fn run_triage_planning_v2(
    pool: &PgPool,
    coord: &mut AgentClient,
    proj: &str,
    active_triage_id: &str,
    queued: &[(&str, i64); 3],
) -> (u64, WorkflowRun) {
    let mut r = Rec::new(coord);
    r.tool(
        "triage_overview",
        json!({"project_id": proj, "triage_id": active_triage_id}),
    )
    .await;
    let create = json!({"project_id": proj, "name": "Synthetic V2 Bulk Triage", "purpose": "Bulk triage planning."});
    let created = r.tool("triage_create", create).await;
    let triage_id = created["data"]["id"]
        .as_str()
        .expect("triage id")
        .to_owned();
    bulk_assign(&mut r, proj, &triage_id, queued).await;
    let rev_sql =
        "SELECT revision::bigint FROM checklist.triages WHERE project_id = $1 AND id = $2";
    let rev: i64 = sqlx::query_scalar(rev_sql)
        .bind(proj)
        .bind(&triage_id)
        .fetch_one(pool)
        .await
        .expect("rev");
    let fresh = read_task_revisions(pool, proj, [queued[0].0, queued[1].0, queued[2].0]).await;
    orchestrate_batch(&mut r, proj, (&triage_id, rev), &fresh).await;
    let cnt_sql = "SELECT count(*) FROM checklist.triage_memberships WHERE project_id = $1 AND triage_id = $2 AND exited_at IS NULL";
    let count: i64 = sqlx::query_scalar(cnt_sql)
        .bind(proj)
        .bind(&triage_id)
        .fetch_one(pool)
        .await
        .expect("cnt");
    assert_eq!(count, 3, "expected exactly 3 triage members");
    (
        u64::from(count != 3),
        r.finish("triage_planning_v2", "triage_planning", "coordinator"),
    )
}

async fn bulk_assign(r: &mut Rec<'_>, proj: &str, triage_id: &str, queued: &[(&str, i64); 3]) {
    let sels: Vec<Value> = queued
        .iter()
        .map(|(id, v)| json!({"task_id": id, "expected_revision": v}))
        .collect();
    let chg = json!({"kind": "triage", "triage_id": triage_id, "action": "add"});
    let p_args = json!({"project_id": proj, "changes": chg, "tasks": sels, "preview": true});
    let prev = r
        .call("task_bulk_edit_preview", "task_bulk_edit", p_args)
        .await;
    assert_eq!(prev["data"]["affected_count"], 3, "{prev}");
    let mut apply = sels;
    for (row, task) in prev["data"]["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .zip(&mut apply)
    {
        task["expected_membership"] = row["current_membership"].clone();
    }
    let a_args = json!({"project_id": proj, "changes": chg, "tasks": apply, "preview": false});
    let applied = r
        .call("task_bulk_edit_apply", "task_bulk_edit", a_args)
        .await;
    assert_eq!(applied["data"]["affected_count"], 3, "{applied}");
}

async fn orchestrate_batch(
    r: &mut Rec<'_>,
    proj: &str,
    (tid, rev): (&str, i64),
    queued: &[(&str, i64); 3],
) {
    let mut cur = orch(
        r,
        ("triage_orchestrate_start", "start"),
        (proj, tid, rev),
        "Start v2.",
    )
    .await;
    let tasks: Vec<Value> = queued
        .iter()
        .map(|(id, v)| json!({"task_id": id, "expected_revision": v}))
        .collect();
    let prep_args = json!({"project_id": proj, "triage_id": tid, "expected_revision": cur, "phase": "implementation", "tasks": tasks});
    let prep = r.tool("batch_prepare", prep_args).await;
    let b = &prep["data"];
    let cl_args = json!({"project_id": proj, "batch_id": b["id"], "expected_revision": b["revision"], "policy_revision": b["policy_revision"]});
    r.tool("batch_claim", cl_args).await;
    cur = orch(
        r,
        ("triage_orchestrate_checkpoint", "checkpoint"),
        (proj, tid, cur),
        "Claimed.",
    )
    .await;
    let _ = orch(
        r,
        ("triage_orchestrate_finish", "finish"),
        (proj, tid, cur),
        "Done.",
    )
    .await;
}

async fn orch(
    r: &mut Rec<'_>,
    (step, act): (&str, &str),
    (proj, tid, rev): (&str, &str, i64),
    msg: &str,
) -> i64 {
    let args = json!({"project_id": proj, "action": act, "triage_id": tid, "expected_revision": rev, "progress": msg});
    let res = r.call(step, "triage_orchestrate", args).await;
    res["data"]["revision"].as_i64().unwrap_or(rev + 1)
}

fn find_delivery(inbox: &Value, msg_id: &str) -> String {
    inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|r| r["message_id"] == msg_id)
        .and_then(|r| {
            r["delivery_id"]
                .as_str()
                .or_else(|| r["deliveries"][0]["delivery_id"].as_str())
                .or_else(|| r["deliveries"][0]["id"].as_str())
        })
        .unwrap_or_else(|| panic!("missing delivery for {msg_id} in {inbox}"))
        .to_owned()
}
