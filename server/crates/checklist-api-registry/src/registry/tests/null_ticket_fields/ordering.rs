//! Mixed NULL and set priority ordering proofs across `my_work`, `ticket_window.sql`,
//! and `triage_parallel_suggest` (CL-773).

use super::{EPIC, TRIAGE, TicketSeed, call_ok, insert_ticket};
use crate::registry::tests::{Fixture, PROJECT, WORKER};
use serde_json::{Value, json};

const MIXED_SEVEN: [(&str, Option<&str>); 7] = [
    ("none", Some("none")),
    ("low", Some("low")),
    ("norm-1", Some("normal")),
    ("null", None),
    ("norm-2", Some("normal")),
    ("high", Some("high")),
    ("urgent", Some("urgent")),
];

const EXPECTED_SEVEN: [&str; 7] = ["urgent", "high", "norm-1", "null", "norm-2", "low", "none"];

const MIXED_FIVE: [(&str, Option<&str>); 5] = [
    ("low", Some("low")),
    ("norm-1", Some("normal")),
    ("null", None),
    ("norm-2", Some("normal")),
    ("high", Some("high")),
];

const EXPECTED_FIVE: [&str; 5] = ["high", "norm-1", "null", "norm-2", "low"];

pub(super) async fn check_all(fixture: &Fixture, worker: &str, reviewer: &str, owner: &str) {
    seed_suggestions_and_planned(fixture).await;
    seed_active_and_reviews(fixture).await;
    seed_blocked_coworkers(fixture).await;

    let mine = call_ok(
        fixture,
        worker,
        "my_work",
        json!({"project_id": PROJECT, "limit": 50, "include_suggestions": true}),
    )
    .await;
    assert_order(
        &mine["eligible_suggestions"]["items"],
        "s-",
        &EXPECTED_SEVEN,
    );
    assert_order(&mine["planned_assignments"], "p-", &EXPECTED_SEVEN);
    assert_order(&mine["active_claims"], "a-", &EXPECTED_FIVE);
    assert_order(&mine["attention"], "b-", &EXPECTED_FIVE);

    let rev = call_ok(
        fixture,
        reviewer,
        "my_work",
        json!({"project_id": PROJECT, "limit": 50}),
    )
    .await;
    assert_order(&rev["eligible_reviews"], "r-", &EXPECTED_FIVE);

    check_ticket_window_priority_order(fixture, owner).await;
    check_triage_parallel_suggest_order(fixture, worker).await;
}

