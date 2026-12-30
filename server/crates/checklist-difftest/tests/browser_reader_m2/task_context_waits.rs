//! CL-739: ticket coordination waits load both directions in one statement. They must equal
//! what the per-direction `work_wait_list` loader returns, for one ticket and for several, and
//! waits in `task_context` must add only the batched ticket, Triage and session lookups.

use super::log_and_assert_budget;
use crate::caching_fixture::MeasuredFixture;
use crate::fixtures::PROJECT;
use checklist_store_projects::waits::{
    WaitFilter, load_task_waits, load_tasks_waits_map, load_waits_filtered,
};
use serde_json::{Value, json};

const OTHER_TICKET: &str = "ticket-cache-2";
const TRIAGE: &str = "triage-cache-waits";
/// The fixed lookups that hydrate any number of waits: tickets, Triages and sessions.
const HYDRATION_LOOKUPS: usize = 3;

/// Who waits on whom: `A` is the measured ticket, `B` the other ticket, `T` the Triage and
/// `S` the agent session. Columns: wait ID, waiting ticket, target, state and `created_at`;
/// `wait-a0`/`wait-a1` tie on `created_at`, `wait-b0` has none, and closed waits stay out.
const WAITS: [(&str, char, char, &str, Option<&str>); 7] = [
    ("wait-a1", 'A', 'B', "active", Some("2026-01-01T00:00:01Z")),
    ("wait-a0", 'A', 'T', "active", Some("2026-01-01T00:00:01Z")),
    ("wait-a2", 'A', 'S', "active", Some("2026-01-01T00:00:02Z")),
    (
        "wait-a3",
        'A',
        'B',
        "withdrawn",
        Some("2026-01-01T00:00:03Z"),
    ),
    ("wait-b1", 'B', 'A', "active", Some("2026-01-01T00:00:04Z")),
    ("wait-b0", 'B', 'A', "active", None),
    (
        "wait-b2",
        'B',
        'A',
        "released",
        Some("2026-01-01T00:00:05Z"),
    ),
];

fn wait_details(task: &str, target_role: char, target: &str, session: &str) -> Value {
    let kind = match target_role {
        'T' => "triage",
        'S' => "session",
        _ => "ticket",
    };
    let mut details = json!({
        "wait_kind": "coordination_wait",
        "waiter": {"kind": "ticket_handler", "task_id": task},
        "target": {"kind": kind, "id": target},
        "reason": format!("{task} waits on {target}"),
        "responsible_party": {"kind": "role", "role": "coordinator"},
        "release_event": "completion"
    });
    match target_role {
        // A session-bound waiter covers the session lookup on the waiter side too.
        'T' => {
            details["waiter"] = json!({"kind": "session", "session_id": session,
                "authorization_generation": 1, "task_id": task});
        }
        'S' => details["target"]["authorization_generation"] = json!(1),
        _ => {}
    }
    details
}

