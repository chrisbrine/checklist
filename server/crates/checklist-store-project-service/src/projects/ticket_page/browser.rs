use super::*;
use crate::browser_protocol::ReadQuery;

pub struct BrowserUnits {
    pub scoped: i64,
    pub matched: i64,
    pub units: Vec<Unit>,
    pub categories: Value,
}

#[derive(sqlx::FromRow)]
struct BrowserWindow {
    #[sqlx(flatten)]
    window: Window,
    categories: Value,
}

pub fn owner_visible_message() -> &'static str {
    include_str!("../../../../checklist-store-core/src/owner_visible_message.sql")
}

pub async fn browser_ticket_units(
    db: &mut PgConnection,
    ids: &[&str],
    read: &ReadQuery,
    offset: i64,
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
    let query = query::input(db, &input)
        .await
        .map_err(|fault| match fault {
            Fault::Store(error) => error,
            Fault::Rule(_, _) => Error::InvalidInput,
        })?;
    let pattern = query::pattern(input.query());
    let sql = browser_window_sql();
    let BrowserWindow { window, categories }: BrowserWindow =
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(ids)
            .bind(query)
            .bind(pattern)
            .bind(input.locale())
            .bind(true)
            .bind(true)
            .bind(offset)
            .bind(input.limit() + 1)
            .fetch_one(db)
            .await?;
    if !window.search_fits {
        return Err(Error::ResultTooLarge);
    }
    let units = serde_json::from_value(window.window).map_err(|_| Error::Conflict)?;
    Ok(BrowserUnits {
        scoped: window.scoped,
        matched: window.matched,
        units,
        categories,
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
            "AS search_fits,COALESCE((SELECT jsonb_agg(
            jsonb_build_object('category',category,'count',count::text) ORDER BY category)
            FROM (SELECT COALESCE(display_category,'unknown') category,count(*) count FROM styled
                  GROUP BY display_category) groups),'[]'::jsonb) AS categories",
        )
}

fn default_view() -> View {
    View {
        surface: "tickets".into(),
        status_filter: "all".into(),
        tag_filter: "all".into(),
        group_by: "status".into(),
        order_by: "manual".into(),
        tag_ids: None,
        tag_mode: None,
        planned_assignee: None,
        actual_assignee: None,
        epic_id: None,
        triage_id: None,
    }
}
