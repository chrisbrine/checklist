use crate::{
    MediaReply, MediaScope, clip_chars, draft_readiness, extract_fields, extract_layout,
    extract_slots,
    fence::{PreparedRead, open_offset},
    header_result::{load_result, load_unsent},
    json_bytes,
    rounds::RoundRow,
    truncate_chars,
};
use checklist_domain::protocol::dto::{MediaDirection, MediaResult, MediaRoundDetail};
use checklist_store_activity::Cursor;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

const DIRECTIONS_DOMAIN: &str = "browser-media-directions-v1";
const TICKETS_DOMAIN: &str = "browser-media-tickets-v1";

#[derive(sqlx::FromRow)]
pub(crate) struct HeaderCoreRow {
    #[sqlx(flatten)]
    round: RoundRow,
    pub(crate) round_task_id: Option<String>,
    pub(crate) round_body: Value,
    def_body: Value,
    ctx_body: Value,
}

impl HeaderCoreRow {
    pub(crate) fn visible_round_task_id(&self) -> Option<&str> {
        self.round.visible_task_id()
    }
}

#[derive(sqlx::FromRow)]
struct DirectionRow {
    pos: i64,
    total_visible: i64,
    id: Option<String>,
    created_at: Option<String>,
    body: Option<Value>,
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    prep: &PreparedRead<'_>,
) -> Result<MediaReply, Error> {
    let dir_cur = prep.list_cursor(scope, DIRECTIONS_DOMAIN)?;
    let tkt_cur = prep.list_cursor(scope, TICKETS_DOMAIN)?;
    let dir_off = open_offset(&dir_cur, scope.query.get("directions"))?;
    let tkt_off = open_offset(&tkt_cur, scope.query.get("tickets"))?;
    let core = load_core(db, scope, round_id).await?;
    let (final_detail, carries_cursor) = build_header(
        db,
        scope,
        round_id,
        &core,
        (&dir_cur, dir_off, &tkt_cur, tkt_off),
    )
    .await?;
    let has_cursor = carries_cursor
        || final_detail.result.more_tickets.is_some()
        || scope.query.has("directions")
        || scope.query.has("tickets");
    let etag = if has_cursor {
        &prep.bucketed
    } else {
        &prep.plain
    };
    MediaReply::json(
        scope,
        json!({"schema_version": 1, "item": final_detail}),
        Some(etag.clone()),
    )
}

async fn load_core(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
) -> Result<HeaderCoreRow, Error> {
    sqlx::query_as(concat!(
        include_str!("sql/header_core.sql"),
        include_str!("sql/manifest_members_header.sql"),
        include_str!("sql/header_core_tail.sql"),
    ))
    .bind(scope.project)
    .bind(round_id)
    .bind(scope.can_read_tickets)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)
}

async fn build_header(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    core: &HeaderCoreRow,
    (dir_cur, dir_off, tkt_cur, tkt_off): (&Cursor<'_>, usize, &Cursor<'_>, usize),
) -> Result<(MediaRoundDetail, bool), Error> {
    let pairs = core.round.draft_items_to_check();
    let ready = draft_readiness::evaluate_batch(db, scope.project, &pairs).await?;
    let waiting = core.round.resolve_waiting_from(&ready);
    let source_ids = extract_source_ids(&core.ctx_body);
    if dir_off > 0 && dir_off >= source_ids.len() {
        return Err(Error::CursorReset);
    }
    let (dir_total, dir_entries, dir_has_more) =
        load_directions(db, scope.project, &source_ids, dir_off).await?;
    let unsent = load_unsent(db, scope, round_id, core).await?;
    let result = load_result(db, scope, core, tkt_cur, tkt_off, unsent).await?;
    let detail = assemble_detail(core, waiting, dir_total, result);
    fit_header_directions(detail, dir_entries, dir_has_more, dir_cur)
}