async fn seed_suggestions_and_planned(fixture: &Fixture) {
    for (idx, (suffix, priority)) in MIXED_SEVEN.into_iter().enumerate() {
        let s_id = format!("s-{suffix}");
        insert_ticket(
            fixture,
            TicketSeed {
                id: &s_id,
                key: &format!("SUG-{}", idx + 1),
                epic: EPIC,
                status: "queued",
                kind: None,
                priority,
                sort_order: idx as i64 + 1,
            },
        )
        .await;
        let p_id = format!("p-{suffix}");
        insert_ticket(
            fixture,
            TicketSeed {
                id: &p_id,
                key: &format!("PLN-{}", idx + 1),
                epic: EPIC,
                status: "queued",
                kind: None,
                priority,
                sort_order: idx as i64 + 1,
            },
        )
        .await;
        sqlx::query(
            "UPDATE checklist.tickets SET assigned_session_id=$3 WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(&p_id)
        .bind(WORKER)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
}

async fn seed_active_and_reviews(fixture: &Fixture) {
    for (idx, (suffix, priority)) in MIXED_FIVE.into_iter().enumerate() {
        let secs = idx as i32 + 1;
        let a_id = format!("a-{suffix}");
        insert_ticket(
            fixture,
            TicketSeed {
                id: &a_id,
                key: &format!("ACT-{secs}"),
                epic: EPIC,
                status: "active",
                kind: None,
                priority,
                sort_order: i64::from(secs),
            },
        )
        .await;
        insert_attempt(fixture, &format!("att-{suffix}"), &a_id, "active", secs).await;
        seed_review_row(fixture, suffix, priority, secs).await;
    }
}

async fn insert_attempt(fixture: &Fixture, id: &str, task_id: &str, state: &str, secs: i32) {
    sqlx::query(
        "INSERT INTO checklist.attempts
         (project_id,id,revision,task_id,session_id,principal,phase,state,started_at)
         VALUES($1,$2,1,$3,$4,$4,'implementation',$5,
                '2026-12-19T12:00:00Z'::timestamptz + make_interval(secs => $6))",
    )
    .bind(PROJECT)
    .bind(id)
    .bind(task_id)
    .bind(WORKER)
    .bind(state)
    .bind(secs)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn seed_review_row(fixture: &Fixture, suffix: &str, priority: Option<&str>, secs: i32) {
    let r_id = format!("r-{suffix}");
    let att_id = format!("ratt-{suffix}");
    insert_ticket(
        fixture,
        TicketSeed {
            id: &r_id,
            key: &format!("REV-{secs}"),
            epic: EPIC,
            status: "queued",
            kind: None,
            priority,
            sort_order: i64::from(secs),
        },
    )
    .await;
    insert_attempt(fixture, &att_id, &r_id, "submitted", secs).await;
    seed_review_request(fixture, suffix, &r_id, &att_id, secs).await;
}

async fn seed_review_request(fixture: &Fixture, suffix: &str, r_id: &str, att_id: &str, secs: i32) {
    let db = &fixture.pool;
    let man_id = format!("rman-{suffix}");
    let req_id = format!("rreq-{suffix}");
    sqlx::query(
        "INSERT INTO checklist.manifests
         (project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,created_at)
         VALUES($1,$2,1,$3,$4,decode(repeat('bb',32),'hex'),1,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(&man_id)
    .bind(r_id)
    .bind(att_id)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.review_requests
         (project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES($1,$2,1,$3,$4,'review','queued',
                '2026-12-19T12:00:00Z'::timestamptz + make_interval(secs => $5))",
    )
    .bind(PROJECT)
    .bind(&req_id)
    .bind(r_id)
    .bind(&man_id)
    .bind(secs)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET current_manifest_id=$3 WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(r_id)
    .bind(&man_id)
    .execute(db)
    .await
    .unwrap();
}

async fn seed_blocked_coworkers(fixture: &Fixture) {
    let db = &fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations
         (project_id,triage_id,id,revision,session_id,state,authorization_generation,started_at)
         VALUES($1,$2,'orch-cl773',1,$3,'active',1,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(TRIAGE)
    .bind(WORKER)
    .execute(db)
    .await
    .unwrap();
    for (idx, (suffix, priority)) in MIXED_FIVE.into_iter().enumerate() {
        let b_id = format!("b-{suffix}");
        insert_ticket(
            fixture,
            TicketSeed {
                id: &b_id,
                key: &format!("BLK-{}", idx + 1),
                epic: EPIC,
                status: "blocked",
                kind: None,
                priority,
                sort_order: idx as i64 + 1,
            },
        )
        .await;
        insert_triage_member(fixture, &format!("bm-{suffix}"), TRIAGE, &b_id).await;
    }
}

async fn insert_triage_member(fixture: &Fixture, id: &str, triage_id: &str, task_id: &str) {
    sqlx::query(
        "INSERT INTO checklist.triage_memberships
         (project_id,id,revision,triage_id,task_id,joined_at,actor)
         VALUES($1,$2,1,$3,$4,clock_timestamp(),$5)",
    )
    .bind(PROJECT)
    .bind(id)
    .bind(triage_id)
    .bind(task_id)
    .bind(WORKER)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn check_ticket_window_priority_order(fixture: &Fixture, owner: &str) {
    let win_epic = "cl773-win-epic";
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,$2,'CORE-E2',1,'Window priority epic')",
    )
    .bind(PROJECT)
    .bind(win_epic)
    .execute(&fixture.pool)
    .await
    .unwrap();
    for (idx, (suffix, priority)) in MIXED_SEVEN.into_iter().enumerate() {
        let w_id = format!("w-{suffix}");
        insert_ticket(
            fixture,
            TicketSeed {
                id: &w_id,
                key: &format!("WIN-{}", idx + 1),
                epic: win_epic,
                status: "queued",
                kind: None,
                priority,
                sort_order: idx as i64 + 1,
            },
        )
        .await;
    }
    let full = fetch_owner_window(fixture, owner, win_epic, 20, None).await;
    assert_eq!(window_ids(&full), prefixed("w-", &EXPECTED_SEVEN), "{full}");

    let mut paged = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = fetch_owner_window(fixture, owner, win_epic, 3, cursor.as_deref()).await;
        paged.extend(window_ids(&page));
        cursor = page["tickets_page"]["next_cursor"]
            .as_str()
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(paged, prefixed("w-", &EXPECTED_SEVEN));
}

async fn fetch_owner_window(
    fixture: &Fixture,
    owner: &str,
    epic: &str,
    limit: i64,
    cursor: Option<&str>,
) -> Value {
    let view = format!(
        "%7B%22surface%22%3A%22tickets%22%2C%22status_filter%22%3A%22all%22%2C%22tag_filter%22%3A%22all%22%2C%22group_by%22%3A%22none%22%2C%22order_by%22%3A%22priority%22%2C%22epic_id%22%3A%22{epic}%22%7D"
    );
    let mut path = format!("/v1/projects/{PROJECT}/tickets?view={view}&limit={limit}");
    if let Some(cur) = cursor {
        path.push_str(&format!("&cursor={cur}"));
    }
    let req = format!("GET {path} HTTP/1.1\r\nAuthorization: Bearer {owner}");
    let (status, wire) = fixture.request(&req, "").await;
    assert_eq!(status, 200, "{wire}");
    let body: Value = serde_json::from_str(&wire).unwrap();
    body["data"].clone()
}

fn window_ids(data: &Value) -> Vec<String> {
    data["tickets_page"]["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect()
}

async fn check_triage_parallel_suggest_order(fixture: &Fixture, worker: &str) {
    let ps_triage = "cl773-ps-triage";
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES($1,$2,'CORE-T2',1,'Parallel suggest priority triage')",
    )
    .bind(PROJECT)
    .bind(ps_triage)
    .execute(&fixture.pool)
    .await
    .unwrap();
    for (idx, (suffix, priority)) in MIXED_FIVE.into_iter().enumerate() {
        let id = format!("ps-{suffix}");
        insert_ticket(
            fixture,
            TicketSeed {
                id: &id,
                key: &format!("PS-{}", idx + 1),
                epic: EPIC,
                status: "queued",
                kind: None,
                priority,
                sort_order: idx as i64 + 1,
            },
        )
        .await;
        insert_triage_member(fixture, &format!("psm-{suffix}"), ps_triage, &id).await;
    }
    let reply = call_ok(
        fixture,
        worker,
        "triage_parallel_suggest",
        json!({"project_id": PROJECT, "triage_id": ps_triage}),
    )
    .await;
    let items: Vec<String> = reply["suggested_groups"]
        .as_array()
        .expect("suggested_groups array")
        .iter()
        .flat_map(|g| g["members"].as_array().into_iter().flatten())
        .filter_map(|t| t["task_id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(items, prefixed("ps-", &EXPECTED_FIVE), "{reply}");
}

fn assert_order(items: &Value, prefix: &str, expected: &[&str]) {
    let found: Vec<(&str, &str)> = items
        .as_array()
        .expect("items array")
        .iter()
        .filter_map(|row| {
            let id = row["task_id"].as_str()?;
            id.starts_with(prefix)
                .then(|| (id, row["priority"].as_str().unwrap_or("")))
        })
        .collect();
    let ids: Vec<String> = found.iter().map(|(id, _)| (*id).to_owned()).collect();
    assert_eq!(ids, prefixed(prefix, expected), "wrong order in {items}");
    let null_id = format!("{prefix}null");
    let null_priority = found
        .iter()
        .find(|(id, _)| *id == null_id)
        .map(|(_, prio)| *prio);
    assert_eq!(
        null_priority,
        Some("normal"),
        "NULL priority must render as normal"
    );
}

fn prefixed(prefix: &str, suffixes: &[&str]) -> Vec<String> {
    suffixes.iter().map(|s| format!("{prefix}{s}")).collect()
}
