//! CL-704 legacy full v1 generations that incremental generations migrate from.
use super::*;

pub(super) async fn seed_legacy_full_v1(g: &Gear, objects: &[(Uuid, &[u8])]) -> Uuid {
    let gen_id = Uuid::new_v4();
    let mf_id = insert_v1_generation(g, gen_id, objects.len() as i64).await;
    let _ = mf_id;
    for &(id, bytes) in objects {
        insert_v1_backup_object(g, gen_id, id, bytes).await;
    }
    gen_id
}

pub(super) async fn insert_v1_generation(g: &Gear, gen_id: Uuid, count: i64) -> Uuid {
    let mf_id = Uuid::new_v4();
    let mf_loc = g
        .recovery
        .locator(&format!("system/backups/{gen_id}/manifest/{mf_id}"))
        .unwrap();
    let mf_proof = g
        .recovery
        .upload_bytes(&mf_loc, b"{\"format\":\"v1\"}\n")
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.objects
           (id,object_series_id,kind,revision,object_version,bucket_role,bucket,object_key,
            display_name,sha256,size,state,created_at,updated_at)
         VALUES($1,$1,'backup',1,1,'operator_recovery',$2,$3,'backup',$4,$5,'available',
                now()-interval '2 hours',now()-interval '2 hours')",
    )
    .bind(mf_id)
    .bind(mf_loc.bucket())
    .bind(mf_loc.key())
    .bind(mf_proof.sha256.as_slice())
    .bind(mf_proof.bytes as i64)
    .execute(&g.f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_generations
           (id,revision,state,storage_format,created_at,completed_at,verified_at,
            cleanup_proof_order,object_count,manifest_object,manifest_sha256)
         VALUES($1,1,'complete','full_v1',now()-interval '2 hours',now()-interval '2 hours',
                now()-interval '2 hours',nextval('checklist.cleanup_backup_proof_order'),$2,$3,$4)",
    )
    .bind(gen_id.to_string())
    .bind(count)
    .bind(mf_id)
    .bind(mf_proof.sha256.as_slice())
    .execute(&g.f.pool)
    .await
    .unwrap();
    mf_id
}

pub(super) async fn insert_v1_backup_object(g: &Gear, gen_id: Uuid, id: Uuid, bytes: &[u8]) {
    let (sha, size): (Vec<u8>, i64) =
        sqlx::query_as("SELECT sha256::bytea, size::bigint FROM checklist.objects WHERE id=$1")
            .bind(id)
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    let dst = g
        .recovery
        .locator(&format!("system/backups/{gen_id}/managed/{id}"))
        .unwrap();
    g.recovery.upload_bytes(&dst, bytes).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
         VALUES($1,$2,$3,$4,$5,now())",
    )
    .bind(gen_id.to_string())
    .bind(id)
    .bind(sha)
    .bind(size)
    .bind(dst.key())
    .execute(&g.f.pool)
    .await
    .unwrap();
}
