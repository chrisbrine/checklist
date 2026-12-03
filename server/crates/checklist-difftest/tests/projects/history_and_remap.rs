use super::*;

use crate::identity_fixture::OWNER_PRINCIPAL;
use checklist_store_activity_service::events::{Position, bootstrap_events, read_events};
use checklist_store_admission::{Access, Authorize, Caller, IssuerKind, Scope};
use checklist_store_core::Error;
use checklist_store_runtime::base::fixture::primary;

struct FixtureEvents;
impl Authorize for FixtureEvents {
    async fn authorize(
        &self,
        _: &mut sqlx::PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        assert_eq!(caller.principal(), OWNER_PRINCIPAL);
        assert_eq!((scope, access), (Scope::Installation, Access::Events));
        Ok(())
    }
}

pub(crate) async fn epic_delete_resets_event_cursor() {
    let server = Server::start().await;
    let store = &server.fixture.store;
    let owner = &server.fixture.owner;
    let (authority_epoch, initial_floor): (i64, i64) =
        sqlx::query_as("SELECT authority_epoch, event_floor FROM checklist.installation")
            .fetch_one(&server.fixture.pool)
            .await
            .unwrap();
    let caller = Caller::Issuer {
        principal: OWNER_PRINCIPAL,
        id: &owner.issuer_id,
        kind: IssuerKind::OwnerDevice,
        generation: owner.issuer_generation.parse().unwrap(),
        authority_epoch,
    };
    let scope = Scope::Installation;

    let project = server
        .invoke(
            "project_create",
            &json!({"name":"Cursor fixture","key_prefix":"CF"}),
        )
        .await;
    let project = project["data"]["id"].as_str().unwrap();
    let (cursor, ()) =
        bootstrap_events(primary(store), caller, scope, &FixtureEvents, async |_| {
            Ok(())
        })
        .await
        .unwrap();
    let epic = create_epic(&server, project, "Remove").await;
    let epic = epic["data"]["id"].as_str().unwrap();
    let kept = create_epic(&server, project, "Keep").await;
    let kept = kept["data"]["id"].as_str().unwrap();

    let mut args = json!({"project_id":project,"epic_id":epic,"expected_revision":2});
    assert_failed_delete_preserves_cursor(&server, caller, cursor, &args, epic, kept).await;

    args["expected_revision"] = json!(1);
    let deleted = server.invoke("epic_delete", &args).await;
    assert_eq!(deleted["data"]["deleted"], true, "{deleted}");
    let error = read_events(
        primary(store),
        caller,
        scope,
        cursor,
        &FixtureEvents,
        |_| true,
    )
    .await
    .expect_err("deletion left a hole after this cursor");
    assert_eq!(error.code(), "CURSOR_RESET");
    let floor: i64 = sqlx::query_scalar("SELECT event_floor FROM checklist.installation")
        .fetch_one(&server.fixture.pool)
        .await
        .unwrap();
    assert_eq!(floor, initial_floor);
}

async fn create_epic(server: &Server, project: &str, name: &str) -> Value {
    server
        .invoke("epic_create", &json!({"project_id":project,"name":name}))
        .await
}

async fn assert_failed_delete_preserves_cursor(
    server: &Server,
    caller: Caller<'_>,
    cursor: Position,
    args: &Value,
    epic: &str,
    kept: &str,
) {
    let refused = server.invoke("epic_delete", args).await;
    assert_eq!(refused["error"]["code"], "REVISION_CONFLICT");
    let page = read_events(
        primary(&server.fixture.store),
        caller,
        Scope::Installation,
        cursor,
        &FixtureEvents,
        |_| true,
    )
    .await
    .expect("refused deletion keeps the cursor valid");
    assert!(page.caught_up);
    assert_eq!(
        page.changes
            .iter()
            .map(|change| change.entity_id.as_deref())
            .collect::<Vec<_>>(),
        [Some(epic), Some(kept)]
    );
}

pub(crate) async fn event_page_boundaries() {
    let server = Server::start().await;
    let (project, _, status, ids) = seed_tickets(&server, 200).await;
    let epic = server
        .invoke(
            "epic_create",
            &json!({"project_id":project,"name":"Destination"}),
        )
        .await;
    let epic = &epic["data"]["id"];
    for count in [99, 100, 200] {
        assert_paged_status_events(&server, project.as_str().unwrap(), &ids, count).await;
    }
    assert_move_and_undo_order(&server, project.as_str().unwrap(), &ids, epic).await;
    assert_late_event_error_rolls_back(&server, project.as_str().unwrap()).await;
    assert!(status.is_string());
}

