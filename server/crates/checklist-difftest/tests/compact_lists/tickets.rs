//! CL-639: MCP `task_list` returns compact rows by default. Each compact value equals the
//! full row's value on empty, filtered and multi-page results; named `fields`,
//! `detail_level:"full"` and the HTTP query route keep full-row values. Shared helpers for
//! the Triage, project, schema and byte cases in `others`.
use super::seed::{TICKETS, seed};
use super::*;

#[path = "sources.rs"]
mod sources;

const SCHEMA: &str = include_str!("../../../../../contracts/compact-list-rows.schema.json");
const EXAMPLE: &str = include_str!("../../../../../examples/compact-list-rows.json");
const TICKET_FIELDS: [&str; 10] = [
    "id",
    "key",
    "revision",
    "title",
    "status_name",
    "status_category",
    "priority",
    "effective_readiness",
    "pickup_eligible",
    "epic_id",
];
const BLOCKER_FIELDS: [&str; 4] = ["task_id", "key", "status_name", "legacy_reference"];

pub(super) async fn list(case: &Case, tool: &str, args: Value) -> Value {
    case.mcp(tool, &args).await
}

pub(super) fn with(args: &Value, extra: Value) -> Value {
    let mut args = args.clone();
    for (field, value) in extra.as_object().unwrap() {
        args[field] = value.clone();
    }
    args
}

pub(super) fn restrict(row: &Value, fields: &[&str]) -> Value {
    let kept = fields
        .iter()
        .filter_map(|&field| Some((field.to_owned(), row.get(field)?.clone())));
    Value::Object(kept.collect())
}

pub(super) fn rows<'a>(reply: &'a Value, list: &str) -> &'a [Value] {
    reply[list]
        .as_array()
        .unwrap_or_else(|| panic!("{list}: {reply}"))
}

/// The concise blockers that a compact row derives from the full row.
fn concise_blockers(full: &Value) -> Option<Value> {
    let blockers = full["prerequisite_blockers"].as_array()?;
    let concise = blockers
        .iter()
        .take(5)
        .map(|edge| restrict(edge, &BLOCKER_FIELDS));
    (!blockers.is_empty()).then(|| json!(concise.collect::<Vec<_>>()))
}

fn assert_ticket_rows(compact: &[Value], full: &[Value], named: &[Value]) {
    assert_eq!(compact.len(), full.len());
    assert_eq!(named.len(), full.len());
    for ((compact, full), named) in compact.iter().zip(full).zip(named) {
        assert_eq!(
            named,
            &restrict(full, &TICKET_FIELDS),
            "named fields: {named}"
        );
        let mut row = compact.clone();
        let fields = row.as_object_mut().unwrap();
        let blockers = fields.remove("blockers");
        let count = fields.remove("blocker_count");
        let truncated = fields.remove("blockers_truncated");
        assert_eq!(&row, named, "compact: {compact}");
        assert_eq!(blockers, concise_blockers(full), "blockers: {compact}");
        let total = full["prerequisite_blockers"].as_array().map_or(0, Vec::len);
        assert_eq!(truncated, (total > 5).then_some(json!(true)), "{compact}");
        assert_eq!(count, (total > 5).then_some(json!(total)), "{compact}");
    }
}

/// One page of tickets at three levels, each continuing its own cursor: compact rows
/// equal full rows and named fields, with the same counts.
async fn ticket_page(case: &Case, args: &Value, previous: Option<&[Value; 3]>) -> [Value; 3] {
    let levels = [
        json!({}),
        json!({"detail_level":"full"}),
        json!({"fields":TICKET_FIELDS}),
    ];
    let mut replies = Vec::new();
    for (level, extra) in levels.into_iter().enumerate() {
        let mut call = with(args, extra);
        if let Some(previous) = previous {
            call["cursor"] = previous[level]["next_cursor"].clone();
        }
        replies.push(list(case, "task_list", call).await);
    }
    let [compact, full, named]: [Value; 3] = replies.try_into().unwrap();
    assert_eq!(compact["detail_level"], "compact", "{compact}");
    for page in [&compact, &full, &named] {
        assert_eq!(
            page.get("sources"),
            previous.is_none().then_some(&json!([]))
        );
    }
    assert!(full.get("detail_level").is_none() && named.get("detail_level").is_none());
    for field in ["total", "has_more"] {
        assert_eq!(compact[field], full[field], "{field}: {compact}");
        assert_eq!(named[field], full[field], "{field}: {named}");
    }
    for cursor in ["next_cursor", "previous_cursor"] {
        assert_eq!(
            compact[cursor].is_string(),
            full[cursor].is_string(),
            "{cursor}"
        );
    }
    let named_rows = rows(&named, "tasks");
    assert_ticket_rows(rows(&compact, "tasks"), rows(&full, "tasks"), named_rows);
    [compact, full, named]
}

pub(super) fn ids(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
}

/// A compact cursor refuses a full read and named fields that equal the compact set.
async fn assert_cursor_binds_the_level(case: &Case, args: &Value, cursor: &Value) {
    let mut same_set: Vec<_> = TICKET_FIELDS[3..].to_vec();
    same_set.push("prerequisite_blockers");
    for level in [json!({"detail_level":"full"}), json!({"fields":same_set})] {
        let crossed = list(
            case,
            "task_list",
            with(&with(args, level), json!({"cursor":cursor})),
        )
        .await;
        assert_eq!(crossed["error"]["code"], "CURSOR_RESET", "{crossed}");
    }
}

