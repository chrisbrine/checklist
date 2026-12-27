use crate::facets::typed_row;
use checklist_domain::protocol::{
    ReadQuery, View,
    dto::{
        DetailProviderDto, SourceFacet, enrich_source_facet, enrich_ticket_source,
        registered_provider_meta,
    },
    like_pattern, view_query_input,
};
use checklist_store_core::Error;
use checklist_store_project_service::projects::ticket_page::{
    BrowserUnits, KeyedUnit, TicketCursor, owner_visible_message,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

pub struct SourceWindowRequest<'a> {
    pub ids: &'a [&'a str],
    pub query_input: Value,
    pub text: &'a str,
    pub locale: &'a str,
    pub owner_view: bool,
    pub include_triages: bool,
    pub cursor: Option<&'a TicketCursor>,
    pub limit: i64,
}

pub struct SourceWindowOutput {
    pub scoped: i64,
    pub matched: i64,
    pub window: Value,
    pub categories: Value,
    pub matched_counts: HashMap<(String, String), Value>,
}

const SHARED_SOURCES_SQL: &str =
    include_str!("../../../checklist-store-tickets/src/projection/sources.sql");
const SHARED_SOURCES_FACET_SQL: &str =
    include_str!("../../../checklist-store-tickets/src/projection/sources_facet.sql");
const TICKET_WINDOW_SQL: &str =
    include_str!("../../../checklist-store-project-service/src/projects/ticket_window.sql");
const SOURCE_FILTER_CTES_SQL: &str = include_str!("source_filter_ctes.sql");
const FACETS_ANCHOR: &str =
    "), facets AS (\n    SELECT f.* FROM surface f\n    WHERE CASE WHEN NOT $5::boolean THEN";
const FACETS_FILTERED: &str = "), facets AS (
    SELECT f.* FROM surface f
    LEFT JOIN linked_any la ON la.project_id = f.project_id AND la.task_id = f.id
    LEFT JOIN source_matched sm ON sm.project_id = f.project_id AND sm.task_id = f.id
    WHERE CASE WHEN (($2::jsonb)->>'source_provider') = 'none'
               THEN ((($2::jsonb)->>'external_state') IS NULL OR (($2::jsonb)->>'external_state') = 'all') AND la.task_id IS NULL
               ELSE sm.task_id IS NOT NULL END
      AND CASE WHEN NOT $5::boolean THEN";
const CATEGORIES_TAIL: &str = "AS search_fits,COALESCE((SELECT jsonb_agg(
    jsonb_build_object('category',category,'count',count::text) ORDER BY category)
    FROM (SELECT COALESCE(display_category,'unknown') category,count(*) count FROM styled
          GROUP BY display_category) groups),'[]'::jsonb) AS categories,
    COALESCE((SELECT jsonb_agg(jsonb_build_object('project_id', project_id, 'triage_id', triage_id, 'counts', counts))
    FROM (SELECT project_id, triage_id, jsonb_agg(jsonb_build_object(
      'category', cat, 'name', name, 'count', cnt::text) ORDER BY
      CASE lower(cat) WHEN 'active' THEN 0 WHEN 'in_progress' THEN 0 WHEN 'working' THEN 0
        WHEN 'review' THEN 1 WHEN 'in_review' THEN 1 WHEN 'ready' THEN 2 WHEN 'queued' THEN 3
        WHEN 'blocked' THEN 4 WHEN 'parked' THEN 5 WHEN 'draft' THEN 6
        WHEN 'done' THEN 7 WHEN 'completed' THEN 7 WHEN 'canceled' THEN 8 WHEN 'cancelled' THEN 8 ELSE 99 END, name) AS counts
      FROM (SELECT project_id, triage_id, COALESCE(category, 'unknown') AS cat, COALESCE(status_name, '') AS name, count(*) AS cnt
            FROM matching WHERE triage_id IS NOT NULL AND $6::boolean
            GROUP BY project_id, triage_id, COALESCE(category, 'unknown'), COALESCE(status_name, '')) mc
      GROUP BY project_id, triage_id) grouped), '[]'::jsonb) AS matched_counts";

fn source_window_sql(owner_view: bool) -> &'static str {
    static WORKER: OnceLock<String> = OnceLock::new();
    static OWNER: OnceLock<String> = OnceLock::new();
    let msg = if owner_view {
        owner_visible_message()
    } else {
        "(m.conversation_id IS NULL OR c.owner_participant)"
    };
    let cell = if owner_view { &OWNER } else { &WORKER };
    cell.get_or_init(|| {
        TICKET_WINDOW_SQL
            .replace("), surface AS MATERIALIZED (", SOURCE_FILTER_CTES_SQL)
            .replace(FACETS_ANCHOR, FACETS_FILTERED)
            .replace(
                "u.id::text, u.group_id::text,",
                "u.id::text, u.key AS raw_key, u.group_id::text,",
            )
            .replace(
                "'group_matched', COALESCE(g.matched, 0),",
                "'group_matched', COALESCE(g.matched, 0), 'raw_key', ch.raw_key,",
            )
            .replace("AS search_fits", CATEGORIES_TAIL)
            .replace("(m.conversation_id IS NULL OR c.owner_participant)", msg)
    })
}

