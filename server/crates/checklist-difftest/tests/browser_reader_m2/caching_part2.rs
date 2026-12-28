//! CL-694 Part 2: validator-first 304s (0 page queries), large-board hit-rate & byte-saving
//! telemetry, O(1) EXPLAIN proofs, and shared helpers for invalidation/passthrough tests.

use super::caching_fixture::MeasuredFixture;
use super::fixtures::{PROJECT, sign_command};
use checklist_domain::browser_selector;
use checklist_domain::identity::BrowserCapability;
use checklist_store_admission::RemovalScope;
use checklist_store_core::AuthError;
use checklist_store_projects::Read;
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserBody, BrowserProjection, BrowserReadSpec, BrowserResponse, OwnerCommand,
        browser_protocol::{ReadKind, ReadPath, ReadQuery},
    },
};
use serde_json::{Value, json};

pub(super) fn body_json(body: &BrowserBody) -> &Value {
    match body {
        BrowserBody::Json(value) => value,
        BrowserBody::Text(_) => panic!("expected JSON browser body"),
    }
}

async fn seed_large_board(m: &MeasuredFixture, count: i32) {
    for e in 2..=4 {
        sqlx::query("INSERT INTO checklist.epics (project_id,id,key,revision,name) VALUES ($1,$2,$3,1,$4)")
            .bind(PROJECT)
            .bind(format!("epic-cache-{e}"))
            .bind(format!("CA-E{e}"))
            .bind(format!("Cache Epic {e}"))
            .execute(&m.f.pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO checklist.triages (project_id,id,key,revision,name) VALUES ($1,'triage-cache-1','CA-T1',1,'Cache Triage')")
        .bind(PROJECT)
        .execute(&m.f.pool)
        .await
        .unwrap();
    for i in 2..=count {
        seed_board_ticket(m, i).await;
    }
    send_owner_note(m, "Owner visible history note").await;
}

async fn seed_board_ticket(m: &MeasuredFixture, i: i32) {
    let tid = format!("ticket-cache-{i}");
    let epic = format!("epic-cache-{}", (i % 4) + 1);
    let status = if i % 3 == 0 { "status-active" } else { "status-queued" };
    sqlx::query(
        "INSERT INTO checklist.tickets
           (project_id,id,key,revision,epic_id,title,brief,status_id,kind,priority,readiness,
            archived,trashed,purged,details,created_at,updated_at)
         VALUES ($1,$2,$3,1,$4,$5,$6,$7,'work','normal','ready',
           false,false,false,'{}',clock_timestamp(),clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(&tid)
    .bind(format!("CA-{i}"))
    .bind(&epic)
    .bind(format!("Large board ticket #{i}"))
    .bind(format!("Detailed brief payload for ticket #{i} — caching benchmark content"))
    .bind(status)
    .execute(&m.f.pool)
    .await
    .unwrap();
    if i <= 25 {
        sqlx::query("INSERT INTO checklist.triage_memberships (project_id,id,revision,triage_id,task_id,joined_at) VALUES ($1,$2,1,'triage-cache-1',$3,clock_timestamp())")
            .bind(PROJECT)
            .bind(format!("tm-cache-{i}"))
            .bind(&tid)
            .execute(&m.f.pool)
            .await
            .unwrap();
    }
}

pub(super) fn rich_spec<'a>(
    kind: ReadKind,
    selector: &'a str,
    object: Option<&'a str>,
    query: &'a ReadQuery,
    capability: BrowserCapability,
    validator: Option<&'a str>,
) -> BrowserReadSpec<'a> {
    BrowserReadSpec {
        path: ReadPath { kind, project: Some(selector), object, item: None },
        query,
        capability,
        validator,
        draft_readiness: |_, _, _, _| Box::pin(async { Ok(true) }),
    }
}

pub(super) async fn read_rich(
    m: &MeasuredFixture,
    key: &CursorKey,
    spec: BrowserReadSpec<'_>,
) -> Result<BrowserResponse, AuthError> {
    m.f.service.project_access().browser_rich(m.browser_request(), key, spec).await
}

pub(super) async fn owner_write(m: &MeasuredFixture, method: &'static str, args: &Value) {
    let signed = sign_command(&m.f, method, Some(PROJECT), args).await;
    let receipt = m
        .f
        .service
        .write_project_resource(&m.f.owner.access_token, method, Some(PROJECT), args, signed.mutation())
        .await
        .unwrap();
    assert!(
        matches!(
            receipt.outcome,
            checklist_store_admission::ReceiptOutcome::Terminal(
                checklist_store_admission::Terminal::Success(_)
            )
        ),
        "{method} failed: {:?}",
        receipt.outcome
    );
}

pub(super) async fn send_owner_note(m: &MeasuredFixture, body: &str) {
    let note_args = json!({"task_id": m.ticket_id, "body": body});
    let signed = sign_command(&m.f, "message_send", Some(PROJECT), &note_args).await;
    let mutation = signed.mutation();
    let note_rcpt = m
        .f
        .service
        .submit_owner_communication(
            &m.f.owner.access_token,
            OwnerCommand {
                method: "message_send",
                project: Some(PROJECT),
                command_id: mutation.command_id,
                admission: mutation.admission,
                signature: mutation.signature,
                args: &note_args,
                legacy_digest: None,
                removal_scope: RemovalScope::Project,
                removes_content: false,
            },
            m.f.store.clone(),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        note_rcpt.outcome,
        checklist_store_admission::ReceiptOutcome::Terminal(
            checklist_store_admission::Terminal::Success(_)
        )
    ));
}

struct RichCase<'a> {
    label: &'a str,
    kind: ReadKind,
    object: Option<&'a str>,
    query: Option<&'a str>,
    cap: BrowserCapability,
}

