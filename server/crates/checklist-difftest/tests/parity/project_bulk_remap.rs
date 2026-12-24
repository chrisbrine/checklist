use super::tickets;
use crate::{assembly::Assembly, identity_fixture::PROJECT};
use reqwest::StatusCode;
use serde_json::{Map, Value, json};
use std::time::Duration;

pub(super) async fn run() {
    const CASE: &str = include_str!("../../fixtures/3A/taxonomy-remap.json");
    let swift = crate::assembly::reference::paired("scale-history");
    let paired: Value = serde_json::from_str(CASE).unwrap();
    let rows = paired.as_array().unwrap();
    let step = |id| rows.iter().find(|row| row["id"] == id).unwrap();
    for count in [199_i64, 200, 1500] {
        let steps = [step("make-queued"), step("remap-conflict"), step("remap")];
        check_status_remap(count, steps, swift.as_ref()).await;
    }
}

async fn check_status_remap(count: i64, steps: [&Value; 3], swift: Option<&Value>) {
    let server = Assembly::start().await;
    tickets::seed_project(&server).await;
    let (owner, p) = (&server.db.owner, Some(PROJECT));
    let create_args = json!({"name":steps[0]["parameters"]["name"],"category":"queued"});
    let create = server.owner_command("status_create", p, &create_args).await;
    let (status, target) = server.terminal(owner, p, create).await;
    assert_eq!(status, StatusCode::OK);
    let target = target["data"]["id"].as_str().unwrap();
    seed_remap_tickets(&server, count).await;
    let tasks: Vec<String> = (1..=count).map(|n| format!("remap-{n:04}")).collect();
    let revisions: Map<_, _> = tasks.iter().map(|id| (id.clone(), json!(1))).collect();
    let mut args = json!({"status_id":"queued","expected_revision":1,
        "remap_target_status_id":target,"expected_task_revisions":revisions});
    let head = event_head(&server).await;
    if count == 1500 {
        check_incomplete_remap(&server, &mut args, &tasks, steps[1], count).await;
    }
    let receipt = check_remap_receipt(&server, &args, steps[2], swift).await;
    if count == 199 {
        check_operation_waits(&server, &receipt).await;
    }
    check_remap_rows(&server, target, &tasks).await;
    check_remap_audit(&server, tasks, head, count, swift).await;
}

async fn event_head(server: &Assembly) -> i64 {
    sqlx::query_scalar("SELECT event_head FROM checklist.installation")
        .fetch_one(&server.db.pool)
        .await
        .unwrap()
}

async fn check_remap_receipt(
    server: &Assembly,
    args: &Value,
    remap_step: &Value,
    swift: Option<&Value>,
) -> Value {
    let p = Some(PROJECT);
    let accepted = server.owner_command("status_retire", p, args).await;
    let (status, receipt) = server.terminal(&server.db.owner, p, accepted).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(receipt["data"]["retired"], remap_step["expect"][0]);
    if let Some(swift) = swift {
        assert_eq!(receipt["data"]["retired"], swift["remap-1500"][0]);
        assert_eq!(receipt["data"]["revision"], swift["remap-1500"][1]);
    }
    receipt
}

async fn seed_remap_tickets(server: &Assembly, count: i64) {
    let q = "INSERT INTO checklist.tickets
        (project_id,id,key,revision,epic_id,status_id,title,readiness,kind)
        SELECT $1,id,id,1,'epic','queued','Synthetic remap member','ready','question'
        FROM generate_series(1,$2::bigint) AS n
        CROSS JOIN LATERAL (SELECT 'remap-' || lpad(n::text,4,'0') AS id) AS numbered";
    sqlx::query(q)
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
    conflict: &Value,
    count: i64,
) {
    let (owner, p, last) = (&server.db.owner, Some(PROJECT), tasks.last().unwrap());
    args["expected_task_revisions"]
        .as_object_mut()
        .unwrap()
        .remove(last);
    let omitted = server.owner_command("status_retire", p, args).await;
    let (status, failure) = server.terminal(owner, p, omitted).await;
    assert!(!status.is_success());
    assert_eq!(failure["error"]["code"], conflict["code"]);
    args["expected_task_revisions"][last] = json!(2);
    let stale = server.owner_command("status_retire", p, args).await;
    let (status, failure) = server.terminal(owner, p, stale).await;
    assert!(!status.is_success());
    assert_eq!(failure["error"]["code"], conflict["code"]);
    let q = "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND status_id='queued' AND revision=1";
    let untouched: i64 = sqlx::query_scalar(q)
        .bind(PROJECT)
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
    assert_eq!(untouched, count);
    args["expected_task_revisions"][last] = json!(1);
}

