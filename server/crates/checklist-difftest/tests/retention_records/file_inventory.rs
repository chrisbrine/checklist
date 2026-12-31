use super::*;

// More files than the old per-ticket limit, including a short last page.
const FILES: i32 = 21_237;

#[checklist_test_pg::pg_test]
async fn archive_advances_past_a_full_page_without_originals() {
    let (_serial, f, service) = regression_fixture().await;
    archive_original(&f, &service).await;
    seed_files(&f, "archive-ticket", 512).await;
    let preview = archive_preview(&f, &service).await;
    assert_eq!(preview["attachment_ids"], json!(["live-managed-original"]));
}

async fn seed_files(f: &Fixture, task: &str, count: i32) {
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
             object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at,hold)
         SELECT id,id,$1,$3,'source_capture',1,1,'fixture',
             'folder/'||(n/200)||'/file-'||n,'file-'||n,1,sha256('x'::bytea),
             'available',now(),now(),n IN (512,513,$2)
         FROM (SELECT n,lpad(to_hex(n),32,'0')::uuid AS id FROM generate_series(1,$2::int) n) files",
    )
    .bind(PROJECT)
    .bind(count)
    .bind(task)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn share_tail(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,
             project_id,ticket_id,active)
         VALUES (lpad(to_hex($2::int),32,'0')::uuid,'attachment','foreign-file','original',
             $1,'other',true)",
    )
    .bind(PROJECT)
    .bind(FILES - 1)
    .execute(&f.pool)
    .await
    .unwrap();
}

#[checklist_test_pg::pg_test]
async fn overdue_folder_records_every_file_and_preserves_holds_past_the_old_limit() {
    let (_serial, f, _) = regression_fixture().await;
    ticket(&f, "folder", 1, "done", false, 45).await;
    ticket(&f, "other", 2, "open", false, 1).await;
    seed_files(&f, "folder", FILES).await;
    share_tail(&f).await;
    f.store.retention_scan_turn().await.unwrap();
    assert!(scalar(&f, "SELECT purged FROM checklist.tickets WHERE id='folder'").await);
    let exact: bool = sqlx::query_scalar(
        "SELECT count(*)=$2 AND count(DISTINCT i.object_id)=$2 AND min(i.ordinal)=0
              AND max(i.ordinal)=$2-1 AND bool_and(i.state='retained')
              AND bool_and(i.object_id=lpad(to_hex(i.ordinal+1),32,'0')::uuid)
              AND count(*) FILTER(WHERE i.reason='held' AND i.ordinal IN (511,512,$2-1))=3
              AND count(*) FILTER(WHERE i.reason='shared_reference' AND i.ordinal=$2-2)=1
              AND count(*) FILTER(WHERE i.reason='backup_required')=$2-4
         FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id
         WHERE j.project_id=$1 AND j.task_id='folder' AND j.cause='task_purge'
           AND j.item_count=$2 AND i.section='originals'",
    )
    .bind(PROJECT)
    .bind(i64::from(FILES))
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(exact);
}
