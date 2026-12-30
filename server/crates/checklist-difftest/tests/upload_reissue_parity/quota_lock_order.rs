use super::super::{Digest, Harness, PROJECT, StatusCode, Uuid, json};
use super::{GIB, age, capture, mark_commit_copying, states};
use checklist_object_operations::versions::lock_series;
use std::time::{Duration, Instant};

#[checklist_test_pg::pg_test]
async fn quota_reclaim_locks_series_before_object_without_deadlocking_commit() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let (series, head) = publish_series_head(&h).await;
    let mut v2 = capture(GIB);
    v2["object_series_id"] = json!(series);
    v2["expected_object_id"] = json!(head);
    let stale = h.reserve_owner_with(&v2).await;
    let upload = stale.upload();
    let object: Uuid = stale.data["object_id"].as_str().unwrap().parse().unwrap();
    h.note_admitted_put(upload).await;
    h.note_ended_put(upload).await;
    age(&h, &[upload], 120).await;

    let mut next = v2;
    next["sha256"] = json!(Digest::hash(b"same-series replacement"));

    let mut commit = h.fixture.pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '500ms'")
        .execute(&mut *commit)
        .await
        .unwrap();
    lock_series(&mut commit, series).await.unwrap();
    let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *commit)
        .await
        .unwrap();

    let ((_, reply), ()) = tokio::join!(h.owner_reservation(&next), async {
        assert!(wait_for_advisory_waiter(&h, holder_pid).await);
        let locked: Uuid =
            sqlx::query_scalar("SELECT id FROM checklist.objects WHERE id=$1 FOR UPDATE")
                .bind(object)
                .fetch_one(&mut *commit)
                .await
                .expect("concurrent commit acquires object without lock cycle");
        assert_eq!(locked, object);
        mark_commit_copying(&mut commit, upload, object).await;
        commit.commit().await.unwrap();
    });

    assert_eq!(reply.0, StatusCode::OK, "reserve failed: {}", reply.1);
    assert_eq!(reply.1["command_outcome"], "succeeded");
    assert_eq!(reply.1["data"]["object_series_id"], json!(series));
    assert_ne!(reply.1["data"]["upload_id"], json!(upload));
    assert_eq!(
        states(&h, &[upload]).await,
        vec![("copying".into(), "verifying".into())]
    );
}

async fn publish_series_head(h: &Harness) -> (Uuid, Uuid) {
    let head = h.reserve_owner_with(&capture(1024)).await;
    let object: Uuid = head.data["object_id"].as_str().unwrap().parse().unwrap();
    let series: Uuid = head.data["object_series_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut db = h.fixture.pool.begin().await.unwrap();
    sqlx::query("UPDATE checklist.objects SET state='available',provider_version='v1' WHERE id=$1")
        .bind(object)
        .execute(&mut *db)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.uploads SET state='published',commit_command_id=$2,staging_version='v1' WHERE id=$1",
    )
    .bind(head.upload())
    .bind(Uuid::new_v4())
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references
         (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES($1,'object_series',$2,'current',$3,'upload-ticket',true)",
    )
    .bind(object)
    .bind(series.to_string())
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    db.commit().await.unwrap();
    (series, object)
}

async fn wait_for_advisory_waiter(h: &Harness, holder_pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM pg_locks holder
                 JOIN pg_locks waiter
                   ON waiter.locktype = 'advisory' AND NOT waiter.granted
                  AND waiter.database = holder.database
                  AND waiter.classid = holder.classid
                  AND waiter.objid = holder.objid
                  AND waiter.objsubid = holder.objsubid
                 WHERE holder.locktype = 'advisory' AND holder.granted AND holder.pid = $1
             )",
        )
        .bind(holder_pid)
        .fetch_one(&h.fixture.pool)
        .await
        .unwrap();
        if waiting {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    false
}