async fn assert_paged_status_events(server: &Server, project: &str, ids: &[String], count: usize) {
    let db = &server.fixture.pool;
    let revisions: Vec<i64> = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 ORDER BY storage_order",
    )
    .bind(project)
    .fetch_all(db)
    .await
    .unwrap();
    let tasks: Vec<_> = ids
        .iter()
        .zip(revisions)
        .take(count)
        .map(|(id, revision)| json!({"task_id":id,"expected_revision":revision}))
        .collect();
    let head = event_head(server).await;
    let result = server.invoke("task_bulk_edit", &json!({"project_id":project,"tasks":tasks,
        "preview":false,"changes":{"kind":"status","action":"defer","reason":"Fixture page boundary"}})).await;
    assert_eq!(result["data"]["affected_count"], count, "{result}");
    let history: Vec<(i64,String, Option<String>)> = sqlx::query_as(
        "SELECT seq,kind,entity_id::text FROM checklist.events WHERE project_id=$1 AND seq>$2 ORDER BY seq",
    ).bind(project).bind(head).fetch_all(db).await.unwrap();
    assert_eq!(history.len(), count * 2 + 1);
    for (index, rows) in history[..count * 2].chunks_exact(2).enumerate() {
        assert_eq!(
            rows[0],
            (
                head + 2 * index as i64 + 1,
                "task_transitioned".into(),
                Some(ids[index].clone())
            )
        );
        assert_eq!(
            rows[1],
            (
                head + 2 * index as i64 + 2,
                "task_bulk_changed".into(),
                Some(ids[index].clone())
            )
        );
    }
    assert_eq!(
        history.last().unwrap(),
        &(head + 2 * count as i64 + 1, "task_bulk_edit".into(), None)
    );
}

async fn assert_move_and_undo_order(server: &Server, project: &str, ids: &[String], epic: &Value) {
    let db = &server.fixture.pool;
    let revisions: Vec<i64> = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 ORDER BY storage_order",
    )
    .bind(project)
    .fetch_all(db)
    .await
    .unwrap();
    let selection = |delta: i64| {
        ids.iter()
            .zip(&revisions)
            .take(100)
            .map(|(id, revision)| json!({"task_id":id,"expected_revision":revision+delta}))
            .collect::<Vec<_>>()
    };
    let original = event_head(server).await;
    let moved = server
        .invoke(
            "task_bulk_edit",
            &json!({"project_id":project,"tasks":selection(0),
        "preview":false,"changes":{"kind":"epic","epic_id":epic}}),
        )
        .await;
    assert_eq!(moved["data"]["affected_count"], 100, "{moved}");
    let undone = server
        .invoke(
            "task_bulk_undo",
            &json!({"project_id":project,"tasks":selection(1),
        "original_command_id":moved["command_id"],"preview":false}),
        )
        .await;
    assert_eq!(undone["data"]["affected_count"], 100, "{undone}");
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM checklist.events WHERE project_id=$1 AND seq>$2 ORDER BY seq",
    )
    .bind(project)
    .bind(original)
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(kinds, expected_epic_move_and_undo_events());
}

fn expected_epic_move_and_undo_events() -> Vec<&'static str> {
    [
        "epic_task_moved_out",
        "epic_member_move",
        "task_bulk_changed",
    ]
    .repeat(100)
    .into_iter()
    .chain(["task_bulk_edit"])
    .chain(
        [
            "epic_task_moved_out",
            "epic_member_move",
            "task_bulk_undone",
        ]
        .repeat(100),
    )
    .chain(["task_bulk_undo"])
    .collect()
}

