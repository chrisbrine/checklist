use crate::assembly::{Assembly, response_json};
use reqwest::StatusCode;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

// Fixtures name historical inputs rather than copying whole stores. The
// assembled route still supplies every result and cursor being compared.
pub(super) async fn seed_observation(
    server: &Assembly,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> Value {
    let pool = &server.db.pool;
    match method {
        "fixture_activate" => activate_ticket(pool, project, args).await,
        "fixture_triage" => return create_triage(pool, project, args).await,
        "fixture_order" => order_tickets(pool, project, args).await,
        "fixture_record" if args["family"] == "message" => {
            create_message(pool, project, args).await
        }
        "fixture_record" if args["family"] == "note_ref" => {
            create_note_reference(pool, project, args).await
        }
        "fixture_epic_revision" => change_epic_revision(pool, project, args).await,
        "fixture_event" => create_event(server, project, args).await,
        "fixture_request" => create_request(pool, project, args).await,
        "fixture_concurrent" => return concurrent_epic_delete(server, project, args).await,
        _ => panic!("fixture requires an unregistered seed step {method}"),
    }
    json!({})
}
async fn activate_ticket(pool: &PgPool, project: Option<&str>, args: &Value) {
    let changed = sqlx::query(
        "UPDATE checklist.tickets SET status_id=(
            SELECT id FROM checklist.statuses WHERE project_id=$1 AND category='active'
         ) WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(args["task_id"].as_str())
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(changed.rows_affected(), 1);
}

async fn create_triage(pool: &PgPool, project: Option<&str>, args: &Value) -> Value {
    let id = Uuid::new_v4().to_string();
    let mut tx = pool.begin().await.unwrap();
    let (prefix, number): (String, i64) = sqlx::query_as(
        "UPDATE checklist.projects SET next_triage_number=next_triage_number+1
         WHERE id=$1 RETURNING key_prefix,next_triage_number-1",
    )
    .bind(project)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let tasks = args["task_ids"].as_array().unwrap();
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,details)
         VALUES($1,$2,$3,$4,$5,$6)",
    )
    .bind(project)
    .bind(&id)
    .bind(format!("{prefix}-T{number}"))
    .bind(tasks.len() as i64 + 1)
    .bind(args["name"].as_str())
    .bind(json!({"purpose":args["purpose"]}))
    .execute(&mut *tx)
    .await
    .unwrap();
    for task in tasks {
        sqlx::query(
            "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
             VALUES($1,$2,1,$3,$4,statement_timestamp())",
        )
        .bind(project)
        .bind(Uuid::new_v4().to_string())
        .bind(&id)
        .bind(task.as_str())
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    json!({"id":id})
}

async fn order_tickets(pool: &PgPool, project: Option<&str>, args: &Value) {
    let tickets: Vec<&str> = args["task_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task.as_str().unwrap())
        .collect();
    let changed = sqlx::query(
        "UPDATE checklist.tickets t SET sort_order=o.ordinal-1
         FROM unnest($2::text[]) WITH ORDINALITY AS o(task_id,ordinal)
         WHERE t.project_id=$1 AND t.id=o.task_id",
    )
    .bind(project)
    .bind(&tickets)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(changed.rows_affected(), tickets.len() as u64);
}

async fn create_message(pool: &PgPool, project: Option<&str>, args: &Value) {
    let mut body = args["body"].as_str().unwrap_or_default().to_owned();
    if let Some(extra) = args["body_size"].as_u64() {
        body.push_str(&"x".repeat(usize::try_from(extra).unwrap()));
    }
    sqlx::query(
        "INSERT INTO checklist.messages
          (id,project_id,task_id,revision,author,author_kind,origin,kind,effective_audience,body,created_at)
         VALUES($1,$2,$3,1,'synthetic','system','system','note','all',$4,statement_timestamp())",
    ).bind(Uuid::new_v4().to_string()).bind(project).bind(args["task_id"].as_str())
    .bind(body).execute(pool).await.unwrap();
}

async fn create_note_reference(pool: &PgPool, project: Option<&str>, args: &Value) {
    let target = args["target"].as_str().unwrap();
    let reference = if args["nested_key"] == true {
        json!({(target):true})
    } else {
        json!({"value":target})
    };
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,revision,family,details)
         VALUES($1,$2,1,'fixture_note_ref',$3)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(project)
    .bind(json!({"nested":reference}))
    .execute(pool)
    .await
    .unwrap();
}