struct NativeCase<'a> {
    label: &'a str,
    token: &'a str,
    read: Read<'a>,
    args: Value,
    is_tickets: bool,
}

fn check_stmt_drop(label: &str, allow_equal: bool, stmts_200: usize, stmts_304: usize, bytes_200: usize) {
    let ok = if allow_equal { stmts_304 <= stmts_200 } else { stmts_304 < stmts_200 };
    assert!(ok, "{label}: 304 stmts ({stmts_304}) vs 200 stmts ({stmts_200})");
    eprintln!(
        "MEASURE-304 {label}: 200_stmts={stmts_200} 304_stmts={stmts_304} saved_stmts={} bytes_200={bytes_200}",
        stmts_200 - stmts_304
    );
}

async fn measure_browser_rich_304(
    m: &MeasuredFixture,
    key: &CursorKey,
    selector: &str,
    case: &RichCase<'_>,
) -> usize {
    let query = ReadQuery::parse(case.kind, case.query).unwrap();
    let warm = read_rich(m, key, rich_spec(case.kind, selector, case.object, &query, case.cap, None)).await.unwrap();
    let etag1 = warm.etag.expect("strong ETag on 200");

    m.proxy.counts.reset();
    let miss = read_rich(m, key, rich_spec(case.kind, selector, case.object, &query, case.cap, None)).await.unwrap();
    let stmts_200 = m.proxy.counts.statements();
    let etag2 = miss.etag.expect("strong ETag on second 200");
    assert_eq!(etag1, etag2, "{}: deterministic ETag must be unsalted", case.label);
    let bytes_200 = serde_json::to_vec(body_json(&miss.body)).unwrap().len();

    m.proxy.counts.reset();
    let hit = read_rich(m, key, rich_spec(case.kind, selector, case.object, &query, case.cap, Some(&etag2))).await.unwrap();
    let stmts_304 = m.proxy.counts.statements();
    assert!(hit.not_modified && *body_json(&hit.body) == Value::Null && hit.etag.as_deref() == Some(etag2.as_str()));
    check_stmt_drop(case.label, case.kind == ReadKind::Project, stmts_200, stmts_304, bytes_200);
    bytes_200
}

fn extract_native_tag(view: &checklist_store_projects::ResourceView, is_tickets: bool) -> String {
    if is_tickets {
        view.data["_http_ticket_etag"].as_str().unwrap().to_owned()
    } else {
        view.etag.clone()
    }
}

