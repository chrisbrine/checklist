use super::*;
use crate::browser_protocol::ReadQuery;
use std::collections::HashMap;

pub struct BrowserUnits {
    pub scoped: i64,
    pub matched: i64,
    pub units: Vec<KeyedUnit>,
    pub categories: Value,
    pub matched_counts: HashMap<(String, String), Value>,
}

#[derive(sqlx::FromRow)]
struct BrowserWindow {
    #[sqlx(flatten)]
    window: Window,
    categories: Value,
    matched_counts: Value,
}

pub fn owner_visible_message() -> &'static str {
    include_str!("../../../../checklist-store-core/src/owner_visible_message.sql")
}

/// O(1) category totals for browser `?ids=` delta reads from `ticket_category_counters`.
pub async fn browser_ticket_counts(
    db: &mut PgConnection,
    ids: &[&str],
    read: &ReadQuery,
) -> Result<(i64, Value), Error> {
    let view = read
        .ticket_filter()
        .map(|filter| filter.view)
        .unwrap_or_else(default_view);
    counts::category_counts(db, ids, &view.surface).await
}

pub async fn browser_ticket_units(
    db: &mut PgConnection,
    ids: &[&str],
    read: &ReadQuery,
    cursor: Option<&TicketCursor>,
) -> Result<BrowserUnits, Error> {
    let view = read
        .ticket_filter()
        .map(|filter| filter.view)
        .unwrap_or_else(default_view);
    let input = Input {
        view: Some(view),
        text: read.get("text").unwrap_or_default().to_owned(),
        limit: Some(read.limit(25) as i64),
        ..Input::default()
    };
    if counts::uses_fast_board(&input) {
        let fast =
            fast::read_board(db, ids, input.surface(), true, cursor, input.limit() + 1).await?;
        return Ok(BrowserUnits {
            scoped: fast.scoped,
            matched: fast.matched,
            units: fast.units,
            categories: fast.categories,
            matched_counts: HashMap::new(),
        });
    }
    let query = query::input(db, &input)
        .await
        .map_err(|fault| match fault {
            Fault::Store(error) => error,
            Fault::Rule(_, _) => Error::InvalidInput,
        })?;
    let include_triages = matches!(input.surface(), "tickets" | "archived");
    let BrowserWindow {
        window,
        categories,
        matched_counts,
    }: BrowserWindow = sqlx::query_as(sqlx::AssertSqlSafe(browser_window_sql()))
        .bind(ids)
        .bind(query)
        .bind(query::pattern(input.query()))
        .bind(input.locale())
        .bind(true)
        .bind(include_triages)
        .bind(
            cursor
                .map(serde_json::to_value)
                .transpose()
                .map_err(|_| Error::Conflict)?,
        )
        .bind(cursor.is_some_and(|c| c.backward))
        .bind(input.limit() + 1)
        .fetch_one(db)
        .await?;
    window_to_browser_units(window, categories, matched_counts)
}

fn window_to_browser_units(
    window: Window,
    categories: Value,
    raw_matched_counts: Value,
) -> Result<BrowserUnits, Error> {
    if !window.search_fits {
        return Err(Error::ResultTooLarge);
    }
    let units = serde_json::from_value(window.window).map_err(|_| Error::Conflict)?;
    let mut matched_counts = HashMap::new();
    for item in raw_matched_counts.as_array().into_iter().flatten() {
        if let (Some(p), Some(t)) = (item["project_id"].as_str(), item["triage_id"].as_str()) {
            matched_counts.insert((p.to_owned(), t.to_owned()), item["counts"].clone());
        }
    }
    Ok(BrowserUnits {
        scoped: window.scoped,
        matched: window.matched,
        units,
        categories,
        matched_counts,
    })
}

fn browser_window_sql() -> String {
    include_str!("../ticket_window.sql")
        .replace(
            "(m.conversation_id IS NULL OR c.owner_participant)",
            owner_visible_message(),
        )
        .replace(
            "AS search_fits",
            include_str!("browser_window_tail.sql"),
        )
}

fn default_view() -> View {
    View::default_tickets()
}
