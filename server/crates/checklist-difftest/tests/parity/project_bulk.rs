use super::tickets;
use crate::{
    assembly::{Assembly, json_response, response_json, send, sign},
    identity_fixture::PROJECT,
};
use reqwest::StatusCode;
use serde_json::{Map, Value, json};
use std::time::Duration;

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled bulk commands and a materialized receipt"
)]
async fn full_bulk_undo_replays_the_offloaded_receipt() {
    let swift = crate::assembly::reference::paired("scale-history");
    for (brief_bytes, include_snapshots) in [(512, true), (5_500, false)] {
        check_full_bulk_undo(brief_bytes, include_snapshots, swift.as_ref()).await;
    }
}

async fn check_full_bulk_undo(brief_bytes: i32, include_snapshots: bool, swift: Option<&Value>) {
    let server = Assembly::start().await;
    tickets::seed_project(&server).await;
    let (ids, edit) = change_bulk_tags(&server, brief_bytes, include_snapshots).await;
    let original = edit["command_id"].as_str().unwrap();
    check_offloaded_receipt(&server, original, &edit).await;
    let undone = undo_bulk_tags(&server, original, &ids).await;
    if let Some(swift) = swift {
        assert_eq!(edit["data"]["affected_count"], swift["bulk-200"][1]);
        assert_eq!(json!(undone), swift["undo-200"][1]);
    }
}

async fn change_bulk_tags(
    server: &Assembly,
    brief_bytes: i32,
    include_snapshots: bool,
) -> (Vec<String>, Value) {
    let owner = &server.db.owner;
    let created = server
        .owner_command(
            "tag_create",
            Some(PROJECT),
            &json!({"name":"Synthetic batch marker"}),
        )
        .await;
    let (_, tag) = response_json(created, StatusCode::OK).await;
    let tag = tag["data"]["id"].as_str().unwrap();
    let ids: Vec<String> = sqlx::query_scalar(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,readiness,kind,priority)
         SELECT $1,id,id,1,'epic','queued','Bulk member',repeat('x',$2),'ready','question','normal'
         FROM generate_series(1,200) AS n CROSS JOIN LATERAL (SELECT 'bulk-' || n::text AS id) AS numbered
         RETURNING id::text",
    )
    .bind(PROJECT)
    .bind(brief_bytes)
    .fetch_all(&server.db.pool)
    .await
    .unwrap();
    let edit = server
        .owner_command(
            "task_bulk_edit",
            Some(PROJECT),
            &json!({
                "tasks":bulk_tasks(&ids, 1),"changes":{"kind":"tags","add":[tag]},"preview":false,
            }),
        )
        .await;
    let (status, edit) = server.terminal(owner, Some(PROJECT), edit).await;
    assert_eq!(status, StatusCode::OK, "{}", edit["error"]["code"]);
    assert_eq!(edit["data"]["affected_count"], 200);
    assert_eq!(
        edit["data"]["rows"][0].get("before").is_some(),
        include_snapshots
    );
    (ids, edit)
}

fn bulk_tasks(ids: &[String], revision: i64) -> Vec<Value> {
    ids.iter()
        .map(|id| json!({"task_id":id,"expected_revision":revision}))
        .collect::<Vec<_>>()
}

async fn check_offloaded_receipt(server: &Assembly, original: &str, edit: &Value) {
    let owner = &server.db.owner;
    let (_, observed) = json_response(
        server.get_query(
            &format!("/v1/commands/{original}"),
            owner,
            &[("project_id", PROJECT)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(observed["data"], edit["data"]);
    let saved_offline: bool = sqlx::query_scalar(
        "SELECT payload_id IS NOT NULL FROM checklist.commands WHERE command_id=$1 AND project_id=$2",
    ).bind(original).bind(PROJECT).fetch_one(&server.db.pool).await.unwrap();
    assert!(
        saved_offline,
        "the original receipt must reach the durable payload path"
    );
}

async fn undo_bulk_tags(server: &Assembly, original: &str, ids: &[String]) -> i64 {
    let owner = &server.db.owner;
    let args = json!({"tasks":bulk_tasks(ids, 2),"original_command_id":original,"preview":false});
    let admission = server.mint(owner).await;
    let proof = server
        .owner_headers("task_bulk_undo", Some(PROJECT), &args, &admission)
        .await;
    let command = || {
        sign(
            server.command("task_bulk_undo", Some(PROJECT), &args, owner, &admission),
            owner,
            &proof,
            &server.db.owner_key,
        )
    };
    let (status, first) = server
        .terminal(owner, Some(PROJECT), send(command()).await)
        .await;
    assert_eq!(status, StatusCode::OK, "{}", first["error"]["code"]);
    assert_eq!(first["data"]["affected_count"], 200);
    let (status, replay) = server
        .terminal(owner, Some(PROJECT), send(command()).await)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first, replay);
    let undone: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2)
           AND revision=3 AND NOT EXISTS (SELECT FROM checklist.ticket_tags tt
               WHERE tt.project_id=checklist.tickets.project_id AND tt.ticket_id=checklist.tickets.id)",
    ).bind(PROJECT).bind(ids).fetch_one(&server.db.pool).await.unwrap();
    assert_eq!(undone, 200);
    undone
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled status remap and operation receipts across audit pages"
)]
async fn large_status_remap_matches_every_ticket_revision_and_publishes_ordered_audit() {
    const CASE: &str = include_str!("../../fixtures/3A/taxonomy-remap.json");
    let swift = crate::assembly::reference::paired("scale-history");
    let paired: Value = serde_json::from_str(CASE).unwrap();
    let step = |id| {
        paired
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap()
    };
    for count in [199_i64, 200, 1500] {
        check_status_remap(
            count,
            step("make-queued"),
            step("remap-conflict"),
            step("remap"),
            swift.as_ref(),
        )
        .await;
    }
}