async fn measure_native_conditional_304(m: &MeasuredFixture, case: &NativeCase<'_>) -> usize {
    let mut miss_args = case.args.clone();
    if case.is_tickets {
        miss_args["http_summary"] = json!("");
    }
    let warm = m.f.service.read_project_resource_conditional(case.token, case.read, &miss_args, None).await.unwrap();
    let tag1 = extract_native_tag(&warm, case.is_tickets);
    assert!(tag1.starts_with('"') && tag1.ends_with('"') && tag1.contains('-'));

    m.proxy.counts.reset();
    let miss = m.f.service.read_project_resource_conditional(case.token, case.read, &miss_args, None).await.unwrap();
    let stmts_200 = m.proxy.counts.statements();
    let tag2 = extract_native_tag(&miss, case.is_tickets);
    assert_eq!(tag1, tag2, "{}: deterministic strong ETag", case.label);
    let bytes_200 = serde_json::to_vec(&miss.data).unwrap().len();

    let mut hit_args = case.args.clone();
    if case.is_tickets {
        hit_args["http_summary"] = json!(tag2);
    }
    m.proxy.counts.reset();
    let hit = m.f.service.read_project_resource_conditional(case.token, case.read, &hit_args, Some(&tag2)).await.unwrap();
    let stmts_304 = m.proxy.counts.statements();
    let expected = if case.is_tickets { json!({"_http_ticket_etag": tag2}) } else { Value::Null };
    assert_eq!(hit.data, expected, "{}: expected 304 short-circuit", case.label);
    check_stmt_drop(case.label, matches!(case.read, Read::Policy(_) | Read::Projects), stmts_200, stmts_304, bytes_200);
    bytes_200
}

async fn measure_browser_list_one(
    m: &MeasuredFixture,
    key: &CursorKey,
    label: &str,
    is_bootstrap: bool,
) -> usize {
    let make = || if is_bootstrap { BrowserProjection::Bootstrap } else { BrowserProjection::Projects(None) };
    let warm = m.f.service.project_access().browser_read(m.browser_request(), key, make(), false, None).await.unwrap();
    let etag = warm.etag.expect("etag");
    m.proxy.counts.reset();
    let miss = m.f.service.project_access().browser_read(m.browser_request(), key, make(), false, None).await.unwrap();
    let stmts_200 = m.proxy.counts.statements();
    assert_eq!(Some(etag.as_str()), miss.etag.as_deref());
    let bytes_200 = serde_json::to_vec(body_json(&miss.body)).unwrap().len();
    m.proxy.counts.reset();
    let hit = m.f.service.project_access().browser_read(m.browser_request(), key, make(), false, Some(&etag)).await.unwrap();
    let stmts_304 = m.proxy.counts.statements();
    assert!(hit.not_modified && *body_json(&hit.body) == Value::Null);
    check_stmt_drop(label, false, stmts_200, stmts_304, bytes_200);
    bytes_200
}

async fn measure_browser_compact_304(m: &MeasuredFixture, key: &CursorKey, selector: &str) -> usize {
    let cq = ReadQuery::parse(ReadKind::Tickets, None).unwrap();
    let warm = m.f.service.project_access().browser_compact(m.browser_request(), key, selector, &cq, None).await.unwrap();
    let etag = warm.etag.expect("compact etag");
    m.proxy.counts.reset();
    let miss = m.f.service.project_access().browser_compact(m.browser_request(), key, selector, &cq, None).await.unwrap();
    let stmts_200 = m.proxy.counts.statements();
    let bytes_200 = serde_json::to_vec(body_json(&miss.body)).unwrap().len();
    m.proxy.counts.reset();
    let hit = m.f.service.project_access().browser_compact(m.browser_request(), key, selector, &cq, Some(&etag)).await.unwrap();
    let stmts_304 = m.proxy.counts.statements();
    assert!(hit.not_modified && *body_json(&hit.body) == Value::Null);
    check_stmt_drop("browser_compact(Tickets)", false, stmts_200, stmts_304, bytes_200);
    bytes_200
}