async fn assert_late_event_error_rolls_back(server: &Server, project: &str) {
    let db = &server.fixture.pool;
    // Reject member 101's ordinary event, after the first 200 inserts.
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.fixture_fail_late_event() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF NEW.kind='task_transitioned' AND NEW.entity_id =
          (SELECT id FROM checklist.tickets WHERE project_id=NEW.project_id AND key='SF-101')
        THEN RAISE EXCEPTION 'fixture rejects second event page'; END IF; RETURN NEW; END; $$;
        CREATE TRIGGER fixture_fail_late_event BEFORE INSERT ON checklist.events
        FOR EACH ROW EXECUTE FUNCTION checklist.fixture_fail_late_event();",
    )
    .execute(db)
    .await
    .unwrap();
    let before = event_head(server).await;
    let reserved: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.event_ids")
        .fetch_one(db)
        .await
        .unwrap();
    let revisions: Vec<(String,i64)> = sqlx::query_as(
        "SELECT id::text,revision::bigint FROM checklist.tickets WHERE project_id=$1 ORDER BY storage_order",
    ).bind(project).fetch_all(db).await.unwrap();
    let tasks: Vec<_> = revisions
        .iter()
        .map(|(id, rev)| json!({"task_id":id,"expected_revision":rev}))
        .collect();
    let failed = server
        .invoke(
            "task_bulk_edit",
            &json!({"project_id":project,"tasks":tasks,
        "preview":false,"changes":{"kind":"status","action":"queue","reason":"Atomic rollback"}}),
        )
        .await;
    assert_eq!(failed["error"]["code"], "STORE_UNAVAILABLE", "{failed}");
    assert_eq!(event_head(server).await, before);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM checklist.event_ids")
            .fetch_one(db)
            .await
            .unwrap(),
        reserved
    );
    let after: Vec<(String,i64)> = sqlx::query_as(
        "SELECT id::text,revision::bigint FROM checklist.tickets WHERE project_id=$1 ORDER BY storage_order",
    ).bind(project).fetch_all(db).await.unwrap();
    assert_eq!(after, revisions);
}

pub(crate) async fn remap_boundaries() {
    let server = Server::start().await;
    for count in [199, 200, 1500] {
        let (project, _, source, ids) = seed_tickets(&server, count).await;
        let target = server
            .invoke(
                "status_create",
                &json!({"project_id":project,"name":"Replacement","category":"queued"}),
            )
            .await;
        let mut args = json!({"project_id":project,"status_id":source,"remap_target_status_id":target["data"]["id"],"expected_revision":1,
            "expected_task_revisions": ids.iter().map(|id| (id.clone(),json!(1))).collect::<Map<_,_>>()});
        let last = ids.last().unwrap();
        let head = event_head(&server).await;
        if count == 1500 {
            assert_remap_conflicts(
                &server,
                project.as_str().unwrap(),
                source.as_str().unwrap(),
                last,
                head,
                &mut args,
            )
            .await;
        }
        let result = server.invoke("status_retire", &args).await;
        assert_eq!(result["data"]["retired"], true, "{result}");
        let history: Vec<String> = sqlx::query_scalar(
            "SELECT entity_id::text FROM checklist.events WHERE project_id=$1 AND seq>$2 AND kind='status_remapped' ORDER BY seq",
        ).bind(project.as_str()).bind(head).fetch_all(&server.fixture.pool).await.unwrap();
        assert_eq!(history, ids);
        assert_eq!(event_head(&server).await, head + i64::from(count) + 1);
    }
}

async fn assert_remap_conflicts(
    server: &Server,
    project: &str,
    source: &str,
    last: &str,
    head: i64,
    args: &mut Value,
) {
    assert_missing_and_stale_remap_revisions(server, last, args).await;
    let call = server.signed("status_retire", args).await;
    let pending = server.accept(call).await;
    let db = &server.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state)
        VALUES($1,'fixture-late-claim',1,$2,'implement','active')",
    )
    .bind(project)
    .bind(last)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET active_attempt_id='fixture-late-claim'
        WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(last)
    .execute(db)
    .await
    .unwrap();
    let claim = server.finish(&pending).await;
    assert_eq!(claim["error"]["code"], "CLAIM_CONFLICT");
    assert_eq!(event_head(server).await, head);
    let untouched: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND status_id=$2 AND revision=1",
    ).bind(project).bind(source).fetch_one(db).await.unwrap();
    assert_eq!(untouched, 1500);
    sqlx::query(
        "UPDATE checklist.tickets SET active_attempt_id=NULL WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(last)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.attempts SET state='released' WHERE project_id=$1 AND id='fixture-late-claim'")
        .bind(project).execute(db).await.unwrap();
}