pub async fn load_sources_many(
    db: &mut PgConnection,
    keys: &[(&str, &str)],
) -> Result<HashMap<(String, String), Value>, Error> {
    let providers = registered_provider_meta();
    crate::facets::keyed_batch(db, keys, SHARED_SOURCES_SQL.to_owned(), |mut s| {
        enrich_ticket_source(&mut s, &providers);
        Ok(s)
    })
    .await
}

pub async fn load_sources_facet(
    db: &mut PgConnection,
    ids: &[&str],
) -> Result<Vec<Value>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let providers = registered_provider_meta();
    let rows: Vec<Value> = sqlx::query_scalar(SHARED_SOURCES_FACET_SQL)
        .bind(ids)
        .fetch_all(db)
        .await?;
    rows.into_iter()
        .map(|mut row| {
            enrich_source_facet(&mut row, &providers);
            typed_row::<SourceFacet>(row)
        })
        .collect()
}

pub(super) async fn attach_detail_integrations(
    db: &mut PgConnection,
    p: &str,
    t: &str,
    closed: bool,
    detail: &mut Value,
) -> Result<(), Error> {
    let mut cards = checklist_integration_writeback::review_context_external_cards(db, p, t)
        .await
        .map_err(|_| Error::Conflict)?;
    if cards.is_empty() {
        return Ok(());
    }
    if closed {
        cards.iter_mut().for_each(|c| c.item.planned = None);
    }
    cards.truncate(50);
    let mut seen = BTreeSet::new();
    let meta_map = registered_provider_meta();
    let providers: Vec<_> = cards
        .iter()
        .filter(|c| seen.insert(c.item.provider_id.as_str()))
        .map(|c| {
            if let Some(meta) = meta_map.get(&c.item.provider_id) {
                DetailProviderDto::from_projection_meta(meta)
            } else {
                let cat = serde_json::to_value(c.item.category)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned));
                DetailProviderDto::from_card_fallback(
                    &c.item.provider_id,
                    &c.item.provider_name,
                    cat.as_deref().unwrap_or("issue_tracker"),
                    &c.host,
                )
            }
        })
        .collect();
    detail["external_refs"] = json!(cards);
    detail["providers"] = json!(providers);
    Ok(())
}

pub(super) fn has_source_filter(query: &ReadQuery) -> bool {
    query.ticket_filter().is_some_and(|f| {
        f.view.source_provider.as_deref().is_some_and(|v| v != "all")
            || f.view.external_state.as_deref().is_some_and(|v| v != "all")
    })
}

pub(super) async fn source_browser_units(
    db: &mut PgConnection,
    ids: &[&str],
    query: &ReadQuery,
    cursor: Option<&TicketCursor>,
) -> Result<BrowserUnits, Error> {
    let view = query
        .ticket_filter()
        .map(|f| f.view)
        .unwrap_or_else(View::default_tickets);
    let text = query.get("text").unwrap_or_default().trim();
    let include_triages = matches!(view.surface.as_str(), "tickets" | "archived");
    let req = SourceWindowRequest {
        ids,
        query_input: view_query_input(&view, text),
        text,
        locale: "en-US",
        owner_view: true,
        include_triages,
        cursor,
        limit: query.limit(25) as i64 + 1,
    };
    let out = run_source_window(db, req).await?;
    let units: Vec<KeyedUnit> = serde_json::from_value(out.window).map_err(|_| Error::Conflict)?;
    Ok(BrowserUnits {
        scoped: out.scoped,
        matched: out.matched,
        units,
        categories: out.categories,
        matched_counts: out.matched_counts,
    })
}

pub async fn run_source_window(
    db: &mut PgConnection,
    req: SourceWindowRequest<'_>,
) -> Result<SourceWindowOutput, Error> {
    let cursor_val = req
        .cursor
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| Error::Conflict)?;
    let backward = cursor_val
        .as_ref()
        .is_some_and(|v| v["backward"] == true);
    let (scoped, matched, window, search_fits, categories, raw_matched): (
        i64,
        i64,
        Value,
        bool,
        Value,
        Value,
    ) = sqlx::query_as(sqlx::AssertSqlSafe(source_window_sql(req.owner_view)))
        .bind(req.ids)
        .bind(req.query_input)
        .bind(like_pattern(req.text))
        .bind(req.locale)
        .bind(req.owner_view)
        .bind(req.include_triages)
        .bind(cursor_val)
        .bind(backward)
        .bind(req.limit)
        .fetch_one(db)
        .await?;
    if !search_fits {
        return Err(Error::ResultTooLarge);
    }
    let matched_counts = parse_matched_counts(raw_matched);
    Ok(SourceWindowOutput {
        scoped,
        matched,
        window,
        categories,
        matched_counts,
    })
}

fn parse_matched_counts(raw: Value) -> HashMap<(String, String), Value> {
    let mut map = HashMap::new();
    for item in raw.as_array().into_iter().flatten() {
        if let (Some(p), Some(t)) = (item["project_id"].as_str(), item["triage_id"].as_str()) {
            map.insert((p.to_owned(), t.to_owned()), item["counts"].clone());
        }
    }
    map
}
