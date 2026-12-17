//! B1 (reseal vs retirement), B2 (crash before batch 0), NB1 (draining barrier), NB2 (preseal orphans).
use crate::gear::{
    Gear, expire_object, finish_retire, run_generation, sealed_locator, set_keep_count, start_backup,
};
use crate::identity_fixture::PROJECT;
use checklist_object_delta::incremental::{
    claim_unreferenced_sealed_objects, freeze_incremental, verify_retire_batch_unreferenced,
};
use checklist_object_operations::StorageError;
use checklist_store_backup_records::{Selection, admit_prune, prune_preview};
use checklist_store_retention::retention_records::recheck_ticket_item;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const REG_TICKET: &str = "cl704-reg";

pub(crate) async fn b1_reseal_during_retirement() {
    let g = Gear::new().await;
    g.seed_ticket(REG_TICKET).await;
    let obj_x = g.seed_object(REG_TICKET, b"b1-precious-live-object").await;
    let service = g.service();
    let g0 = run_generation(&g, &service).await;
    let loc_x = sealed_locator(&g.f.pool, obj_x).await;
    demote_generation_incomplete(&g.f.pool, g0).await;

    let intent = admit_one(&g, Selection::IncompleteOnly, g0).await;
    claim_once_for_crash(&g, g0, &intent).await;
    assert_b1_blocks_concurrent_capture(&g, obj_x).await;
    finish_retire(&g, g0, &intent).await;
    assert!(!g.backup_root.join(&loc_x).exists());

    let g1 = run_generation(&g, &service).await;
    assert_live_resealed_and_protected(&g, g1, obj_x, &loc_x).await;
}

pub(crate) async fn b2_crash_before_batch0_resumes() {
    let g = Gear::new().await;
    g.seed_ticket(REG_TICKET).await;
    let (g0, g1, loc_a, loc_d, loc_b) = seed_three_generations(&g).await;
    let (intent_g0, intent_g1) = admit_pair(&g, g0, g1).await;

    simulate_crash_before_batch0(&g, g0, &intent_g0, &loc_a).await;
    finish_retire(&g, g1, &intent_g1).await;
    assert!(!g.backup_root.join(&loc_d).exists());

    finish_retire(&g, g0, &intent_g0).await;
    assert!(!g.backup_root.join(&loc_a).exists());
    assert!(g.backup_root.join(&loc_b).is_file());
}

pub(crate) async fn nb1_draining_and_nb2_orphan_sweep() {
    let g = Gear::new().await;
    g.seed_ticket(REG_TICKET).await;
    let obj_backed = g.seed_object(REG_TICKET, b"nb1-backed-up-object").await;
    let _g0 = run_generation(&g, &g.service()).await;
    verify_draining_blocks_and_aborts(&g, obj_backed).await;

    let obj_y = g.seed_object(REG_TICKET, b"nb2-orphan-presealed").await;
    assert_eq!(g.capture.preseal_batch(64).await.unwrap().encrypted, 1);
    let loc_y = sealed_locator(&g.f.pool, obj_y).await;
    assert!(g.backup_root.join(&loc_y).is_file());
    verify_orphan_swept(&g, obj_y, &loc_y).await;
}

async fn seed_three_generations(g: &Gear) -> (Uuid, Uuid, String, String, String) {
    let service = g.service();
    let obj_a = g.seed_object(REG_TICKET, b"b2-obj-a").await;
    let obj_b = g.seed_object(REG_TICKET, b"b2-obj-b").await;
    let g0 = run_generation(g, &service).await;
    expire_object(&g.f.pool, obj_a).await;
    let obj_d = g.seed_object(REG_TICKET, b"b2-obj-d").await;
    let g1 = run_generation(g, &service).await;
    expire_object(&g.f.pool, obj_d).await;
    let _g2 = run_generation(g, &service).await;
    set_keep_count(g, &service, 1).await;
    let loc_a = sealed_locator(&g.f.pool, obj_a).await;
    let loc_d = sealed_locator(&g.f.pool, obj_d).await;
    let loc_b = sealed_locator(&g.f.pool, obj_b).await;
    (g0, g1, loc_a, loc_d, loc_b)
}

async fn demote_generation_incomplete(pool: &PgPool, generation: Uuid) {
    let id = generation.to_string();
    for sql in [
        "UPDATE checklist.backup_generations
         SET state='incomplete', object_count=NULL, cleanup_proof_order=NULL,
             verified_at=NULL, completed_at=NULL WHERE id=$1",
        "UPDATE checklist.backup_sealed_objects
         SET first_proof_order=NULL WHERE first_backup_id=$1",
    ] {
        sqlx::query(sql).bind(&id).execute(pool).await.unwrap();
    }
}

async fn admit_selection(g: &Gear, sel: Selection) -> Vec<(String, Value)> {
    let mut tx = g.f.pool.begin().await.unwrap();
    let preview = prune_preview(&mut tx, sel).await.unwrap();
    let digest = serde_json::from_value(preview["preview_sha256"].clone()).unwrap();
    let admitted = admit_prune(&mut tx, sel, digest).await.unwrap();
    tx.commit().await.unwrap();
    admitted.into_iter().map(|e| (e.backup_id, e.intent)).collect()
}

async fn admit_one(g: &Gear, sel: Selection, target: Uuid) -> Value {
    let id = target.to_string();
    admit_selection(g, sel).await.into_iter().find(|(k, _)| k == &id).unwrap().1
}

async fn admit_pair(g: &Gear, g0: Uuid, g1: Uuid) -> (Value, Value) {
    let rows = admit_selection(g, Selection::Complete).await;
    let find = |u: Uuid| rows.iter().find(|(k, _)| k == &u.to_string()).unwrap().1.clone();
    (find(g0), find(g1))
}