async fn check_operation_waits(server: &Assembly, receipt: &Value) {
    let (owner, p) = (&server.db.owner, Some(PROJECT));
    let mut writer = server.db.pool.begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    let q = "SELECT command_id FROM checklist.commands WHERE project_id=$1 AND command_id=$2 FOR UPDATE";
    let cmd = receipt["command_id"].as_str().unwrap();
    sqlx::query(q)
        .bind(PROJECT)
        .bind(cmd)
        .execute(&mut *writer)
        .await
        .unwrap();
    let op = receipt["operation_id"].as_str().unwrap();
    let ((_, observed), ()) = tokio::join!(server.wait_operation(owner, op, p, "5"), async {
        wait_for_receipt_lock(server, blocker).await;
        tokio::time::sleep(Duration::from_millis(650)).await;
        writer.commit().await.unwrap();
    });
    assert_eq!(observed["wait"]["finished"], true);
    assert_eq!(observed["command_id"], receipt["command_id"]);
    assert_eq!(observed["data"], receipt["data"]);
    for seconds in ["0", "0.125", "60"] {
        let (_, replay) = server.wait_operation(owner, op, p, seconds).await;
        assert_eq!(replay["wait"]["finished"], true, "wait_seconds={seconds}");
        assert_eq!(replay["data"], receipt["data"]);
    }
    let (_, invalid) = server.wait_operation(owner, op, p, "-1").await;
    assert_eq!(invalid["error"]["code"], "INVALID_INPUT");
}

async fn wait_for_receipt_lock(server: &Assembly, blocker: i32) {
    let q = "SELECT EXISTS (SELECT FROM pg_stat_activity
        WHERE datname=current_database() AND wait_event_type='Lock'
          AND query LIKE '%checklist.commands%FOR UPDATE%'
          AND $1=ANY(pg_blocking_pids(pid)))";
    tokio::time::timeout(Duration::from_secs(4), async {
        while !sqlx::query_scalar::<_, bool>(q)
            .bind(blocker)
            .fetch_one(&server.db.pool)
            .await
            .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("assembled receipt reader reached the locked command row");
}

async fn check_remap_rows(server: &Assembly, target: &str, tasks: &[String]) {
    let q = "SELECT id,status_id,revision::bigint FROM checklist.tickets WHERE project_id=$1 ORDER BY id";
    let rows: Vec<(String, String, i64)> = sqlx::query_as(q)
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
    let q = "SELECT seq,entity_id::text,entity_revision::bigint FROM checklist.events
        WHERE project_id=$1 AND seq>$2 AND kind='status_remapped' ORDER BY seq";
    let history: Vec<(i64, String, i64)> = sqlx::query_as(q)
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
            .filter(|r| r[0] == "status_remapped")
            .collect();
        assert_eq!(remaps.len(), history.len());
        assert!(remaps.iter().all(|r| r[3] == true && r[4] == true));
    }
    for (offset, ((seq, changed, revision), expected)) in history.iter().zip(tasks).enumerate() {
        assert_eq!(*seq, head + i64::try_from(offset).unwrap() + 1);
        assert_eq!(changed, &expected);
        assert_eq!(*revision, 2, "{changed} has the wrong audit revision");
    }
    assert_eq!(event_head(server).await, head + count + 1);
}
