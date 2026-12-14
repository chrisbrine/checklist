use super::{
    client::AgentClient,
    metrics::StepSample,
    seed_lifecycle::{claim_ticket, pass_seeded_review, seed_call, submit_seeded_ticket},
};
use serde_json::json;

pub(super) const SEEDED_NOTE_MARKER: &str = "SYNTHETIC_SEEDED_NOTE_BODY_DO_NOT_LOG";
pub(super) const TICKET_BRIEF_TARGET: usize = 500;

pub(super) struct SeededTickets {
    pub(super) all_ids: Vec<String>,
    pub(super) active_triage_id: String,
    pub(super) ticket_brief_bytes: usize,
    pub(super) seeded_notes_total: usize,
    pub(super) tickets_with_notes: usize,
}

pub(super) struct SeedActors<'a> {
    pub(super) project_id: &'a str,
    pub(super) blocked_status_id: &'a str,
    pub(super) epics: &'a [String; 3],
    pub(super) tags: &'a [String; 6],
    pub(super) coord: &'a mut AgentClient,
    pub(super) worker: &'a mut AgentClient,
    pub(super) reviewer: &'a mut AgentClient,
}

pub(super) fn synthetic_ticket_brief(idx: usize) -> String {
    let mut out = format!(
        "Synthetic task #{idx:02} brief: validate deterministic board state, scoped reads, \
         revision checks, and workflow transitions without private project content. "
    );
    while out.len() < TICKET_BRIEF_TARGET {
        out.push_str("Synthetic acceptance context sentence for repeatable sizing. ");
    }
    out.truncate(TICKET_BRIEF_TARGET);
    out
}

pub(super) async fn add_triage_member_step(
    coord: &mut AgentClient,
    step_name: &str,
    (project_id, triage_id, task_id): (&str, &str, &str),
    rev: i64,
) -> (i64, StepSample) {
    let (res, sample) = coord
        .call_tool(
            step_name,
            "group_membership",
            json!({
                "project_id": project_id, "kind": "triage", "action": "add",
                "group_id": triage_id, "expected_revision": rev, "task_id": task_id,
            }),
        )
        .await;
    let next_rev = res["data"]["group"]["revision"].as_i64().unwrap_or(rev + 1);
    (next_rev, sample)
}

pub(super) async fn seed_all(actors: &mut SeedActors<'_>) -> SeededTickets {
    let mut ids = Vec::with_capacity(30);
    for idx in 1..=30 {
        let epic = &actors.epics[(idx - 1) % 3];
        let tags = [
            actors.tags[(idx - 1) % 6].clone(),
            actors.tags[idx % 6].clone(),
        ];
        let id = create_one(actors.coord, actors.project_id, idx, epic, &tags).await;
        ids.push(id);
    }
    seed_blocked(actors, &ids[20..22]).await;
    for task_id in &ids[22..30] {
        let submitted = submit_seeded_ticket(actors.worker, actors.project_id, task_id).await;
        pass_seeded_review(actors.reviewer, actors.project_id, task_id, &submitted).await;
    }
    for task_id in &ids[16..20] {
        let _ = submit_seeded_ticket(actors.worker, actors.project_id, task_id).await;
    }
    seed_active(actors, &ids[12..16]).await;
    seed_prerequisites(actors.coord, actors.project_id, &ids).await;
    let note_targets: Vec<String> = [0, 1, 2, 3, 12, 13, 14, 15, 16, 17]
        .into_iter()
        .map(|i| ids[i].clone())
        .collect();
    let seeded_notes_total = seed_notes(actors.coord, actors.project_id, &note_targets).await;
    let active_triage_id = seed_triages(actors.coord, actors.project_id, &ids).await;
    SeededTickets {
        all_ids: ids,
        active_triage_id,
        ticket_brief_bytes: synthetic_ticket_brief(1).len(),
        seeded_notes_total,
        tickets_with_notes: note_targets.len(),
    }
}