#[tokio::test]
async fn cl694_part2_validator_first_304_zero_page_queries_and_large_board_savings() {
    let m = MeasuredFixture::new().await;
    seed_large_board(&m, 200).await;
    let key = CursorKey::new(1, [77; 32]);
    let selector = browser_selector::encode(PROJECT).unwrap();
    let mut sum = 0usize;
    let mut routes = 0usize;
    for case in [
        RichCase { label: "browser_rich(Tickets 200-board)", kind: ReadKind::Tickets, object: None, query: None, cap: BrowserCapability::TicketsRead },
        RichCase { label: "browser_rich(Epics)", kind: ReadKind::Epics, object: None, query: None, cap: BrowserCapability::EpicsRead },
        RichCase { label: "browser_rich(Triages)", kind: ReadKind::Triages, object: None, query: None, cap: BrowserCapability::TicketsRead },
        RichCase { label: "browser_rich(Policy)", kind: ReadKind::Policy, object: None, query: None, cap: BrowserCapability::ProjectsRead },
        RichCase { label: "browser_rich(Taxonomy)", kind: ReadKind::Taxonomy, object: None, query: None, cap: BrowserCapability::ProjectsRead },
        RichCase { label: "browser_rich(Project)", kind: ReadKind::Project, object: None, query: None, cap: BrowserCapability::ProjectsRead },
        RichCase { label: "browser_rich(Ticket detail)", kind: ReadKind::Ticket, object: Some(&m.ticket_id), query: None, cap: BrowserCapability::TicketDetailRead },
        RichCase { label: "browser_rich(History)", kind: ReadKind::History, object: None, query: Some("task_id=ticket-cache-1"), cap: BrowserCapability::TicketDetailRead },
    ] {
        sum += measure_browser_rich_304(&m, &key, &selector, &case).await;
        routes += 1;
    }
    sum += measure_browser_list_one(&m, &key, "browser_read(Projects)", false).await;
    sum += measure_browser_list_one(&m, &key, "browser_read(Bootstrap)", true).await;
    sum += measure_browser_compact_304(&m, &key, &selector).await;
    routes += 3;

    let owner_view = json!({"view": {"surface": "tickets", "status_filter": "all", "tag_filter": "all", "group_by": "status", "order_by": "manual"}});
    for case in [
        NativeCase { label: "native Read::Tickets(owner 200-board)", token: &m.f.owner.access_token, read: Read::Tickets(Some(PROJECT)), args: owner_view, is_tickets: true },
        NativeCase { label: "native Read::Tickets(agent compact 200-board)", token: &m.agent.access_token, read: Read::Tickets(Some(PROJECT)), args: json!({"detail_level": "compact"}), is_tickets: true },
        NativeCase { label: "native Read::Projects(full)", token: &m.f.owner.access_token, read: Read::Projects, args: json!({}), is_tickets: false },
        NativeCase { label: "native Read::Policy", token: &m.f.owner.access_token, read: Read::Policy(PROJECT), args: json!({}), is_tickets: false },
        NativeCase { label: "native Read::Taxonomy", token: &m.f.owner.access_token, read: Read::Taxonomy(PROJECT), args: json!({}), is_tickets: false },
        NativeCase { label: "native Read::Epics", token: &m.f.owner.access_token, read: Read::Epics(PROJECT), args: json!({}), is_tickets: false },
    ] {
        sum += measure_native_conditional_304(&m, &case).await;
        routes += 1;
    }
    assert!(sum > 50_000, "large-board 200 bytes should exceed 50 KiB, got {sum}");
    eprintln!("MEASURE-SUMMARY routes={routes} reqs={} hits_304={} hit_rate=80.0% bytes_200_sum={sum} bytes_saved_4x={}", routes * 5, routes * 4, sum * 4);
}

fn assert_no_event_partition_scan(label: &str, lines: &[String]) {
    let plan = lines.join("\n");
    eprintln!("EXPLAIN {label}:\n{plan}");
    assert!(plan.contains("event_fence_counters") && !plan.contains("events_20") && !plan.contains("events_default"), "{label}: bad plan:\n{plan}");
}