async fn seed(m: &MeasuredFixture) {
    sqlx::query(
        "INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,title,brief,status_id,kind,priority,readiness,
           archived,trashed,purged,details,created_at,updated_at)
         VALUES ($1,$2,'CA-2',1,'epic-cache-1','Other ticket','waits','status-active','work','normal','ready',
           false,false,false,'{}',clock_timestamp(),clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(OTHER_TICKET)
    .execute(&m.f.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.triages (project_id,id,key,revision,name) VALUES ($1,$2,'CA-T9',1,'Wait Triage')")
        .bind(PROJECT)
        .bind(TRIAGE)
        .execute(&m.f.pool)
        .await
        .unwrap();
    let session = m.agent.issuer_id.as_str();
    let id_of = |role| match role {
        'A' => m.ticket_id.as_str(),
        'B' => OTHER_TICKET,
        'T' => TRIAGE,
        _ => session,
    };
    for (id, waiter, target, state, created_at) in WAITS {
        let (task, target_id) = (id_of(waiter), id_of(target));
        sqlx::query(
            "INSERT INTO checklist.workflow_records
               (id,project_id,task_id,family,revision,parent_id,state,created_at,details)
             VALUES ($1,$2,$3,'coordination_wait',1,$4,$5,$6::timestamptz,$7)",
        )
        .bind(id)
        .bind(PROJECT)
        .bind(task)
        .bind(target_id)
        .bind(state)
        .bind(created_at)
        .bind(wait_details(task, target, target_id, session))
        .execute(&m.f.pool)
        .await
        .unwrap();
    }
}

async fn task_context(m: &MeasuredFixture) -> Value {
    let args = json!({"task_id": m.ticket_id});
    m.f.service
        .workflow_read(&m.agent.access_token, Some(PROJECT), "task_context", &args)
        .await
        .unwrap()
}

/// Measure a warm `task_context`: the first read fills the ticket cache and prepares statements.
async fn measured_task_context(
    m: &MeasuredFixture,
    label: &str,
    max_stmts: usize,
) -> (Value, usize) {
    task_context(m).await;
    m.proxy.counts.reset();
    let context = task_context(m).await;
    log_and_assert_budget(label, &m.proxy.counts, max_stmts);
    (context, m.proxy.counts.statements())
}

/// One ticket's waits from the untouched per-direction statements of `work_wait_list`.
async fn per_direction(conn: &mut sqlx::PgConnection, task: &str) -> Value {
    let filter = WaitFilter {
        project_id: PROJECT,
        task_id: Some(task),
        triage_id: None,
        waiter_session_id: None,
        direction: "both",
        include_closed: false,
    };
    let (outgoing, incoming) = load_waits_filtered(conn, &filter).await.unwrap();
    json!({"outgoing": outgoing, "incoming": incoming})
}

/// The per-direction oracle for the measured ticket, after checking that one-statement
/// loads for one ticket and for both tickets at once match it exactly.
async fn checked_waits(m: &MeasuredFixture) -> Value {
    let mut conn = m.f.pool.acquire().await.unwrap();
    let tickets = [m.ticket_id.clone(), OTHER_TICKET.to_owned()];
    let (mut outgoing, mut incoming) = load_tasks_waits_map(&mut conn, PROJECT, &tickets)
        .await
        .unwrap();
    for task in &tickets {
        let expected = per_direction(&mut conn, task).await;
        let mapped = json!({
            "outgoing": outgoing.remove(task).unwrap_or_default(),
            "incoming": incoming.remove(task).unwrap_or_default(),
        });
        assert_eq!(mapped, expected, "load_tasks_waits_map for {task}");
        let single = load_task_waits(&mut conn, PROJECT, task).await.unwrap();
        assert_eq!(single, expected, "load_task_waits for {task}");
    }
    per_direction(&mut conn, &m.ticket_id).await
}

fn ids(waits: &Value, direction: &str) -> Vec<String> {
    waits[direction]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].as_str().unwrap().to_owned())
        .collect()
}

#[checklist_test_pg::pg_test]
async fn cl739_task_context_reads_both_wait_directions_in_one_statement() {
    let m = MeasuredFixture::new().await;
    let (empty, without_waits) = measured_task_context(&m, "task_context(no waits)", 22).await;
    assert_eq!(
        empty["coordination_waits"],
        json!({"outgoing": [], "incoming": []})
    );

    seed(&m).await;
    let expected = checked_waits(&m).await;
    assert_eq!(
        ids(&expected, "outgoing"),
        ["wait-a0", "wait-a1", "wait-a2"]
    );
    assert_eq!(ids(&expected, "incoming"), ["wait-b1", "wait-b0"]);

    let max = without_waits + HYDRATION_LOOKUPS;
    let (context, with_waits) =
        measured_task_context(&m, "task_context(waits, every target kind)", max).await;
    assert_eq!(
        context["coordination_waits"], expected,
        "task_context waits must match the per-direction loader"
    );
    eprintln!(
        "MEASURE waits added {} statements",
        with_waits - without_waits
    );
}
