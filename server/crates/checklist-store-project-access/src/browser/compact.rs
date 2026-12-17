use super::{BrowserBody, BrowserResponse, CursorKey, browser_protocol, not_modified_response, rich};
use checklist_domain::identity::BrowserCapability;
use checklist_store_core::Error;
use checklist_store_identity_access::browser::BrowserRead;
use checklist_store_identity_service::activity::Cursor;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) struct CompactReadOptions<'a> {
    pub(super) session: &'a str,
    pub(super) key: &'a CursorKey,
    pub(super) project: &'a str,
    pub(super) query: &'a browser_protocol::ReadQuery,
    pub(super) validator: Option<&'a str>,
}

async fn ticket_content(
    db: &mut PgConnection,
    reader: &BrowserRead,
    project: &str,
) -> Result<(i64, i64, i64, i64, i64), Error> {
    reader.require(project, BrowserCapability::TicketsRead)?;
    Ok(sqlx::query_as(include_str!("ticket_head.sql"))
        .bind(project)
        .fetch_one(db)
        .await?)
}

struct CompactCursor {
    backward: bool,
    order: i64,
}

impl CompactCursor {
    fn encode(backward: bool, order: i64) -> [u8; 9] {
        let mut bytes = [0u8; 9];
        bytes[0] = u8::from(backward);
        bytes[1..].copy_from_slice(&order.to_be_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let [dir, rest @ ..] = bytes else {
            return Err(Error::CursorReset);
        };
        let backward = match dir {
            0 => false,
            1 => true,
            _ => return Err(Error::CursorReset),
        };
        let order = i64::from_be_bytes(rest.try_into().map_err(|_| Error::CursorReset)?);
        Ok(Self { backward, order })
    }
}

async fn tickets(
    db: &mut PgConnection,
    reader: &BrowserRead,
    project: &str,
    after: Option<&CompactCursor>,
    limit: i64,
) -> Result<Vec<(i64, Value)>, Error> {
    reader.require(project, BrowserCapability::TicketsRead)?;
    let (clause, dir, bound) = match after {
        None => ("", "", 0_i64),
        Some(cursor) if !cursor.backward => ("AND t.storage_order>$2", "", cursor.order),
        Some(cursor) => ("AND t.storage_order<$2", "DESC", cursor.order),
    };
    let sql = format!(
        "SELECT t.storage_order,jsonb_build_object('id',t.id,'project_id',t.project_id,
                 'key',left(t.key,128),'title',left(t.title,512),'status_name',left(s.name,128))
         FROM checklist.tickets t
         LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND NOT t.archived AND NOT t.trashed AND NOT t.purged {clause}
         ORDER BY t.storage_order {dir} LIMIT $3"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(project)
        .bind(bound)
        .bind(limit)
        .fetch_all(db)
        .await?)
}

fn seal_compact(cursor: &Cursor<'_>, backward: bool, order: i64) -> Result<String, Error> {
    let bytes = CompactCursor::encode(backward, order);
    cursor.seal_stable_payload(&bytes)
}

struct CompactPage {
    tasks: Vec<Value>,
    more: bool,
    next: Option<String>,
    previous: Option<String>,
}

fn compact_window(
    mut rows: Vec<(i64, Value)>,
    limit: usize,
    page_cursor: Option<&CompactCursor>,
    cursor: &Cursor<'_>,
) -> Result<CompactPage, Error> {
    let backward = page_cursor.is_some_and(|c| c.backward);
    let extra = rows.len() > limit;
    rows.truncate(limit);
    if backward {
        rows.reverse();
    }
    let more = if backward { !rows.is_empty() } else { extra };
    let has_prev = if backward {
        extra && !rows.is_empty()
    } else {
        page_cursor.is_some() && !rows.is_empty()
    };
    let next = more
        .then(|| {
            rows.last()
                .map(|(order, _)| seal_compact(cursor, false, *order))
        })
        .flatten()
        .transpose()?;
    let previous = has_prev
        .then(|| {
            rows.first()
                .map(|(order, _)| seal_compact(cursor, true, *order))
        })
        .flatten()
        .transpose()?;
    let tasks = rows.into_iter().map(|(_, row)| row).collect();
    Ok(CompactPage {
        tasks,
        more,
        next,
        previous,
    })
}

fn compact_tags(
    scoped: &Value,
    key_selector: &Value,
    state: &Value,
    bucket: i64,
    key: &CursorKey,
) -> Result<(String, String), Error> {
    let key_fp = key.fingerprint()?;
    Ok((
        rich::validator_tag(scoped, key_selector, state, None)?,
        rich::validator_tag(scoped, key_selector, state, Some((bucket, &key_fp)))?,
    ))
}

fn compact_page_response(
    rows: Vec<(i64, Value)>,
    limit: usize,
    page_cursor: Option<&CompactCursor>,
    cursor: &Cursor<'_>,
    (tag_plain, tag_bucketed): (String, String),
) -> Result<BrowserResponse, Error> {
    let CompactPage {
        tasks,
        more,
        next,
        previous,
    } = compact_window(rows, limit, page_cursor, cursor)?;
    let etag = if more || previous.is_some() {
        tag_bucketed
    } else {
        tag_plain
    };
    let body = json!({"data":{"tasks":tasks,"has_more":more,"next_cursor":next,"previous_cursor":previous}});
    Ok(BrowserResponse {
        body: BrowserBody::Json(body),
        etag: Some(etag),
        not_modified: false,
    })
}

pub(super) async fn read(
    tx: &mut PgConnection,
    reader: &BrowserRead,
    binding: Value,
    options: CompactReadOptions<'_>,
) -> Result<BrowserResponse, Error> {
    let (fence, validator_seq, event_count, window, now) =
        ticket_content(tx, reader, options.project).await?;
    let limit = options.query.limit(50) as i64;
    let sel = json!([options.project, limit, fence, window]);
    let cursor = Cursor::new(options.key, now, "browser-tickets-v1", &binding, &sel)?;
    let page_cursor = options
        .query
        .get("cursor")
        .map(|v| CompactCursor::decode(&cursor.open_payload(v)?))
        .transpose()?;
    let (tag_plain, tag_bucketed) = compact_tags(
        &json!([binding, options.session]),
        &json!(["compact_tickets", &sel, options.query]),
        &json!([validator_seq, event_count, window]),
        now.div_euclid(3600),
        options.key,
    )?;
    if let Some(matched) = rich::match_paged_tag(
        options.validator,
        page_cursor.is_none(),
        &tag_plain,
        &tag_bucketed,
    ) {
        return Ok(not_modified_response(matched.to_owned()));
    }
    let rows = tickets(tx, reader, options.project, page_cursor.as_ref(), limit + 1).await?;
    compact_page_response(
        rows,
        limit as usize,
        page_cursor.as_ref(),
        &cursor,
        (tag_plain, tag_bucketed),
    )
}