async fn check_status_remap(
    count: i64,
    create_step: &Value,
    conflict_step: &Value,
    remap_step: &Value,
    swift: Option<&Value>,
) {
    let server = Assembly::start().await;
    tickets::seed_project(&server).await;
    let owner = &server.db.owner;
    let create = server
        .owner_command(
            "status_create",
            Some(PROJECT),
            &json!({
                "name":create_step["parameters"]["name"],"category":"queued",
            }),
        )
        .await;
    let (status, target) = server.terminal(owner, Some(PROJECT), create).await;
    assert_eq!(status, StatusCode::OK);
    let target = target["data"]["id"].as_str().unwrap();
    seed_remap_tickets(&server, count).await;
    let tasks: Vec<String> = (1..=count).map(|n| format!("remap-{n:04}")).collect();
    let revisions: Map<_, _> = tasks.iter().map(|id| (id.clone(), json!(1))).collect();
    let mut args = json!({"status_id":"queued","expected_revision":1,"remap_target_status_id":target,
        "expected_task_revisions":revisions});
    let head: i64 = sqlx::query_scalar("SELECT event_head FROM checklist.installation")
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
    if count == 1500 {
        check_incomplete_remap(&server, &mut args, &tasks, conflict_step, count).await;
    }
    let receipt = check_remap_receipt(&server, &args, remap_step, swift).await;
    if count == 199 {
        check_operation_waits(&server, &receipt).await;
    }
    check_remap_rows(&server, target, &tasks).await;
    check_remap_audit(&server, tasks, head, count, swift).await;
}

async fn check_remap_receipt(
    server: &Assembly,
    args: &Value,
    remap_step: &Value,
    swift: Option<&Value>,
) -> Value {
    let owner = &server.db.owner;
    let accepted = server
        .owner_command("status_retire", Some(PROJECT), args)
        .await;
    let (status, receipt) = server.terminal(owner, Some(PROJECT), accepted).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(receipt["data"]["retired"], remap_step["expect"][0]);
    if let Some(swift) = swift {
        assert_eq!(receipt["data"]["retired"], swift["remap-1500"][0]);
        assert_eq!(receipt["data"]["revision"], swift["remap-1500"][1]);
    }
    receipt
}

async fn seed_remap_tickets(server: &Assembly, count: i64) {
    sqlx::query(
        "INSERT INTO checklist.tickets
        (project_id,id,key,revision,epic_id,status_id,title,readiness,kind)
        SELECT $1,id,id,1,'epic','queued','Synthetic remap member','ready','question'
        FROM generate_series(1,$2::bigint) AS n
        CROSS JOIN LATERAL (SELECT 'remap-' || lpad(n::text,4,'0') AS id) AS numbered",
    )
    .bind(PROJECT)
    .bind(count)
    .execute(&server.db.pool)
    .await
    .unwrap();
}

