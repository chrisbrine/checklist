//! CL-715: compact and named `task_list` reads fetch only the ticket values they need.
//! Every narrow row equals the full row's projection on filtered, empty, delta and
//! multi-page reads in two projects, and a wire trace shows that SQL returns no
//! unrequested brief, acceptance or wide custom value.
use super::compact_oracle::{
    DERIVED, MIXED, TITLE, WIDE, assert_same_page, compact_of, named_of, tasks,
};
use super::compact_seed::{
    ACCEPT_MARK, BOARD, BRIEF_MARK, OTHER, OTHER_MARK, RISK_MARK, seed_board,
};
use super::wire_meter::WireMeter;
use super::*;

pub(crate) const STATE_KEY: [u8; 32] = [15; 32];

pub(crate) fn grants() -> [(String, i64); 2] {
    [(PROJECT.to_owned(), 1), (OTHER_PROJECT.to_owned(), 1)]
}

pub(crate) fn worker_state<'a>(grants: &'a [(String, i64)]) -> ReadState<'a> {
    ReadState {
        binding: json!("cl715-worker"),
        key: &STATE_KEY,
        owner: false,
        grants,
    }
}

pub(crate) async fn read(db: &mut PgConnection, project: &str, args: &Value) -> Value {
    let grants = grants();
    let state = worker_state(&grants);
    ticket_page::page(db, Some(project), args, &state)
        .await
        .unwrap_or_else(|fault| panic!("{args}: {fault:?}"))
        .0
}

fn merged(base: &Value, extra: &Value) -> Value {
    let mut args = base.clone();
    for (field, value) in extra.as_object().unwrap() {
        args[field] = value.clone();
    }
    args
}

/// The named field sets for `PROJECT`; another project validates only its own detail keys.
const SETS: [&[&str]; 4] = [TITLE, MIXED, DERIVED, WIDE];

/// One filter at full, compact and each named level: same page, projected rows.
async fn assert_levels(
    db: &mut PgConnection,
    project: &str,
    filter: &Value,
    sets: &[&[&str]],
) -> usize {
    let full = read(db, project, filter).await;
    let compact = read(
        db,
        project,
        &merged(filter, &json!({"detail_level":"compact"})),
    )
    .await;
    assert_same_page(&compact, &full);
    let expected: Vec<Value> = tasks(&full).iter().map(compact_of).collect();
    assert_eq!(tasks(&compact), expected, "compact {filter}");
    for &fields in sets {
        let named = read(db, project, &merged(filter, &json!({"fields":fields}))).await;
        assert_same_page(&named, &full);
        let expected: Vec<Value> = tasks(&full).iter().map(|r| named_of(r, fields)).collect();
        assert_eq!(tasks(&named), expected, "fields {fields:?} {filter}");
    }
    tasks(&full).len()
}

/// Walk every page of a filter at full and title-only levels with their own cursors.
async fn assert_pages(db: &mut PgConnection, filter: &Value, limit: usize) -> usize {
    let mut full_args = merged(filter, &json!({"limit":limit}));
    let mut title_args = merged(&full_args, &json!({"fields":TITLE}));
    let mut seen = 0;
    loop {
        let full = read(db, PROJECT, &full_args).await;
        let title = read(db, PROJECT, &title_args).await;
        assert_same_page(&title, &full);
        let expected: Vec<Value> = tasks(&full).iter().map(|r| named_of(r, TITLE)).collect();
        assert_eq!(tasks(&title), expected, "page at {seen}");
        seen += expected.len();
        if full["has_more"] != true {
            return seen;
        }
        full_args["cursor"] = full["next_cursor"].clone();
        title_args["cursor"] = title["next_cursor"].clone();
    }
}

