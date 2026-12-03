use super::{
    Assembly, Duration, PROJECT, linked_draft, owner, queued_ticket, round_state, seed_project,
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};

pub(super) async fn run() {
    let mut server = Assembly::start().await;
    let (named, round, empty_round, late) = prepare_paged_warning(&server).await;
    let trigger = &named[0];
    let round_id = round["id"].as_str().unwrap();
    let pause = pause_second_recipient_page(&server.db.pool, &named[8]).await;
    commit_terminal_trigger(&server, trigger).await;
    assert_first_recipient_page(&server.db.pool, &named).await;
    server.stop_http();
    pause.commit().await.unwrap();
    update_links_before_restart(&server.db.pool, round_id, &late, &named[16]).await;
    server.restart_http_in_place().await;
    tokio::time::timeout(Duration::from_secs(25), drain_warnings(&server.db.pool))
        .await
        .expect("the restarted worker drains both linked rounds");
    assert_eq!(
        warnings(&server.db.pool).await,
        named.into_iter().map(|id| (id, 1)).collect::<Vec<_>>()
    );
    assert_eq!(round_state(&server, &empty_round).await, "archived");
}

async fn prepare_paged_warning(server: &Assembly) -> (Vec<String>, Value, Value, String) {
    seed_project(server).await;
    let mut named = Vec::new();
    for _ in 0..17 {
        named.push(queued_ticket(server, "Terminal media page member").await);
    }
    named.sort();
    let trigger = &named[0];
    let round = linked_draft(server, trigger).await;
    let round_id = round["id"].as_str().unwrap();
    let empty_round = linked_draft(server, trigger).await;
    let late = queued_ticket(server, "Linked only after completion").await;
    seed_terminal_statuses(&server.db.pool, trigger, &named).await;
    seed_manifest(&server.db.pool, round_id, &named).await;
    (named, round, empty_round, late)
}

async fn seed_terminal_statuses(pool: &PgPool, trigger: &str, named: &[String]) {
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'legacy-done',1,'Legacy Done','done',10)",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET status_id=CASE WHEN id=$2 THEN 'legacy-done' ELSE 'done' END
         WHERE project_id=$1 AND id=ANY($3::text[])",
    )
    .bind(PROJECT)
    .bind(trigger)
    .bind(named)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_manifest(pool: &PgPool, round_id: &str, named: &[String]) {
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,task_id,details)
         SELECT 'terminal-item-'||lpad(n::text,2,'0'),$1,1,'media_item',$2,($3::text[])[(n-1)%17+1],
            jsonb_build_object('created_at',clock_timestamp())
         FROM generate_series(1,34) n",
    ).bind(PROJECT).bind(round_id).bind(named).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
         VALUES('terminal-manifest',$1,1,'media_round_manifest',$2,
            jsonb_build_object('created_at',clock_timestamp(),'item_count',34,'page_count',2))",
    )
    .bind(PROJECT)
    .bind(round_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
         SELECT 'terminal-manifest-page-'||ordinal,$1,1,'media_round_manifest_page',$2,
            jsonb_build_object('manifest_id','terminal-manifest','ordinal',ordinal,
                'items',jsonb_agg(jsonb_build_object(
                    'item_id','terminal-item-'||lpad(n::text,2,'0'),
                    'review_basis_signature','fixture') ORDER BY n))
         FROM (SELECT n,(n-1)/32 AS ordinal FROM generate_series(1,34) n) members
         GROUP BY ordinal",
    )
    .bind(PROJECT)
    .bind(round_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.media_records SET state='open',details=details::jsonb ||
            jsonb_build_object('state','open','manifest_id','terminal-manifest')
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(round_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn pause_second_recipient_page(
    pool: &PgPool,
    blocked_ticket: &str,
) -> Transaction<'static, Postgres> {
    // Hold the first insert of the second recipient page. The transition must
    // commit and the first page must remain visible while that transaction waits.
    sqlx::query(
        "CREATE FUNCTION checklist.fixture_terminal_pause() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN PERFORM pg_advisory_xact_lock(61421); RETURN NEW; END $$",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER fixture_terminal_pause BEFORE INSERT ON checklist.messages
         FOR EACH ROW WHEN (NEW.task_id='{}' AND NEW.author='system')
         EXECUTE FUNCTION checklist.fixture_terminal_pause()",
        blocked_ticket
    )))
    .execute(pool)
    .await
    .unwrap();
    let mut pause = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(61421)")
        .execute(&mut *pause)
        .await
        .unwrap();

    pause
}

async fn commit_terminal_trigger(server: &Assembly, trigger: &str) {
    let completed = owner(
        server,
        "status_retire",
        json!({"status_id":"legacy-done","expected_revision":1,"remap_target_status_id":"done",
            "expected_task_revisions":{trigger:1}}),
    )
    .await;
    assert_eq!(completed["retired"], true);
    let trigger_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.internal_receipts
         WHERE project_id=$1 AND subject_id=$2 AND family='media_terminal_trigger'",
    )
    .bind(PROJECT)
    .bind(trigger)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(
        trigger_count, 1,
        "the ticket commits one durable terminal trigger"
    );
}

async fn warnings(pool: &PgPool) -> Vec<(String, i64)> {
    sqlx::query_as::<_, (String, i64)>(
        "SELECT task_id::text,count(*) FROM checklist.messages
         WHERE project_id=$1 AND author='system' AND body LIKE '%has 34 undecided items%'
         GROUP BY task_id ORDER BY task_id",
    )
    .bind(PROJECT)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn assert_first_recipient_page(pool: &PgPool, named: &[String]) {
    tokio::time::timeout(Duration::from_secs(25), wait_for_first_page(pool))
        .await
        .expect("first recipient page commits after both manifest pages");
    assert_eq!(
        warnings(pool).await,
        named[..8]
            .iter()
            .cloned()
            .map(|id| (id, 1))
            .collect::<Vec<_>>()
    );
}

async fn wait_for_first_page(pool: &PgPool) {
    while warnings(pool).await.len() < 8 {
        tokio::time::sleep(Duration::from_millis(35)).await;
    }
}

async fn update_links_before_restart(pool: &PgPool, round_id: &str, late: &str, former: &str) {
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second'
         WHERE project_id=$1 AND kind='media_terminal_warning' AND state='leased'",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.media_records SET task_id=$3
         WHERE project_id=$1 AND round_id=$2 AND task_id=$4",
    )
    .bind(PROJECT)
    .bind(round_id)
    .bind(late)
    .bind(former)
    .execute(pool)
    .await
    .unwrap();
}

async fn drain_warnings(pool: &PgPool) {
    loop {
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.worker_jobs
             WHERE project_id=$1 AND kind='media_terminal_warning' AND state IN ('ready','leased'))",
        ).bind(PROJECT).fetch_one(pool).await.unwrap();
        if !pending {
            break;
        }
        tokio::time::sleep(Duration::from_millis(35)).await;
    }
}