async fn change_epic_revision(pool: &PgPool, project: Option<&str>, args: &Value) {
    let changed =
        sqlx::query("UPDATE checklist.epics SET revision=$3 WHERE project_id=$1 AND id=$2")
            .bind(project)
            .bind(args["epic_id"].as_str())
            .bind(args["revision"].as_i64())
            .execute(pool)
            .await
            .unwrap();
    assert_eq!(changed.rows_affected(), 1);
}

async fn create_event(server: &Assembly, project: Option<&str>, args: &Value) {
    let pool = &server.db.pool;
    server.db.store.prepare_event_window().await.unwrap();
    sqlx::query(
        "WITH clock AS (
           UPDATE checklist.installation SET event_head=event_head+1
           RETURNING event_head
         ), journal AS (
           INSERT INTO checklist.event_ids(id,seq,occurred_at)
           SELECT $1,event_head,statement_timestamp() FROM clock
           RETURNING id,seq,occurred_at
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,visibility,payload)
         SELECT id,seq,occurred_at,$2,$3,'synthetic',$4,'project','{}'::jsonb FROM journal",
    ).bind(Uuid::new_v4().to_string()).bind(project).bind(args["entity_id"].as_str())
        .bind(args["kind"].as_str()).execute(pool).await.unwrap();
}

async fn create_request(pool: &PgPool, project: Option<&str>, args: &Value) {
    sqlx::query(
        "INSERT INTO checklist.human_requests
          (id,project_id,task_id,revision,requester_kind,requester_label,form_revision,blocking,state,created_at,form)
         VALUES($1,$2,$3,1,'system','fixture',1,false,$4,$5::text::timestamptz,$6)",
    ).bind(args["request_id"].as_str()).bind(project).bind(args["task_id"].as_str())
    .bind(args["state"].as_str()).bind(args["created_at"].as_str())
    .bind(json!({"title":args["title"]})).execute(pool).await.unwrap();
}

async fn concurrent_epic_delete(server: &Assembly, project: Option<&str>, args: &Value) -> Value {
    let pool = &server.db.pool;
    let epic = args["epic_id"].as_str().expect("contended Epic");
    let mut writer = pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,family,revision,details)
         VALUES($1,'fixture_ref',1,$2)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(json!({"nested":{"target":epic}}))
    .execute(&mut *writer)
    .await
    .unwrap();
    let request = server
        .owner_command(
            "epic_delete",
            project,
            &json!({"epic_id":epic,"expected_revision":1}),
        )
        .await;
    let (_, accepted) = response_json(request, StatusCode::ACCEPTED).await;
    let op = accepted["operation_id"].as_str().unwrap();
    let completion = server.wait_operation(&server.db.owner, op, project, "10");
    tokio::pin!(completion);
    let blocked = tokio::time::timeout(Duration::from_secs(4), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM pg_stat_activity
               WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'SELECT index_ready%')",
        ).fetch_one(pool).await.unwrap() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let reached = tokio::select! {
        _result = blocked => _result,
        _ = &mut completion => panic!("deletion settled while its conflicting reference was uncommitted"),
    };
    reached.expect("the deletion worker reached the held reference fence");
    writer.commit().await.unwrap();
    let (_, result) = completion.await;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.epics WHERE project_id=$1 AND id=$2)",
    )
    .bind(project)
    .bind(epic)
    .fetch_one(pool)
    .await
    .unwrap();
    json!({"deletion":result["error"]["code"],"still_exists":exists})
}
