use crate::project_rows::summary_request_rows;
use crate::scope::{ResolvedSlices, resolve_slices};
use crate::{
    OverviewScope,
    cursor::{OverviewCursorCodec, Window, snapshot_now},
};
use checklist_domain::protocol::{MAX_ROWS, dto::TicketSummary, like_pattern};
use checklist_store_core::Error;
use checklist_store_ticket_browser::{ReaderRights, tickets::summary_many};
use checklist_store_workspace_queries::{OWNER_VISIBLE_MESSAGE_SQL, SelectionAudience};
use checklist_wire_overview::{OverviewRequestRow, OverviewSummaryEnvelope, OverviewSummaryPage};
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Json};

const DEFAULT_SUMMARY_LIMIT: usize = 25;
const SUMMARY_LOCALE: &str = "en-US";

#[derive(sqlx::FromRow)]
struct RequestSummaryRow {
    total: i64,
    snoozed: i64,
    actionable: i64,
    rows: Json<Vec<Value>>,
}

#[derive(sqlx::FromRow)]
struct TicketSearchRow {
    matched: i64,
    basis: String,
    window: Json<Vec<(String, String)>>,
    search_fits: bool,
}

struct RequestSliceResult {
    count: String,
    snoozed: Option<String>,
    actionable: Option<String>,
    rows: Vec<OverviewRequestRow>,
}

#[derive(Default)]
struct TicketSliceResult {
    matched_count: String,
    tasks: Vec<TicketSummary>,
    previous_cursor: Option<String>,
    next_cursor: Option<String>,
    has_more: bool,
}

pub(crate) async fn read_summary(
    db: &mut PgConnection,
    scope: &OverviewScope<'_>,
    codec: &dyn OverviewCursorCodec,
) -> Result<Value, Error> {
    let slices = resolve_slices(db, scope).await?;
    if slices.ticket_projects.is_empty() && slices.request_projects.is_empty() {
        return Err(Error::CapabilityForbidden);
    }

    let limit = scope.query.limit(DEFAULT_SUMMARY_LIMIT);
    if !(1..=MAX_ROWS).contains(&limit) {
        return Err(Error::InvalidInput);
    }
    let text = scope.query.get("text").unwrap_or_default().trim();
    let cursor = scope.query.get("cursor");

    let requests = load_requests(db, &slices, text, scope.audience).await?;
    let tickets = load_tickets(db, scope, &slices, codec, (text, limit, cursor)).await?;

    let envelope = OverviewSummaryEnvelope {
        schema_version: 1,
        tickets_page: OverviewSummaryPage {
            tickets_available: !slices.ticket_projects.is_empty(),
            requests_available: !slices.request_projects.is_empty(),
            matched_count: tickets.matched_count,
            tasks: tickets.tasks,
            overview_request_count: requests.count,
            overview_requests: requests.rows,
            overview_snoozed_count: requests.snoozed,
            overview_actionable_count: requests.actionable,
            previous_cursor: tickets.previous_cursor,
            next_cursor: tickets.next_cursor,
            has_more: tickets.has_more,
        },
    };
    serde_json::to_value(envelope).map_err(|_| Error::Conflict)
}

async fn load_requests(
    db: &mut PgConnection,
    slices: &ResolvedSlices,
    text: &str,
    audience: SelectionAudience,
) -> Result<RequestSliceResult, Error> {
    if slices.request_projects.is_empty() {
        return Ok(RequestSliceResult {
            count: "0".to_owned(),
            snoozed: None,
            actionable: None,
            rows: Vec::new(),
        });
    }
    let pattern = like_pattern(text);
    let is_owner = matches!(audience, SelectionAudience::Owner);
    let requests_sql = include_str!("sql/summary_requests.sql").replace(
        "/*READABLE_REQUEST*/",
        include_str!("../../checklist-store-core/src/readable_request.sql"),
    );
    let row: RequestSummaryRow = sqlx::query_as(sqlx::AssertSqlSafe(requests_sql))
        .bind(&slices.request_projects)
        .bind(text)
        .bind(&pattern)
        .bind(SUMMARY_LOCALE)
        .bind(&slices.ticket_projects)
        .bind(is_owner)
        .fetch_one(db)
        .await?;
    Ok(RequestSliceResult {
        count: row.total.to_string(),
        snoozed: Some(row.snoozed.to_string()),
        actionable: Some(row.actionable.to_string()),
        rows: summary_request_rows(row.rows.0)?,
    })
}

fn summary_query(
    project: Option<&str>,
    slices: &ResolvedSlices,
    text: &str,
    limit: usize,
) -> Value {
    json!([
        "summary",
        project,
        slices.ticket_projects,
        slices.detail_projects,
        slices.request_projects,
        text,
        limit
    ])
}

async fn load_tickets(
    db: &mut PgConnection,
    scope: &OverviewScope<'_>,
    slices: &ResolvedSlices,
    codec: &dyn OverviewCursorCodec,
    (text, limit, token): (&str, usize, Option<&str>),
) -> Result<TicketSliceResult, Error> {
    if slices.ticket_projects.is_empty() {
        if token.is_some() {
            return Err(Error::CursorReset);
        }
        return Ok(TicketSliceResult {
            matched_count: "0".to_owned(),
            ..Default::default()
        });
    }
    let cursor = Window {
        codec,
        now: snapshot_now(db).await?,
        query: summary_query(scope.project, slices, text, limit),
    };
    let position = cursor.open(token)?;
    let search_sql = include_str!("sql/summary_tickets_search.sql")
        .replace("/*OWNER_VISIBLE_MESSAGE*/", OWNER_VISIBLE_MESSAGE_SQL);
    let search: TicketSearchRow = sqlx::query_as(sqlx::AssertSqlSafe(search_sql))
        .bind(&slices.ticket_projects)
        .bind(&slices.detail_projects)
        .bind(text)
        .bind(like_pattern(text))
        .bind(SUMMARY_LOCALE)
        .bind(position.0)
        .bind(limit as i64)
        .fetch_one(&mut *db)
        .await?;
    if !search.search_fits {
        return Err(Error::ResultTooLarge);
    }
    let (next_cursor, previous_cursor) = cursor.links(
        position,
        limit as i64,
        search.window.0.len(),
        search.matched,
        &search.basis,
    )?;
    let tasks = hydrate(db, search.window.0, scope.audience, slices).await?;
    Ok(TicketSliceResult {
        matched_count: search.matched.to_string(),
        tasks,
        has_more: next_cursor.is_some(),
        next_cursor,
        previous_cursor,
    })
}

/// Hydrate the ordered window in one batch through the Tickets projection.
/// Preserve both parts of the key, as local ticket IDs can repeat.
async fn hydrate(
    db: &mut PgConnection,
    window: Vec<(String, String)>,
    audience: SelectionAudience,
    slices: &ResolvedSlices,
) -> Result<Vec<TicketSummary>, Error> {
    let keys: Vec<_> = window
        .iter()
        .map(|(p, id)| (p.as_str(), id.as_str()))
        .collect();
    let requests: Vec<_> = slices.request_projects.iter().map(String::as_str).collect();
    let rights = ReaderRights {
        is_owner: audience == SelectionAudience::Owner,
        needs_you_projects: &requests,
        can_read_agents: false,
        can_read_needs_you: !requests.is_empty(),
    };
    let mut rows = summary_many(db, &keys, rights).await?;
    window
        .into_iter()
        .map(|key| {
            let row = rows.remove(&key).ok_or(Error::Conflict)?;
            serde_json::from_value(row).map_err(|_| Error::Conflict)
        })
        .collect()
}