fn extract_source_ids(ctx_body: &Value) -> Vec<String> {
    let mut seen = BTreeSet::new();
    ctx_body["source_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| seen.insert((*id).to_owned()))
        .map(str::to_owned)
        .collect()
}

async fn load_directions(
    db: &mut PgConnection,
    project: &str,
    source_ids: &[String],
    offset: usize,
) -> Result<(i64, Vec<(i64, MediaDirection)>, bool), Error> {
    if source_ids.is_empty() {
        return Ok((0, Vec::new(), false));
    }
    let rows: Vec<DirectionRow> = sqlx::query_as(include_str!("sql/header_directions.sql"))
        .bind(project)
        .bind(source_ids)
        .bind(offset as i64)
        .fetch_all(&mut *db)
        .await?;
    let total = rows.first().map_or(0, |r| r.total_visible);
    let valid: Vec<_> = rows.into_iter().filter(|r| r.id.is_some()).collect();
    if offset > 0 && valid.is_empty() {
        return Err(Error::CursorReset);
    }
    let has_more = valid.len() > 50;
    let items = valid
        .into_iter()
        .take(50)
        .filter_map(|row| Some((row.pos, project_direction(row)?)))
        .collect();
    Ok((total, items, has_more))
}

fn project_direction(row: DirectionRow) -> Option<MediaDirection> {
    let id = row.id?;
    let body = row.body?;
    let (kind, raw_text) = if body["kind"] == "project_approval" {
        (
            "project".to_owned(),
            render_approved_context(&body["approved_context"]),
        )
    } else {
        let kind = match body["instruction_kind"].as_str() {
            Some("rubric") => "rubric",
            _ => "direction",
        };
        (
            kind.to_owned(),
            body["body"].as_str().unwrap_or_default().to_owned(),
        )
    };
    let (text, truncated) = truncate_chars(&raw_text, 16_000);
    let created_at = body["created_at"]
        .as_str()
        .map(str::to_owned)
        .or(row.created_at)
        .unwrap_or_default();
    Some(MediaDirection {
        id,
        kind,
        text,
        truncated,
        created_at,
    })
}

fn render_approved_context(ctx: &Value) -> String {
    let mut sections = Vec::new();
    if let Some(brief) = ctx["brief"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(brief.to_owned());
    }
    for pin in ctx["pinned_decisions"].as_array().into_iter().flatten() {
        let title = pin["title"].as_str().map(str::trim).unwrap_or_default();
        let body = pin["body"].as_str().map(str::trim).unwrap_or_default();
        match (title.is_empty(), body.is_empty()) {
            (false, false) => sections.push(format!("{title}\n{body}")),
            (false, true) => sections.push(title.to_owned()),
            (true, false) => sections.push(body.to_owned()),
            (true, true) => {}
        }
    }
    sections.join("\n\n")
}

fn assemble_detail(
    core: &HeaderCoreRow,
    waiting: i64,
    direction_count: i64,
    result: MediaResult,
) -> MediaRoundDetail {
    let schema = &core.def_body["schema"];
    let slots = extract_slots(schema);
    let summary = core.round.to_media_round(waiting);
    let cancel_reason = matches!(core.round.state(), "canceled" | "archived")
        .then(|| {
            core.round_body["cancellation_reason"]
                .as_str()
                .map(|r| clip_chars(r, 16_000))
        })
        .flatten();
    let context_changed = core.round_body["attention_ids"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    MediaRoundDetail {
        summary,
        layout: extract_layout(schema, &slots),
        fields: extract_fields(schema),
        slots,
        rubric: clip_chars(core.def_body["rubric"].as_str().unwrap_or_default(), 16_000),
        direction_count: direction_count.to_string(),
        directions: Vec::new(),
        more_directions: None,
        context_changed,
        cancel_reason,
        predecessor_round_id: core.round_body["predecessor_round_id"]
            .as_str()
            .map(str::to_owned),
        result,
    }
}

fn fit_header_directions(
    mut detail: MediaRoundDetail,
    entries: Vec<(i64, MediaDirection)>,
    has_more_after_page: bool,
    cursor: &Cursor<'_>,
) -> Result<(MediaRoundDetail, bool), Error> {
    let cap = checklist_domain::protocol::PAGE_BYTES;
    let total_in_page = entries.len();
    let (positions, dirs): (Vec<i64>, Vec<MediaDirection>) = entries.into_iter().unzip();
    detail.directions = dirs;
    loop {
        let count = detail.directions.len();
        let has_more = has_more_after_page || count < total_in_page;
        detail.more_directions = (has_more && count > 0)
            .then(|| cursor.seal_stable(positions[count - 1]))
            .transpose()?;
        let wrapped = json!({"data": {"schema_version": 1, "item": &detail}});
        if json_bytes(&wrapped)? <= cap {
            let more = detail.more_directions.is_some();
            return Ok((detail, more));
        }
        if count <= 1 {
            return Err(Error::ResultTooLarge);
        }
        detail.directions.pop();
    }
}
