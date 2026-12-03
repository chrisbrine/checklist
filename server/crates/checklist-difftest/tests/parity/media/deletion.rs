use super::{
    AUTHORING, Assembly, OTHER_PROJECT, PROJECT, canceled_round, id, response_json, seed_project,
    step,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::time::Duration;

const IMPORT: &str = "exact-round-import";
const UNRELATED: &str = "different-round-import";

pub(super) async fn run() {
    let mut server = Assembly::start().await;
    let (left_args, right_args) = prepare_deletions(&server).await;
    let (left_id, right) = start_deletions(&server, &left_args, &right_args).await;
    let blocker = wait_for_import(&server, &left_id).await;
    assert_eq!(blocker, IMPORT);
    let publication = settle_exact_import(&mut server, &left_id).await;
    let (left, late, control) = resume_partial_deletion(
        &mut server,
        left_args["round_id"].as_str().unwrap(),
        &left_id,
        publication,
    )
    .await;
    assert!(left["error"].is_null(), "{}", left["error"]["code"]);
    assert_eq!(left["operation_id"], left_id);
    assert_ne!(left["operation_id"], right["operation_id"]);
    assert_deletion_receipts(
        &server.db.pool,
        [
            (PROJECT, left, left_args),
            (OTHER_PROJECT, right, right_args),
        ],
    )
    .await;
    assert_late_history(&server.db.pool, &late, &control).await;
}

async fn resume_partial_deletion(
    server: &mut Assembly,
    round_id: &str,
    left_id: &str,
    publication: sqlx::Transaction<'_, sqlx::Postgres>,
) -> (Value, String, String) {
    server.stop_http();
    publication.rollback().await.unwrap();
    let (late, control) = insert_late_deletion_events(&server.db.pool, left_id, round_id).await;
    server.restart_http_in_place().await;
    let left = wait_for_deletion(server, left_id).await;
    (left, late, control)
}

async fn prepare_deletions(server: &Assembly) -> (Value, Value) {
    seed_project(server).await;
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let draft_args = &step(&authoring, "draft")["params"];
    let left = canceled_round(server, PROJECT, "First independent deletion", draft_args).await;
    let right = canceled_round(
        server,
        OTHER_PROJECT,
        "Second independent deletion",
        draft_args,
    )
    .await;
    seed_import_jobs(&server.db.pool, id(&left)).await;
    let args = |round: &Value| {
        json!({
            "round_id":id(round),"expected_revision":round["revision"],
            "reason":"Retire this synthetic round only.",
        })
    };
    let left_args = args(&left);
    let right_args = args(&right);
    (left_args, right_args)
}

async fn start_deletions(
    server: &Assembly,
    left_args: &Value,
    right_args: &Value,
) -> (String, Value) {
    let (left_reply, right_reply) = tokio::join!(
        server.owner_command("media_round_delete", Some(PROJECT), left_args),
        server.owner_command("media_round_delete", Some(OTHER_PROJECT), right_args),
    );
    let owner = &server.db.owner;
    let (_, accepted) = response_json(left_reply, StatusCode::ACCEPTED).await;
    let left_id = accepted["operation_id"].as_str().unwrap().to_owned();
    assert_eq!(right_reply.status(), StatusCode::ACCEPTED);
    let (right_status, right) = server
        .terminal(owner, Some(OTHER_PROJECT), right_reply)
        .await;
    assert_eq!(right_status, StatusCode::OK, "{}", right["error"]["code"]);
    (left_id, right)
}

async fn seed_import_jobs(pool: &sqlx::PgPool, round_id: &str) {
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
         VALUES ('round-import-anchor',$1,1,'media_attachment_owner','active',
                 '{\"owner_kind\":\"media_intake\",\"owner_id\":\"round-import-intake\"}'),
                ($2,$1,1,'attachment_import','repair_required',
                 '{\"attachment_owner_id\":\"round-import-anchor\",\"attachment_owner_kind\":\"media_intake\",\"attachment_id\":\"not-yet-present\",\"objects\":[]}'),
                ($3,$1,1,'attachment_import','repair_required','{}')",
    )
    .bind(PROJECT)
    .bind(IMPORT)
    .bind(UNRELATED)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
         VALUES('round-import-intake',$1,1,'media_intake',$2,
                '{\"attachment_owner_id\":\"round-import-anchor\"}')",
    )
    .bind(PROJECT)
    .bind(round_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn waiting_import(pool: &sqlx::PgPool, operation: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT details->>'import_id' FROM checklist.internal_receipts
         WHERE project_id=$1 AND subject_id=$2 AND family='media_delete_wait' AND state='waiting'",
    )
    .bind(PROJECT)
    .bind(operation)
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn wait_for_import(server: &Assembly, left_id: &str) -> String {
    // The executor commits up to four deletion phases per turn, with a
    // two-second defer between turns before it can park on the import.
    let blocker = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(blocker) = waiting_import(&server.db.pool, left_id).await {
                break blocker;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    match blocker {
        Ok(blocker) => blocker,
        Err(_) => {
            let operation = server
                .wait_operation(&server.db.owner, left_id, Some(PROJECT), "0")
                .await;
            let job: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT state,last_error_code FROM checklist.worker_jobs
                 WHERE project_id=$1 AND kind='operation' AND target_id=$2",
            )
            .bind(PROJECT)
            .bind(left_id)
            .fetch_optional(&server.db.pool)
            .await
            .unwrap();
            panic!(
                "deletion did not park: outcome {}, error {}, worker job {job:?}",
                operation["command_outcome"], operation["error"]["code"]
            );
        }
    }
}

async fn settle_exact_import(
    server: &mut Assembly,
    left_id: &str,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    server.stop_http();
    server.restart_http_in_place().await;
    let pool = &server.db.pool;
    assert_unrelated_import_leaves_deletion_parked(server, left_id).await;
    let publication = hold_deletion_publication(pool).await;
    settle_import(pool, IMPORT).await;
    assert!(waiting_import(&server.db.pool, left_id).await.is_none());
    wait_for_partial_removal(pool, left_id).await;
    publication
}

async fn assert_unrelated_import_leaves_deletion_parked(server: &Assembly, left_id: &str) {
    assert_eq!(
        waiting_import(&server.db.pool, left_id).await.as_deref(),
        Some(IMPORT)
    );
    settle_import(&server.db.pool, UNRELATED).await;
    assert_eq!(
        waiting_import(&server.db.pool, left_id).await.as_deref(),
        Some(IMPORT)
    );
    let parked = server
        .wait_operation(&server.db.owner, left_id, Some(PROJECT), "0")
        .await;
    assert_eq!(parked["wait"]["finished"], false);
    assert_eq!(parked["data"]["waiting_reason"], "media_import_recovery");
}

async fn settle_import(pool: &sqlx::PgPool, job: &str) {
    let result = sqlx::query(
        "UPDATE checklist.storage_jobs SET state='settled' WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(job)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(result.rows_affected(), 1);
}

async fn wait_for_partial_removal(pool: &sqlx::PgPool, left_id: &str) {
    tokio::time::timeout(Duration::from_secs(30), wait_for_page(pool, left_id))
        .await
        .expect("a deletion page committed before the final publication boundary");
}

async fn wait_for_page(pool: &sqlx::PgPool, left_id: &str) {
    loop {
        let partial: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.storage_jobs
                 WHERE project_id=$1 AND cause='media_round_delete' AND state='deleting'
                   AND summary->>'operation'=$2 AND summary->>'phase'='remove'
                   AND (details->>'removed_records')::bigint>0)",
        )
        .bind(PROJECT)
        .bind(left_id)
        .fetch_one(pool)
        .await
        .unwrap();
        if partial {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn insert_late_deletion_events(
    pool: &sqlx::PgPool,
    left_id: &str,
    round_id: &str,
) -> (String, String) {
    let (member, family): (String, String) = sqlx::query_as(
        "SELECT member->>0,member->>1 FROM checklist.storage_jobs j
         JOIN checklist.storage_job_items i ON i.job_id=j.id AND i.section='delete_members'
         CROSS JOIN LATERAL jsonb_array_elements(i.descriptor->'members') AS page(member)
         WHERE j.project_id=$1 AND j.cause='media_round_delete' AND j.summary->>'operation'=$2
           AND member->>0<>$3 ORDER BY i.ordinal,member->>0 LIMIT 1",
    )
    .bind(PROJECT)
    .bind(left_id)
    .bind(round_id)
    .fetch_one(pool)
    .await
    .expect("the stopped process committed one or more graph erasures");
    let late = late_deletion_event(pool, PROJECT, &member, &family).await;
    let control = late_deletion_event(pool, PROJECT, "other-retained-round", "media_round").await;
    (late, control)
}

async fn wait_for_deletion(server: &Assembly, left_id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(55), async {
        loop {
            // Keep each request inside the listener's 15-second idle budget.
            let reply = server
                .wait_operation(&server.db.owner, left_id, Some(PROJECT), "2")
                .await;
            if reply["wait"]["finished"] == true {
                break reply;
            }
        }
    })
    .await
    .expect("settling the exact import resumes the original deletion")
}

async fn assert_deletion_receipts(pool: &sqlx::PgPool, results: [(&str, Value, Value); 2]) {
    for (project, result, expected) in results {
        let round = expected["round_id"].as_str().unwrap();
        let (tombstones,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM checklist.media_records
                 WHERE project_id=$1 AND id=$2 AND family='media_round' AND state='tombstone'",
        )
        .bind(project)
        .bind(round)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(tombstones, 1, "operation {}", result["operation_id"]);
    }
}

async fn assert_late_history(pool: &sqlx::PgPool, late: &str, control: &str) {
    let history = |event| {
        sqlx::query_as::<_, (String, String, Value)>(
            "SELECT kind,visibility,payload FROM checklist.events WHERE id=$1",
        )
        .bind(event)
        .fetch_one(pool)
    };
    assert_eq!(
        history(late).await.unwrap(),
        ("media_history_redacted".into(), "purged".into(), json!({}))
    );
    assert_eq!(
        history(control).await.unwrap(),
        (
            "media_fixture".into(),
            "project".into(),
            json!({"fixture":"late content"})
        )
    );
}

async fn hold_deletion_publication(
    pool: &sqlx::PgPool,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    // The disposable database blocks only the transition from persisted
    // graph removal to the publication turn. No production pause is needed.
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.pause_test_media_publish() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
            IF OLD.cause='media_round_delete' AND NEW.state='deleting'
                AND NEW.summary->>'phase'='publish' THEN
              PERFORM pg_advisory_xact_lock(17228,18765);
            END IF;
            RETURN NEW;
         END;
         $$;
         CREATE TRIGGER pause_test_media_publish BEFORE UPDATE ON checklist.storage_jobs
         FOR EACH ROW EXECUTE FUNCTION checklist.pause_test_media_publish()",
    ).execute(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(17228,18765)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn late_deletion_event(
    pool: &sqlx::PgPool,
    project: &str,
    member: &str,
    family: &str,
) -> String {
    let event = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "WITH clock AS (
            UPDATE checklist.installation SET event_head=event_head+1
            RETURNING event_head,statement_timestamp() AS at
         ), keys AS (
            INSERT INTO checklist.event_ids(id,seq,occurred_at)
            SELECT $2,event_head,at FROM clock RETURNING *
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,entity_kind,visibility,payload)
         SELECT id,seq,occurred_at,$1,$3,'fixture','media_fixture',$4,'project',
                '{\"fixture\":\"late content\"}' FROM keys",
    )
    .bind(project).bind(&event).bind(member).bind(family).execute(pool).await.unwrap();
    event
}