async fn check_incomplete_remap(
    server: &Assembly,
    args: &mut Value,
    tasks: &[String],
    conflict_step: &Value,
    count: i64,
) {
    let owner = &server.db.owner;
    let last = tasks.last().unwrap();
    args["expected_task_revisions"]
        .as_object_mut()
        .unwrap()
        .remove(last);
    let omitted = server
        .owner_command("status_retire", Some(PROJECT), args)
        .await;
    let (status, failure) = server.terminal(owner, Some(PROJECT), omitted).await;
    assert!(!status.is_success());
    assert_eq!(failure["error"]["code"], conflict_step["code"]);
    args["expected_task_revisions"][last] = json!(2);
    let stale = server
        .owner_command("status_retire", Some(PROJECT), args)
        .await;
    let (status, failure) = server.terminal(owner, Some(PROJECT), stale).await;
    assert!(!status.is_success());
    assert_eq!(failure["error"]["code"], conflict_step["code"]);
    let untouched: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND status_id='queued' AND revision=1")
        .bind(PROJECT).fetch_one(&server.db.pool).await.unwrap();
    assert_eq!(untouched, count);
    args["expected_task_revisions"][last] = json!(1);
}

async fn check_operation_waits(server: &Assembly, receipt: &Value) {
    let owner = &server.db.owner;
    let mut writer = server.db.pool.begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    sqlx::query(
        "SELECT command_id FROM checklist.commands WHERE project_id=$1 AND command_id=$2 FOR UPDATE",
    )
    .bind(PROJECT)
    .bind(receipt["command_id"].as_str().unwrap())
    .execute(&mut *writer)
    .await
    .unwrap();
    let operation = receipt["operation_id"].as_str().unwrap();
    let ((_, observed), ()) = tokio::join!(
        server.wait_operation(owner, operation, Some(PROJECT), "5"),
        async {
            wait_for_receipt_lock(server, blocker).await;
            tokio::time::sleep(Duration::from_millis(650)).await;
            writer.commit().await.unwrap();
        }
    );
    assert_eq!(observed["wait"]["finished"], true);
    assert_eq!(observed["command_id"], receipt["command_id"]);
    assert_eq!(observed["data"], receipt["data"]);
    for seconds in ["0", "0.125", "60"] {
        let (_, replay) = server
            .wait_operation(owner, operation, Some(PROJECT), seconds)
            .await;
        assert_eq!(replay["wait"]["finished"], true, "wait_seconds={seconds}");
        assert_eq!(replay["data"], receipt["data"]);
    }
    let (_, invalid) = server
        .wait_operation(owner, operation, Some(PROJECT), "-1")
        .await;
    assert_eq!(invalid["error"]["code"], "INVALID_INPUT");
}

async fn wait_for_receipt_lock(server: &Assembly, blocker: i32) {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM pg_stat_activity
                  WHERE datname=current_database() AND wait_event_type='Lock'
                    AND query LIKE '%checklist.commands%FOR UPDATE%'
                    AND $1=ANY(pg_blocking_pids(pid)))",
            )
            .bind(blocker)
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("assembled receipt reader reached the locked command row");
}

async fn check_remap_rows(server: &Assembly, target: &str, tasks: &[String]) {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT id,status_id,revision::bigint FROM checklist.tickets
         WHERE project_id=$1 ORDER BY id",
    )
    .bind(PROJECT)
    .fetch_all(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), tasks.len());
    for ((id, status, revision), expected) in rows.iter().zip(tasks) {
        assert_eq!(id, expected);
        assert_eq!(status, target, "{id} retained the wrong status");
        assert_eq!(*revision, 2, "{id} has the wrong ticket revision");
    }
}

async fn check_remap_audit(
    server: &Assembly,
    tasks: Vec<String>,
    head: i64,
    count: i64,
    swift: Option<&Value>,
) {
    let history: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT seq,entity_id::text,entity_revision::bigint FROM checklist.events WHERE project_id=$1
         AND seq>$2 AND kind='status_remapped' ORDER BY seq",
    )
    .bind(PROJECT)
    .bind(head)
    .fetch_all(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(history.len(), tasks.len());
    if count == 1500
        && let Some(swift) = swift
    {
        let observed = swift["remap-history"][0]
            .as_array()
            .expect("Swift remap audit");
        let remaps: Vec<_> = observed
            .iter()
            .filter(|row| row[0] == "status_remapped")
            .collect();
        assert_eq!(remaps.len(), history.len());
        assert!(remaps.iter().all(|row| row[3] == true && row[4] == true));
    }
    for (offset, ((seq, changed, revision), expected)) in history.iter().zip(tasks).enumerate() {
        assert_eq!(*seq, head + i64::try_from(offset).unwrap() + 1);
        assert_eq!(changed, &expected);
        assert_eq!(*revision, 2, "{changed} has the wrong audit revision");
    }
    let final_head: i64 = sqlx::query_scalar("SELECT event_head FROM checklist.installation")
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
    assert_eq!(final_head, head + count + 1);
}
