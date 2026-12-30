use crate::{
    gate_env::{S3_VARS, require_env},
    gear::{Gear, expire_object, sealed_locator, submit_backup_op},
};
use checklist_domain::backup_records::Method;
use serde_json::json;
use uuid::Uuid;

const TICKET: &str = "preseal";

async fn seed_ineligible_prefix(g: &Gear) {
    sqlx::query(
        "INSERT INTO checklist.objects
           (id,object_series_id,kind,revision,object_version,bucket,object_key,
            display_name,size,sha256,state,created_at,updated_at)
         SELECT id,id,'attachment',1,1,$1,id::text,'body',1,sha256('x'::bytea),
                'expired',now(),now()
         FROM (SELECT lpad(to_hex(i),32,'0')::uuid AS id FROM generate_series(1,2048) i) ids",
    )
    .bind(g.managed.bucket())
    .execute(&g.f.pool)
    .await
    .unwrap();
}

#[checklist_test_pg::pg_test]
async fn empty_page_advances_copy_limit_resumes_and_low_ids_wrap() {
    if !require_env(
        "preseal::empty_page_advances_copy_limit_resumes_and_low_ids_wrap",
        S3_VARS,
        &[],
    ) {
        return;
    }
    let g = Gear::new().await;
    g.seed_ticket(TICKET).await;
    // A UUIDv4 always sorts after this ineligible prefix. Neither filtering
    // before the page limit nor restarting on an empty page can pass here.
    seed_ineligible_prefix(&g).await;
    let a = g.seed_object(TICKET, b"first").await;
    let b = g.seed_object(TICKET, b"second").await;
    assert_eq!(g.capture.preseal_batch(1).await.unwrap().garage_reads, 0);

    let behind = g.seed_object(TICKET, b"behind").await;
    sqlx::query("UPDATE checklist.objects SET id=$1 WHERE id=$2")
        .bind(Uuid::nil())
        .bind(behind)
        .execute(&g.f.pool)
        .await
        .unwrap();
    for id in [a.min(b), a.max(b), Uuid::nil()] {
        assert_eq!(g.capture.preseal_batch(1).await.unwrap().encrypted, 1);
        assert!(
            g.backup_root
                .join(sealed_locator(&g.f.pool, id).await)
                .is_file()
        );
    }
    assert_eq!(g.capture.preseal_batch(1).await.unwrap().garage_reads, 0);
}

#[checklist_test_pg::pg_test]
async fn idle_delay_preserves_orphan_cleanup_and_queued_capture() {
    if !require_env(
        "preseal::idle_delay_preserves_orphan_cleanup_and_queued_capture",
        S3_VARS,
        &["pg_dump"],
    ) {
        return;
    }
    let g = Gear::new().await;
    g.seed_ticket(TICKET).await;
    let mut worker = g.make_worker(&g.worker_env(None).await);
    let orphan = g.seed_object(TICKET, b"orphan").await;
    assert!(worker.turn(&g.f.store).await.unwrap());
    let path = g.backup_root.join(sealed_locator(&g.f.pool, orphan).await);
    assert!(path.is_file());
    assert!(!worker.turn(&g.f.store).await.unwrap());

    expire_object(&g.f.pool, orphan).await;
    let pending = g.seed_object(TICKET, b"pending").await;
    assert!(!worker.turn(&g.f.store).await.unwrap());
    assert!(!path.exists());
    let op = submit_backup_op(&g, &g.service(), Method::Create, &json!({"reason": "idle"})).await;
    assert!(worker.turn(&g.f.store).await.unwrap());
    let captured: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.backup_generations g
         JOIN checklist.backup_sealed_objects s ON s.first_backup_id=g.id
         WHERE g.id=$1 AND g.state='complete' AND s.object_id=$2)",
    )
    .bind(op.to_string())
    .bind(pending)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert!(captured);
}

#[checklist_test_pg::pg_test]
async fn orphan_sweep_never_removes_the_lookahead_and_reaches_the_tail() {
    if !require_env(
        "preseal::orphan_sweep_never_removes_the_lookahead_and_reaches_the_tail",
        S3_VARS,
        &[],
    ) {
        return;
    }
    let g = Gear::new().await;
    g.seed_ticket(TICKET).await;
    let id = g.seed_object(TICKET, b"tail").await;
    assert_eq!(g.capture.preseal_batch(64).await.unwrap().encrypted, 1);
    let path = g.backup_root.join(sealed_locator(&g.f.pool, id).await);
    seed_ineligible_prefix(&g).await;
    sqlx::query(
        "INSERT INTO checklist.backup_sealed_objects
            (object_id,sha256,size,locator,source_locator,first_proof_order,sealed_at,verified_at)
         SELECT id,sha256,size,'system/objects/'||id::text||'/'||encode(sha256,'hex'),
                jsonb_build_object('bucket',bucket,'key',object_key),1,now(),now()
         FROM checklist.objects WHERE state='expired'",
    )
    .execute(&g.f.pool)
    .await
    .unwrap();
    expire_object(&g.f.pool, id).await;
    g.capture.sweep_presealed_orphans(64).await.unwrap();
    assert!(path.is_file());
    g.capture.sweep_presealed_orphans(64).await.unwrap();
    assert!(!path.exists());
}