async fn assert_missing_and_stale_remap_revisions(server: &Server, last: &str, args: &mut Value) {
    args["expected_task_revisions"]
        .as_object_mut()
        .unwrap()
        .remove(last);
    let omitted = server.invoke("status_retire", args).await;
    assert_eq!(omitted["error"]["code"], "REVISION_CONFLICT");
    args["expected_task_revisions"][last] = json!(2);
    let stale = server.invoke("status_retire", args).await;
    assert_eq!(stale["error"]["code"], "REVISION_CONFLICT");
    assert_eq!(stale["error"]["details"], json!({"current_revision":1}));
    args["expected_task_revisions"][last] = json!(1);
}

pub(crate) async fn measure_project_writes() {
    let mode = std::env::var("CHECKLIST_3A_MEASUREMENT").unwrap_or_else(|_| "bulk".into());
    let server = Server::start().await;
    let (project, _, status, ids) = seed_tickets(&server, 1500).await;
    if mode == "remap" {
        measure_remap(&server, &project, &status, ids).await;
    } else {
        measure_bulk_writes(&server, project.as_str().unwrap(), &ids, &mode).await;
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(peak) = status.lines().find(|line| line.starts_with("VmHWM:"))
    {
        println!("Rust fixture process peak RSS {peak}");
    }
}

async fn measure_remap(server: &Server, project: &Value, status: &Value, ids: Vec<String>) {
    let target = server
        .invoke(
            "status_create",
            &json!({
                "project_id":project,"name":"Replacement","category":"queued",
            }),
        )
        .await;
    let revisions: Map<_, _> = ids.into_iter().map(|id| (id, json!(1))).collect();
    let started = std::time::Instant::now();
    let result = server
        .invoke(
            "status_retire",
            &json!({
                "project_id":project,"status_id":status,"expected_revision":1,
                "remap_target_status_id":target["data"]["id"],"expected_task_revisions":revisions,
            }),
        )
        .await;
    assert_eq!(result["data"]["retired"], true, "{result}");
    println!("1500 member remap end-to-end: {:?}", started.elapsed());
}

async fn measure_bulk_writes(server: &Server, project: &str, ids: &[String], mode: &str) {
    let batch = match mode {
        "bulk" => 200,
        "compare" => 50,
        _ => panic!("unknown benchmark"),
    };
    let tag = server
        .invoke(
            "tag_create",
            &json!({"project_id":project,"name":"Benchmark"}),
        )
        .await;
    let tag = &tag["data"]["id"];
    assert!(tag.is_string());
    let mut total = Duration::ZERO;
    let mut holds = Vec::new();
    for (index, chunk) in ids.chunks(batch).enumerate() {
        let tasks = task_selection(chunk, 1);
        let args = json!({"project_id":project,"tasks":tasks,"preview":false,"changes":{"kind":"tags","add":[tag]}});
        let send = server.signed("task_bulk_edit", &args).await;
        let mut observation = server.fixture.pool.acquire().await.unwrap();
        let start = std::time::Instant::now();
        let (result, hold) = tokio::join!(
            send.send(),
            measure_fence_hold(&mut observation, project, start)
        );
        let result: Value =
            serde_json::from_slice(&result.unwrap().bytes().await.unwrap()).unwrap();
        assert_eq!(result["data"]["affected_count"], chunk.len(), "{result}");
        let elapsed = start.elapsed();
        total += elapsed;
        holds.push(hold);
        if mode == "bulk" {
            println!(
                "bulk batch {}: {elapsed:?}; observed project fence hold {hold:?}",
                index + 1
            );
        }
    }
    holds.sort_unstable();
    println!(
        "1500 bulk members across {} commands: {total:?}; median observed project fence hold {:?}",
        holds.len(),
        holds[holds.len() / 2]
    );
}

async fn measure_fence_hold(
    observation: &mut sqlx::PgConnection,
    project: &str,
    start: std::time::Instant,
) -> Duration {
    let until = start + Duration::from_secs(10);
    loop {
        let attempt = sqlx::query_scalar::<_, String>("SELECT project_id::text FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE NOWAIT")
            .bind(project).fetch_one(&mut *observation).await;
        match attempt {
            Ok(_) if std::time::Instant::now() < until => {
                tokio::time::sleep(Duration::from_millis(3)).await
            }
            Err(error)
                if error.as_database_error().and_then(|e| e.code()).as_deref() == Some("55P03") =>
            {
                break;
            }
            value => panic!("could not observe work fence: {value:?}"),
        }
    }
    let locked = std::time::Instant::now();
    sqlx::query(
        "SELECT project_id FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project)
    .execute(&mut *observation)
    .await
    .unwrap();
    locked.elapsed()
}