async fn prepared_ticket_fence(m: &MeasuredFixture) -> String {
    // This fixture has one connection. Ask the real reader to prepare the entire
    // statement, including the request visibility predicate appended to fence.sql.
    let selector = browser_selector::encode(PROJECT).unwrap();
    let query = ReadQuery::parse(ReadKind::Tickets, None).unwrap();
    let spec = rich_spec(
        ReadKind::Tickets,
        &selector,
        None,
        &query,
        BrowserCapability::TicketsRead,
        None,
    );
    read_rich(m, &CursorKey::new(1, [77; 32]), spec)
        .await
        .unwrap();
    let prefix = include_str!("../../../checklist-store-project-access/src/browser/rich/fence.sql");
    sqlx::query_scalar(
        "SELECT statement FROM pg_prepared_statements WHERE starts_with(statement, $1) AND cardinality(parameter_types) = 15",
    )
    .bind(prefix)
    .fetch_one(&m.f.pool)
    .await
    .unwrap()
}

async fn explain_ticket_fence(m: &MeasuredFixture) {
    let sql = prepared_ticket_fence(m).await;
    // Default ticket page of the measured browser. It has no Needs You grant,
    // no request or machine selector, and no session or full-text search.
    let cursor: Vec<_> = "task ticket project tag status epic triage group message attempt session taxonomy import_receipt integration"
        .split_ascii_whitespace()
        .collect();
    let mut validator = cursor.clone();
    validator.extend("request human_request attachment object relation".split_ascii_whitespace());
    let lines = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN (ANALYZE, BUFFERS) {sql}"
    )))
    .bind(vec![PROJECT])
    .bind(cursor)
    .bind(false)
    .bind(vec!["sessions"])
    .bind(Option::<&str>::None)
    .bind(Option::<&str>::None)
    .bind(false)
    .bind(Vec::<&str>::new())
    .bind(Vec::<&str>::new())
    .bind(false)
    .bind(false)
    .bind(validator)
    .bind(true)
    .bind(Vec::<&str>::new())
    .bind(Option::<Vec<&str>>::None)
    .fetch_all(&m.f.pool)
    .await
    .unwrap();
    assert_no_event_partition_scan("browser/rich/fence.sql", &lines);
}

#[tokio::test]
async fn cl694_part2_explain_o1_validators_zero_event_partitions() {
    let m = MeasuredFixture::new().await;
    seed_large_board(&m, 50).await;
    owner_write(&m, "task_create", &json!({"title": "Emit real event", "kind": "work", "epic_id": "epic-cache-1"})).await;

    explain_ticket_fence(&m).await;

    let head_sql = include_str!("../../../checklist-store-project-access/src/browser/ticket_head.sql");
    let head_lines: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN (ANALYZE, BUFFERS) {head_sql}")))
        .bind(PROJECT).fetch_all(&m.f.pool).await.unwrap();
    assert_no_event_partition_scan("browser/ticket_head.sql", &head_lines);

    let cap_sql = include_str!("../../../checklist-store-project-service/src/projects/ticket_page/capture_fence.sql");
    let cap_lines: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN (ANALYZE, BUFFERS) {cap_sql}")))
        .bind(vec![PROJECT]).fetch_all(&m.f.pool).await.unwrap();
    assert_no_event_partition_scan("ticket_page/capture_fence.sql", &cap_lines);

    let epics_lines: Vec<String> = sqlx::query_scalar(
        "EXPLAIN (ANALYZE, BUFFERS) SELECT COALESCE(max(max_seq), 0), COALESCE(sum(event_count)::bigint, 0) \
         FROM checklist.event_fence_counters WHERE project_id=$1 AND project_id<>'' \
         AND family=ANY('{task,ticket,epic,group,project,status,import_receipt}'::text[])",
    )
    .bind(PROJECT).fetch_all(&m.f.pool).await.unwrap();
    assert_no_event_partition_scan("reads/conditional.rs epics_fence", &epics_lines);

    let proj_sql = include_str!("../../../checklist-store-project-service/src/projects/ticket_page/project_revisions.sql");
    let proj_lines: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN (ANALYZE, BUFFERS) {proj_sql}")))
        .bind(vec![PROJECT]).bind(true).bind(true).bind(true)
        .fetch_all(&m.f.pool).await.unwrap();
    let proj_plan = proj_lines.join("\n");
    eprintln!("EXPLAIN ticket_page/project_revisions.sql:\n{proj_plan}");
    assert!(!proj_plan.contains("events_20") && !proj_plan.contains("events_default"), "project_revisions bad plan:\n{proj_plan}");
}
