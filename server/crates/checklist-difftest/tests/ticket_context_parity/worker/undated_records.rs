//! CL-766: a record without a stored time pages after every dated record,
//! and a cursor that stops among undated records still reaches the rest.
use super::*;
use std::collections::HashSet;

/// More undated attachments than one page holds, so a page ends on one.
/// Ordered by the `occurred::text` output under a linguistic collation,
/// they came first and the timestamp cursor then skipped every dated record.
const UNDATED: usize = 60;

#[checklist_test_pg::pg_test]
async fn worker_context_pages_undated_records_after_dated_ones() {
    let case = WorkerContext::new().await;
    let brief = "Retained project brief";
    let (_, before_rows) = collect_full_records(&case, brief).await;
    let baseline_dated = before_rows
        .iter()
        .filter(|row| row["created_at"].is_string())
        .count();
    let baseline_undated = before_rows.len() - baseline_dated;
    assert!(baseline_dated > 0, "baseline must include dated records");
    assert_distinct_and_undated_last(&before_rows, baseline_dated, baseline_undated, 0);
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
    let (pages, records) = collect_full_records(&case, brief).await;
    assert!(pages > 1);
    assert_distinct_and_undated_last(
        &records,
        baseline_dated,
        baseline_undated + UNDATED,
        UNDATED,
    );
}

async fn collect_full_records(case: &WorkerContext, brief: &str) -> (usize, Vec<Value>) {
    let selector = ("context_revision_id", "prior-context");
    let (mut pages, mut all) = (0, Vec::new());
    let mut cursor: Option<String> = None;
    while pages < 10 {
        let mut args = vec![selector, ("detail_level", "full")];
        args.extend(cursor.as_deref().map(|c| ("history_cursor", c)));
        let page = case.context(&args).await;
        assert_eq!(page["historical_project_context"]["brief"], brief);
        let rows = page["records"].as_array().unwrap();
        assert!(!rows.is_empty(), "every page must advance");
        all.extend(rows.iter().cloned());
        pages += 1;
        cursor = page["next_history_cursor"].as_str().map(str::to_owned);
        assert_eq!(page["has_more_records"], cursor.is_some());
        if cursor.is_none() {
            return (pages, all);
        }
    }
    panic!("paging did not finish in {pages} pages");
}

fn record_key(row: &Value) -> (String, String) {
    let kind = row["record_type"].as_str().expect("record_type").to_owned();
    let id = row["id"].as_str().expect("record id").to_owned();
    (kind, id)
}

fn assert_distinct_and_undated_last(
    records: &[Value],
    expected_dated: usize,
    expected_undated: usize,
    inserted_undated: usize,
) {
    assert_eq!(
        records.len(),
        expected_dated + expected_undated,
        "every record pages once"
    );
    let mut seen = HashSet::with_capacity(records.len());
    let mut seen_undated = false;
    let (mut dated, mut undated) = (0usize, 0usize);
    for (idx, row) in records.iter().enumerate() {
        let key = record_key(row);
        assert!(
            seen.insert(key.clone()),
            "duplicate record across pages at index {idx}: {key:?}"
        );
        if row["created_at"].is_string() {
            assert!(
                !seen_undated,
                "dated record at index {idx} ({key:?}) appeared after an undated record"
            );
            dated += 1;
        } else {
            assert!(row["created_at"].is_null(), "unexpected created_at: {row}");
            seen_undated = true;
            undated += 1;
        }
    }
    assert_eq!(dated, expected_dated, "dated record count mismatch");
    assert_eq!(undated, expected_undated, "undated record count mismatch");
    for n in 1..=inserted_undated {
        let expected = ("attachment".to_owned(), format!("undated-{n}"));
        assert!(
            seen.contains(&expected),
            "missing undated record {expected:?}"
        );
    }
}