async fn create_one(
    coord: &mut AgentClient,
    project_id: &str,
    idx: usize,
    epic_id: &str,
    tags: &[String; 2],
) -> String {
    let created = seed_call(
        coord,
        "task_create",
        json!({
            "project_id": project_id, "title": format!("Synthetic workflow item {idx:02}"),
            "epic_id": epic_id, "kind": "work", "tag_ids": tags,
        }),
    )
    .await;
    let task_id = created["data"]["id"].as_str().expect("task id").to_owned();
    let readiness = if matches!(idx, 11 | 12) {
        "draft"
    } else {
        "ready"
    };
    let acceptance: Vec<String> = (1..=3)
        .map(|n| format!("Synthetic acceptance criterion {n} for item {idx:02}."))
        .collect();
    seed_call(
        coord,
        "task_edit",
        json!({
            "project_id": project_id, "task_id": task_id,
            "expected_revision": created["data"]["revision"],
            "patch": {
                "brief": synthetic_ticket_brief(idx), "acceptance": acceptance,
                "readiness": readiness,
            }
        }),
    )
    .await;
    task_id
}

async fn seed_blocked(actors: &mut SeedActors<'_>, blocked_ids: &[String]) {
    for task_id in blocked_ids {
        let ctx = seed_call(
            actors.coord,
            "task_context",
            json!({"project_id": actors.project_id, "task_id": task_id}),
        )
        .await;
        seed_call(
            actors.coord,
            "task_transition",
            json!({
                "project_id": actors.project_id, "task_id": task_id,
                "expected_revision": ctx["task"]["revision"],
                "target_status_id": actors.blocked_status_id,
                "reason": "Synthetic blocked board item.",
            }),
        )
        .await;
    }
}

async fn seed_active(actors: &mut SeedActors<'_>, active_ids: &[String]) {
    for task_id in active_ids {
        let (claim, _) = claim_ticket(actors.worker, actors.project_id, task_id).await;
        seed_call(
            actors.worker,
            "work_checkpoint",
            json!({
                "project_id": actors.project_id, "attempt_id": claim["id"],
                "claim_token": claim["claim_token"], "expected_revision": claim["revision"],
                "progress": "Synthetic seeded active checkpoint.",
            }),
        )
        .await;
    }
}

async fn seed_prerequisites(coord: &mut AgentClient, project_id: &str, ids: &[String]) {
    for (dependent, prereq) in [(&ids[8], &ids[22]), (&ids[9], &ids[7])] {
        let ctx = seed_call(
            coord,
            "task_context",
            json!({"project_id": project_id, "task_id": dependent}),
        )
        .await;
        seed_call(
            coord,
            "task_link",
            json!({
                "project_id": project_id, "action": "add", "task_id": dependent,
                "expected_revision": ctx["task"]["revision"],
                "target_task_id": prereq, "relation": "depends_on", "required": true,
            }),
        )
        .await;
    }
}

async fn seed_notes(coord: &mut AgentClient, project_id: &str, targets: &[String]) -> usize {
    let mut total = 0usize;
    for task_id in targets {
        for n in 1..=4 {
            seed_call(
                coord,
                "message_send",
                json!({
                    "project_id": project_id, "task_id": task_id,
                    "body": format!("{SEEDED_NOTE_MARKER} note #{n}."),
                }),
            )
            .await;
            total += 1;
        }
    }
    total
}

async fn seed_triages(coord: &mut AgentClient, project_id: &str, ids: &[String]) -> String {
    let (plan_id, mut plan_rev) = create_triage(
        coord,
        project_id,
        "Synthetic Pass Plan",
        "Unstarted baseline plan with four queued tickets.",
    )
    .await;
    for task_id in &ids[5..9] {
        (plan_rev, _) =
            add_triage_member_step(coord, "seed", (project_id, &plan_id, task_id), plan_rev).await;
    }

    let (active_id, mut active_rev) = create_triage(
        coord,
        project_id,
        "Synthetic Active Triage",
        "Preexisting active triage orchestrated by synthetic coordinator.",
    )
    .await;
    for task_id in [&ids[9], &ids[14], &ids[15]] {
        (active_rev, _) =
            add_triage_member_step(coord, "seed", (project_id, &active_id, task_id), active_rev)
                .await;
    }
    seed_call(
        coord,
        "triage_orchestrate",
        json!({
            "project_id": project_id, "action": "start",
            "triage_id": active_id, "expected_revision": active_rev,
            "progress": "Preexisting synthetic active orchestration.",
        }),
    )
    .await;
    active_id
}

async fn create_triage(
    coord: &mut AgentClient,
    project_id: &str,
    name: &str,
    purpose: &str,
) -> (String, i64) {
    let res = seed_call(
        coord,
        "triage_create",
        json!({"project_id": project_id, "name": name, "purpose": purpose}),
    )
    .await;
    (
        res["data"]["id"].as_str().expect("triage id").to_owned(),
        res["data"]["revision"].as_i64().expect("triage rev"),
    )
}
