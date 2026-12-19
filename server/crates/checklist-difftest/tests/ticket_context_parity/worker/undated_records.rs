//! CL-766: a record without a stored time pages after every dated record,
//! and a cursor that stops among undated records still reaches the rest.
use super::*;

/// More undated attachments than one page holds, so a page ends on one.
/// Ordered by the `occurred::text` output under a linguistic collation,
/// they came first and the timestamp cursor then skipped every dated record.
const UNDATED: usize = 60;

#[tokio::test]
async fn worker_context_pages_undated_records_after_dated_ones() {
    let case = WorkerContext::new().await;
    let brief = "Retained project brief";
    let (_, before) = walk_full_records(&case, brief).await;
    sqlx::query(
        "INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability)
         SELECT $1,'undated-'||n,1,$2,'Undated','reference','available'
         FROM generate_series(1,$3) n",
    )
    .bind(PROJECT)
    .bind(TASK)
    .bind(UNDATED as i64)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let (pages, records) = walk_full_records(&case, brief).await;
    assert_eq!(records, before + UNDATED, "every record pages once");
    assert!(pages > 1);
    let first = case.context(&[("detail_level", "full")]).await;
    let newest = &first["records"][0];
    assert!(newest["created_at"].is_string(), "{newest}");
}