#[checklist_test_pg::pg_test]
async fn narrow_rows_match_full_rows_across_filters_pages_and_projects() {
    let f = Fixture::new().await;
    seed_board(&f.pool).await;
    let mut db = f.pool.acquire().await.unwrap();
    let filters = [
        json!({"limit":200}),
        json!({"limit":200,"text":"ticket 1"}),
        json!({"limit":200,"status_ids":["cr-active"]}),
        json!({"limit":200,"epic_id":"cr-epic"}),
        json!({"limit":200,"triage_id":"cr-g1"}),
        json!({"limit":200,"keys":["CR-600","cr-7","CR-9999"]}),
        json!({"limit":200,"archived":true}),
        json!({"ids":["cr-600","cr-38","cr-97","cr-missing"]}),
    ];
    for filter in &filters {
        let rows = assert_levels(&mut db, PROJECT, filter, &SETS).await;
        assert!(rows > 0, "{filter}");
    }
    let empty = json!({"limit":200,"text":"no such compact text"});
    assert_eq!(assert_levels(&mut db, PROJECT, &empty, &SETS).await, 0);
    let all = json!({});
    let total = read(&mut db, PROJECT, &all).await["total"]
        .as_u64()
        .unwrap();
    assert!(total > 900 && total < BOARD as u64, "{total}");
    assert_eq!(assert_pages(&mut db, &all, 37).await as u64, total);
    let queued = json!({"status_ids":["cr-queued"]});
    assert!(assert_pages(&mut db, &queued, 50).await > 100);
    assert_isolated(&mut db).await;
}

/// The same IDs in another project never leak into either project's reads.
async fn assert_isolated(db: &mut PgConnection) {
    let filter = json!({"limit":200});
    let rows = assert_levels(db, OTHER_PROJECT, &filter, &[TITLE, MIXED]).await;
    assert_eq!(rows as i64, OTHER);
    let title = merged(&filter, &json!({"fields":TITLE}));
    let other = read(db, OTHER_PROJECT, &title).await;
    assert!(
        tasks(&other)
            .iter()
            .all(|row| { row["title"].as_str().unwrap().starts_with(OTHER_MARK) })
    );
    let own = read(db, PROJECT, &title).await;
    assert!(!own.to_string().contains(OTHER_MARK));
    let delta = json!({"ids":["cr-1","cr-2"],"fields":["title","estimate"]});
    let other = read(db, OTHER_PROJECT, &delta).await;
    assert_eq!(tasks(&other)[0]["estimate"], OTHER_MARK);
    let own = read(db, PROJECT, &delta).await;
    assert!(!own.to_string().contains(OTHER_MARK));
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// Whether the server bytes of one read carry each marked value.
fn assert_marks(bytes: &[u8], marks: &[&str], present: bool, read: &str) {
    for mark in marks {
        assert_eq!(contains(bytes, mark), present, "{read} returned {mark}");
    }
}

/// Read once through the wire meter and return the server bytes that SQL sent.
pub(crate) async fn traced(meter: &WireMeter, db: &mut PgConnection, args: &Value) -> Vec<u8> {
    let before = meter.totals();
    meter.capture();
    let reply = read(db, PROJECT, args).await;
    let bytes = meter.take();
    let used = meter.totals().since(before);
    let rows = tasks(&reply).len();
    println!("CL715 trace args={args} tasks={rows} wire={used:?}");
    bytes
}

#[checklist_test_pg::pg_test]
async fn narrow_reads_receive_no_unrequested_wide_values() {
    let f = Fixture::new().await;
    seed_board(&f.pool).await;
    let meter = WireMeter::start(&f.pool.connect_options()).await;
    let mut db = meter.connect().await;
    let page = json!({"limit":200});
    let full = traced(&meter, &mut db, &page).await;
    let wide = traced(&meter, &mut db, &merged(&page, &json!({"fields":WIDE}))).await;
    let wide_marks = [BRIEF_MARK, ACCEPT_MARK, RISK_MARK];
    assert_marks(&full, &wide_marks, true, "full");
    assert_marks(&wide, &wide_marks, true, "wide fields");
    for extra in [
        json!({"fields":TITLE}),
        json!({"detail_level":"compact"}),
        json!({"fields":MIXED}),
        json!({"fields":DERIVED}),
    ] {
        let bytes = traced(&meter, &mut db, &merged(&page, &extra)).await;
        let marks = [BRIEF_MARK, ACCEPT_MARK, RISK_MARK, OTHER_MARK];
        assert_marks(&bytes, &marks, false, &extra.to_string());
    }
}