async fn claim_once_for_crash(g: &Gear, generation: Uuid, intent: &Value) -> String {
    let receipt = format!("backup-trash:{}", intent["intent_id"].as_str().unwrap());
    let gen_id = generation.to_string();
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,family,revision,subject_id,state,created_at,details)
         VALUES($1,'backup_trash',1,$2,'pending',clock_timestamp(),jsonb_build_object('next',0))
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(&receipt)
    .bind(&gen_id)
    .execute(&g.f.pool)
    .await
    .unwrap();
    let mut conn = g.f.pool.acquire().await.unwrap();
    let claimed = claim_unreferenced_sealed_objects(
        &mut conn, &gen_id, &receipt, g.f.store.identity().incarnation,
    )
    .await
    .unwrap();
    assert_eq!(claimed.len(), 1);
    receipt
}

async fn assert_b1_blocks_concurrent_capture(g: &Gear, obj_x: Uuid) {
    let pre = g.capture.preseal_batch(64).await.unwrap();
    assert_eq!((pre.encrypted, pre.garage_reads), (0, 0));
    let (g1, _lease, _run) = start_backup(g, &g.service()).await;
    assert!(matches!(g.capture.begin(g1).await, Err(StorageError::Busy)));
    let mut tx = g.f.pool.begin().await.unwrap();
    let err = freeze_incremental(&mut tx, &g1.to_string(), g.managed.bucket(), 1000).await;
    assert!(matches!(err, Err(StorageError::Busy)));
    tx.rollback().await.unwrap();
    let retiring: bool = sqlx::query_scalar(
        "SELECT retiring_by_backup_id IS NOT NULL FROM checklist.backup_sealed_objects WHERE object_id=$1",
    )
    .bind(obj_x)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert!(retiring);
}

async fn assert_live_resealed_and_protected(g: &Gear, g1: Uuid, obj_x: Uuid, loc_x: &str) {
    assert!(g.backup_root.join(loc_x).is_file());
    let retiring: Option<String> = sqlx::query_scalar(
        "SELECT retiring_by_backup_id::text FROM checklist.backup_sealed_objects WHERE object_id=$1",
    )
    .bind(obj_x)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(retiring, None);
    let mut tx = g.f.pool.begin().await.unwrap();
    let loc = g.recovery.locator(loc_x).unwrap();
    let res = verify_retire_batch_unreferenced(&mut tx, &Uuid::new_v4().to_string(), &[loc]).await;
    assert!(matches!(res, Err(StorageError::Unproved)), "live {g1} must block unlink");
    tx.rollback().await.unwrap();
}

async fn simulate_crash_before_batch0(g: &Gear, g0: Uuid, intent: &Value, loc_a: &str) {
    let receipt = claim_once_for_crash(g, g0, intent).await;
    sqlx::query(
        "UPDATE checklist.internal_receipts
         SET details = details || jsonb_build_object('dispatch', $2)
         WHERE id=$1 AND family='backup_trash'",
    )
    .bind(&receipt)
    .bind(loc_a)
    .execute(&g.f.pool)
    .await
    .unwrap();
}

async fn seed_purge_job(g: &Gear, obj_backed: Uuid) -> String {
    let job_id = Uuid::new_v4().to_string();
    let (size, sha_hex): (i64, String) = sqlx::query_as(
        "SELECT size::bigint, encode(sha256, 'hex') FROM checklist.objects WHERE id=$1",
    ).bind(obj_backed).fetch_one(&g.f.pool).await.unwrap();
    let desc = json!({"object_id": obj_backed, "revision": 1, "size": size, "sha256": sha_hex,
        "kind": "attachment", "attachment_id": null, "attachment_revision": null, "reason": null});
    sqlx::query("UPDATE checklist.tickets SET purged=true, purged_at=now() WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(REG_TICKET).execute(&g.f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,task_id,kind,state,cause,revision,created_at,updated_at,storage_order)
         VALUES($1,$2,$3,'ticket_object_delete','running','task_purge',1,now(),now(),nextval('checklist.record_storage_order'))",
    ).bind(&job_id).bind(PROJECT).bind(REG_TICKET).execute(&g.f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,ordinal,object_id,size,sha256,section,reason,reference_match,state,descriptor)
         SELECT $1,0,o.id,o.size,o.sha256,'originals',NULL,true,'pending',$3 FROM checklist.objects o WHERE o.id=$2",
    ).bind(&job_id).bind(obj_backed).bind(&desc).execute(&g.f.pool).await.unwrap();
    job_id
}

async fn verify_draining_blocks_and_aborts(g: &Gear, obj_backed: Uuid) {
    let job_id = seed_purge_job(g, obj_backed).await;
    let (op, _lease, _run) = start_backup(g, &g.service()).await;
    g.capture.begin(op).await.unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    let blocked = recheck_ticket_item(&mut tx, PROJECT, &job_id, obj_backed, None).await;
    assert!(matches!(blocked, Err(checklist_store_core::Error::RetentionUnproved)), "{blocked:?}");
    tx.rollback().await.unwrap();

    g.capture.abort(op).await.unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    let ok = recheck_ticket_item(&mut tx, PROJECT, &job_id, obj_backed, None).await;
    assert!(ok.is_ok(), "recheck after abort should pass: {ok:?}");
    tx.rollback().await.unwrap();
}

async fn verify_orphan_swept(g: &Gear, obj_y: Uuid, loc_y: &str) {
    expire_object(&g.f.pool, obj_y).await;
    assert_eq!(g.capture.preseal_batch(64).await.unwrap().encrypted, 0);
    assert!(!g.backup_root.join(loc_y).exists());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.backup_sealed_objects WHERE object_id=$1")
        .bind(obj_y)
        .fetch_one(&g.f.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}
