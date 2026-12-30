use crate::identity_fixture::{Fixture, PROJECT};
use checklist_store_owner_service::owner_inbox::{WorkspaceCursorKey, WorkspaceQuery};
use checklist_store_runtime::owner_inbox::workspace;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, pool::PoolConnection};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

const PART_BYTES: usize = 256 * 1024;
const MEMBERS: usize = 4096;

#[checklist_test_pg::pg_test]
async fn one_row_pages_read_a_4096_member_detached_manifest_once() {
    let fixture = Fixture::new().await;
    sqlx::query("UPDATE checklist.human_requests SET owner_snoozed=true WHERE project_id=$1 AND id='request'")
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let manifest_bytes = seed_manifest(&fixture.pool).await;
    let key = WorkspaceCursorKey::new(1, &[42; 32]);
    let mut query = WorkspaceQuery {
        surface: "requests".into(),
        owner_inbox_status: Some("open".into()),
        owner_inbox_kind: Some("media".into()),
        owner_inbox_id: None,
        owner_inbox_project_id: None,
        limit: Some(1),
        cursor: None,
    };
    let mut before = payload_parts_read(&fixture.pool).await;
    for id in ["item-0000", "item-0001"] {
        let response = workspace(
            &fixture.store,
            fixture.service.clone(),
            &fixture.owner.access_token,
            &query,
            &key,
        )
        .await
        .unwrap();
        let page = &response["owner_inbox"];
        assert_eq!(page["actionable_count"], MEMBERS);
        assert_eq!(page["rows"].as_array().unwrap().len(), 1);
        assert_eq!(page["rows"][0]["id"], id);
        assert_eq!(page["has_more"], true);
        query.cursor = Some(page["next_cursor"].as_str().unwrap().into());
        let after = payload_parts_read(&fixture.pool).await;
        let bytes = (after - before) as usize * PART_BYTES;
        println!("owner inbox limit=1, 4096 manifest members: {bytes} payload bytes read");
        assert_eq!(
            bytes, manifest_bytes,
            "each detached part must be read once"
        );
        before = after;
    }
}

async fn payload_parts_read(pool: &PgPool) -> i64 {
    // Wait for every backend of this fixture's pool (including any connection
    // whose sqlx Drop handler is still returning it asynchronously) to return
    // without opening new connections, flush each backend's cumulative stats,
    // and verify no other client backend remains on this disposable database.
    let mut connections = drain_and_flush_backends(pool).await;
    sqlx::query("SELECT pg_stat_clear_snapshot()")
        .execute(&mut *connections[0])
        .await
        .unwrap();
    sqlx::query_scalar(
        "SELECT COALESCE(seq_tup_read, 0) + COALESCE(idx_tup_fetch, 0)
         FROM pg_stat_user_tables
         WHERE relid='checklist.payload_parts'::regclass",
    )
    .fetch_one(&mut *connections[0])
    .await
    .unwrap()
}

async fn drain_and_flush_backends(pool: &PgPool) -> Vec<PoolConnection<Postgres>> {
    let mut connections = Vec::new();
    let mut flushed_pids = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        while let Some(mut conn) = pool.try_acquire() {
            flushed_pids.push(flush_backend(&mut conn).await);
            connections.push(conn);
        }
        if connections.is_empty() && pool.size() == 0 {
            let mut conn = pool.acquire().await.unwrap();
            flushed_pids.push(flush_backend(&mut conn).await);
            connections.push(conn);
        }
        if !connections.is_empty()
            && connections.len() >= pool.size() as usize
            && other_client_backends(&mut connections[0], &flushed_pids).await == 0
        {
            return connections;
        }
        assert!(
            Instant::now() < deadline,
            "pool backends did not finish returning and flushing ({}/{})",
            connections.len(),
            pool.size()
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

async fn flush_backend(conn: &mut PoolConnection<Postgres>) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid() FROM pg_stat_force_next_flush()")
        .fetch_one(&mut **conn)
        .await
        .unwrap()
}

async fn other_client_backends(conn: &mut PoolConnection<Postgres>, flushed: &[i32]) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database()
           AND backend_type = 'client backend'
           AND NOT (pid = ANY($1))",
    )
    .bind(flushed)
    .fetch_one(&mut **conn)
    .await
    .unwrap()
}

async fn seed_manifest(pool: &PgPool) -> usize {
    let members: Vec<Value> = (0..MEMBERS)
        .map(|index| {
            json!({"item_id":format!("item-{index:04}"),"target_id":format!("target-{index:04}"),
            "target_revision":1,"review_basis_signature":"a".repeat(64)})
        })
        .collect();
    let (payload, len) = seed_manifest_payload(pool, &members).await;
    sqlx::query(
        "INSERT INTO checklist.media_records (id,project_id,revision,family,round_id,state,details,payload_id,authored_at)
         VALUES ('inbox-round',$1,1,'media_round',NULL,'open',
                 '{\"manifest_id\":\"inbox-manifest\",\"created_at\":\"2026-12-02T00:00:00Z\"}',NULL,clock_timestamp()),
                ('inbox-manifest',$1,1,'media_round_manifest','inbox-round',NULL,'{}',$2,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(payload)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records
          (id,project_id,revision,family,round_id,item_id,state,details,authored_at)
         SELECT entry.item_id,$1,1,'media_item','inbox-round',NULL,'draft',
                jsonb_build_object('draft_target_id',entry.target_id,'created_at','2026-12-02T00:00:00Z'),clock_timestamp()
         FROM jsonb_to_recordset($2) AS entry(item_id text,target_id text)
         UNION ALL
         SELECT entry.target_id,$1,1,'media_item_target','inbox-round',entry.item_id,NULL,
                jsonb_build_object('title',entry.target_id,'review_basis_signature',entry.review_basis_signature,
                      'created_at','2026-12-02T00:00:00Z'),clock_timestamp()
         FROM jsonb_to_recordset($2) AS entry(item_id text,target_id text,review_basis_signature text)",
    )
    .bind(PROJECT)
    .bind(json!(members))
    .execute(pool)
    .await
    .unwrap();
    len
}

async fn seed_manifest_payload(pool: &PgPool, members: &[Value]) -> (Uuid, usize) {
    let mut body = serde_json::to_vec(&json!({
        "id":"inbox-manifest","project_id":PROJECT,"round_id":"inbox-round","revision":1,
        "created_at":"2026-12-02T00:00:00Z","items":members
    }))
    .unwrap();
    // Equal part sizes make the PostgreSQL tuple-read counter an exact byte measurement.
    body.resize(body.len().next_multiple_of(PART_BYTES), b' ');
    let payload = Uuid::new_v4();
    let hash = ring::digest::digest(&ring::digest::SHA256, &body);
    sqlx::query("INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,$3,$4)")
        .bind(payload)
        .bind(body.len() as i64)
        .bind(hash.as_ref())
        .bind((body.len() / PART_BYTES) as i32)
        .execute(pool)
        .await
        .unwrap();
    for (index, part) in body.chunks(PART_BYTES).enumerate() {
        sqlx::query("INSERT INTO checklist.payload_parts VALUES($1,$2,$3)")
            .bind(payload)
            .bind(index as i32)
            .bind(part)
            .execute(pool)
            .await
            .unwrap();
    }
    (payload, body.len())
}
