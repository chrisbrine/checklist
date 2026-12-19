//! Fresh records for tools whose handler loads a record before it checks the
//! remaining arguments. With a placeholder ID such a call stops at NOT_FOUND
//! and proves nothing about the other required fields, so the probe replaces
//! each placeholder selector with a new live record before every call.

use super::samples::{LIVE_COUNCIL, LIVE_TRIAGE, example};
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
enum Recipe {
    Claim,
    ClaimedTicket,
    HumanRequest,
    Project,
    Status,
    Tag,
    Ticket,
    WaitTicket,
}

fn recipe(name: &str) -> Option<Recipe> {
    Some(match name {
        "work_checkpoint" | "work_scope_adjust" | "work_release" | "work_delegate"
        | "work_handoff_offer" | "work_submit" | "policy_acknowledge" => Recipe::Claim,
        "work_recover" | "work_takeover" | "work_submit_prepare" => Recipe::ClaimedTicket,
        "work_wait_record" => Recipe::WaitTicket,
        "human_request_cancel"
        | "human_request_get"
        | "human_request_revise"
        | "human_request_snooze" => Recipe::HumanRequest,
        "policy_apply"
        | "policy_preview"
        | "policy_propose"
        | "project_archive"
        | "project_edit"
        | "project_settings_save" => Recipe::Project,
        "status_edit" | "status_retire" => Recipe::Status,
        "tag_edit" | "tag_retire" => Recipe::Tag,
        "task_complete" | "task_edit" => Recipe::Ticket,
        _ => return None,
    })
}

/// Replace the placeholder selectors still present in `args` with a new live
/// record. An omitted selector stays omitted.
pub(super) async fn refresh(mcp: &Mcp<'_>, name: &str, args: &mut Value) {
    super::live_policy::refresh(mcp, args).await;
    refresh_triage(mcp, args).await;
    let Some(recipe) = recipe(name) else {
        return;
    };
    let properties = &mcp.catalog[name]["inputSchema"]["properties"];
    let placeholder = |args: &Value, field: &str| {
        args.get(field).is_some_and(|value| {
            *value == example(name, field, &properties[field]) || *value == TICKET
        })
    };
    if !fields(recipe).iter().any(|field| placeholder(args, field)) {
        return;
    }
    let live = create(mcp, recipe).await;
    for (field, value) in live.as_object().unwrap() {
        if placeholder(args, field) {
            args[field] = value.clone();
        }
    }
    refresh_council(mcp, name, args).await;
}

async fn refresh_triage(mcp: &Mcp<'_>, args: &mut Value) {
    if args.get("triage_id") != Some(&json!(LIVE_TRIAGE)) {
        return;
    }
    let label = format!("Live triage {}", NEXT.fetch_add(1, Ordering::Relaxed));
    let created = done(mcp.write("triage_create", json!({"name": label})).await);
    args["triage_id"] = created["id"].clone();
}

async fn refresh_council(mcp: &Mcp<'_>, name: &str, args: &mut Value) {
    if name != "work_checkpoint" || args.get("supersedes_council") != Some(&json!(LIVE_COUNCIL)) {
        return;
    }
    let (Some(attempt), Some(token)) = (args["attempt_id"].as_str(), args["claim_token"].as_str())
    else {
        return;
    };
    let setup = json!({
        "attempt_id": attempt,
        "claim_token": token,
        "progress": "Pin council",
        "council": {"profile": "mini"}
    });
    let pinned = done(mcp.write("work_checkpoint", setup).await);
    let request_id = pinned["council"]["request_id"]
        .as_str()
        .expect("pending council request_id");
    args["supersedes_council"] = json!(request_id);
}

fn fields(recipe: Recipe) -> &'static [&'static str] {
    match recipe {
        Recipe::Claim => &["attempt_id", "claim_token"],
        Recipe::ClaimedTicket | Recipe::Ticket => &["task_id"],
        Recipe::HumanRequest => &["request_id"],
        Recipe::Project => &["expected_revision"],
        Recipe::Status => &["status_id"],
        Recipe::Tag => &["tag_id"],
        Recipe::WaitTicket => &["waiting_task_id"],
    }
}

async fn create(mcp: &Mcp<'_>, recipe: Recipe) -> Value {
    let label = format!("Live fixture {}", NEXT.fetch_add(1, Ordering::Relaxed));
    match recipe {
        Recipe::Claim => claim(mcp).await,
        Recipe::ClaimedTicket => {
            let claimed = claim(mcp).await;
            let task = claimed["task_id"].as_str().unwrap();
            json!({"task_id":task,"attempt_id":claimed["attempt_id"],"expected_revision":ticket_revision(mcp, task).await})
        }
        Recipe::Ticket => json!({"task_id":fresh_ticket(mcp).await,"expected_revision":1}),
        Recipe::WaitTicket => json!({"waiting_task_id":fresh_ticket(mcp).await}),
        Recipe::HumanRequest => {
            let args = json!({"task_id":TICKET,"blocking":false,
                "questions":[{"id":"live","prompt":"Live fixture?"}]});
            let created = done(mcp.write("human_request_create", args).await);
            json!({"request_id":created["id"]})
        }
        Recipe::Project => json!({"expected_revision":project_revision(mcp).await}),
        Recipe::Status => {
            let args = json!({"name":label,"category":"queued"});
            let created = done(mcp.write("status_create", args).await);
            json!({"status_id":created["id"]})
        }
        Recipe::Tag => {
            let created = done(mcp.write("tag_create", json!({"name":label})).await);
            json!({"tag_id":created["id"]})
        }
    }
}

/// Claim a new ready ticket, so each call holds its own active attempt.
pub(super) async fn claim(mcp: &Mcp<'_>) -> Value {
    let ticket = fresh_ticket(mcp).await;
    let args = json!({"task_id":ticket,"expected_revision":1,"phase":"implementation"});
    let claimed = done(mcp.write("work_claim", args).await);
    json!({"task_id":ticket,"attempt_id":claimed["id"],"claim_token":claimed["claim_token"]})
}

async fn fresh_ticket(mcp: &Mcp<'_>) -> String {
    let number = 5000 + NEXT.fetch_add(1, Ordering::Relaxed);
    let id = format!("schema-live-{number}");
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,
            priority,readiness)
         VALUES($1,$2,$3,1,$4,'schema-ready','Live fixture ticket','Live fixture brief','work',
            'normal','ready')",
    )
    .bind(PROJECT)
    .bind(&id)
    .bind(format!("CORE-{number}"))
    .bind(EPIC)
    .execute(&mcp.fixture.pool)
    .await
    .unwrap();
    id
}

async fn project_revision(mcp: &Mcp<'_>) -> i64 {
    sqlx::query_scalar("SELECT revision FROM checklist.projects WHERE id=$1")
        .bind(PROJECT)
        .fetch_one(&mcp.fixture.pool)
        .await
        .unwrap()
}

async fn ticket_revision(mcp: &Mcp<'_>, task: &str) -> i64 {
    sqlx::query_scalar("SELECT revision FROM checklist.tickets WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(task)
        .fetch_one(&mcp.fixture.pool)
        .await
        .unwrap()
}

fn done(reply: Value) -> Value {
    assert_eq!(reply["command_outcome"], "succeeded", "{reply}");
    reply["data"].clone()
}