/// Walk every page at the three levels. A cursor binds its level, so a compact cursor
/// refuses a full read explicitly instead of skipping or repeating rows.
async fn walk_pages(case: &Case, args: &Value) -> usize {
    let mut page = ticket_page(case, args, None).await;
    assert_cursor_binds_the_level(case, args, &page[0]["next_cursor"]).await;
    let mut seen = ids(rows(&page[0], "tasks"));
    let mut pages = 1;
    while page[0]["has_more"] == true {
        page = ticket_page(case, args, Some(&page)).await;
        seen.extend(ids(rows(&page[0], "tasks")));
        pages += 1;
    }
    let total = page[1]["total"].as_u64().unwrap() as usize;
    assert_eq!(seen.len(), total);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), total, "every ticket once");
    pages
}

/// The pinned fixture's blocked, truncated and legacy rows, and its long full rows.
fn assert_fixture_rows(compact: &Value, full: &Value) {
    let blocked = rows(compact, "tasks")
        .iter()
        .find(|row| row["key"] == "CMP-20")
        .unwrap();
    assert_eq!(
        blocked["blockers"].as_array().unwrap().len(),
        5,
        "{blocked}"
    );
    assert_eq!(
        (&blocked["blockers_truncated"], &blocked["blocker_count"]),
        (&json!(true), &json!(6))
    );
    let legacy = rows(compact, "tasks")
        .iter()
        .find(|row| row["key"] == "CMP-22")
        .unwrap();
    assert_eq!(
        legacy["blockers"],
        json!([{"legacy_reference":"OLD-7"}]),
        "{legacy}"
    );
    let seeded = rows(full, "tasks")
        .iter()
        .filter(|row| row["key"] != "cmp-0");
    assert!(
        seeded
            .clone()
            .all(|row| row["brief"].is_string() && row["acceptance"].is_array())
    );
    assert!(seeded.count() == TICKETS - 1);
}

#[checklist_test_pg::pg_test]
async fn compact_ticket_rows_match_full_rows_and_named_fields() {
    let case = Case::new().await;
    let empty = json!({"project_id":PROJECT});
    let [compact, ..] = ticket_page(&case, &empty, None).await;
    assert_eq!(compact["total"], 0, "{compact}");
    let orchestrated = seed(&case).await;
    let all = json!({"project_id":PROJECT,"limit":200});
    let [compact, full, _] = ticket_page(&case, &all, None).await;
    assert_eq!(compact["total"], TICKETS, "{compact}");
    assert_contract("task_list", &compact);
    assert_fixture_rows(&compact, &full);
    for filter in [
        json!({"text":"no such fixture text"}),
        json!({"status_ids":["active"]}),
        json!({"epic_id":"fixture-epic","archived":false,"text":"ticket 2"}),
        json!({"triage_id":"cmp-t1"}),
        json!({"triage_id":orchestrated}),
        json!({"keys":["cmp-20","CMP-3","CMP-404"]}),
    ] {
        ticket_page(&case, &with(&all, filter), None).await;
    }
    assert_eq!(
        walk_pages(&case, &json!({"project_id":PROJECT,"limit":7})).await,
        5
    );
    assert_eq!(
        walk_pages(
            &case,
            &json!({"project_id":PROJECT,"limit":4,"status_ids":["queued"]})
        )
        .await,
        5
    );
    compatibility_routes(&case, &all, &full, &compact).await;
}

/// The HTTP query route keeps full rows unless it asks for compact rows, and owner
/// reads keep their projections.
async fn compatibility_routes(case: &Case, all: &Value, full: &Value, compact: &Value) {
    let path = format!("/v1/queries/task_list?project_id={PROJECT}&limit=200");
    let (status, http) = case.get(&case.root, &path).await;
    assert_eq!(status, StatusCode::OK, "{http}");
    assert_eq!(rows(&http["data"], "tasks"), rows(full, "tasks"));
    assert!(http["data"].get("detail_level").is_none(), "{http}");
    let compact_path = format!("{path}&detail_level=compact");
    let (status, http) = case.get(&case.root, &compact_path).await;
    assert_eq!(status, StatusCode::OK, "{http}");
    assert_eq!(rows(&http["data"], "tasks"), rows(compact, "tasks"));
    let owner = &case.fixture.owner;
    let (status, owned) = case.get(owner, &path).await;
    assert_eq!(status, StatusCode::OK, "{owned}");
    assert_eq!(ids(rows(&owned["data"], "tasks")), ids(rows(full, "tasks")));
    assert!(owned["data"].get("detail_level").is_none(), "{owned}");
    let bad = list(
        case,
        "task_list",
        with(all, json!({"detail_level":"summary"})),
    )
    .await;
    assert_eq!(bad["error"]["code"], "INVALID_INPUT", "{bad}");
    assert_eq!(bad["error"]["details"]["field"], "detail_level", "{bad}");
}

pub(super) fn assert_contract(tool: &str, reply: &Value) {
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    let validator = jsonschema::draft202012::options().build(&schema).unwrap();
    validator.validate(&json!({tool: reply})).unwrap();
    let example: Value = serde_json::from_str(EXAMPLE).unwrap();
    validator.validate(&example).unwrap();
    let mut extra = example.clone();
    extra["task_list"]["tasks"][0]["brief"] = json!("a full-row field");
    assert!(!validator.is_valid(&extra));
    extra = example.clone();
    extra["task_list"]["tasks"][0]["source"]["url"] = json!("https://example.invalid/42");
    assert!(!validator.is_valid(&extra));
    extra = example.clone();
    extra["task_list"]["sources"][0]["short_ref"] = json!("#42");
    assert!(!validator.is_valid(&extra));
    extra = example;
    extra["project_list"]["projects"][0]["pinned_decisions"] = json!([]);
    assert!(!validator.is_valid(&extra));
}
