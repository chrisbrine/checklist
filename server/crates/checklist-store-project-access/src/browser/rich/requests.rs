use super::{
    pages::{Rows, Window},
    *,
};

use checklist_store_request_browser::{Access, Section};
mod history;
mod readiness;
mod review;

pub(super) use history::history;

fn access<'a>(scope: &'a Scope<'_>) -> Access<'a> {
    let ids = |right| {
        scope
            .ids
            .iter()
            .copied()
            .filter(|id| scope.reader.require(id, right).is_ok())
            .collect()
    };
    Access {
        owner: scope.reader.is_owner(),
        tickets: ids(BrowserCapability::TicketsRead),
        agents: ids(BrowserCapability::AgentsRead),
        files: ids(BrowserCapability::TicketDetailRead),
    }
}

fn section(value: Section) -> Rows {
    Rows {
        rows: value.rows,
        metadata: value.meta,
        keys: None,
    }
}

pub(super) async fn parts(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Rows, Error> {
    let access = access(scope);
    let request = access.request(scope.project()?, scope.object()?);
    let part = request
        .page(db, scope.kind, scope.query, window.offset, window.limit)
        .await?;
    Ok(section(part))
}

pub(super) async fn detail(db: &mut PgConnection, scope: &Scope<'_>) -> Result<Value, Error> {
    let access = access(scope);
    access
        .request(scope.project()?, scope.object()?)
        .detail(db, scope.query.has("more"))
        .await
}

pub(super) async fn page(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Rows, Error> {
    if scope.query.get("owner_inbox_kind") != Some("media") {
        let part = access(scope)
            .list(db, &scope.ids, scope.query, window.offset, window.fetch())
            .await?;
        return Ok(section(part));
    }
    let workspace =
        include_str!("../../../../checklist-store-owner-service/src/owner_inbox/workspace.sql")
            .replace("$2", "'media'");
    let text = scope.query.get("text").unwrap_or_default();
    let ready = readiness::retained(db, scope, text).await?;
    let source = MEDIA_ROWS;
    let originals = include_str!("requests/originals.sql");
    let statement = format!(
        "{workspace}, visible(row,created_at,search) AS ({source}), filtered AS (
           SELECT * FROM visible WHERE $2='' OR strpos(casefold(search COLLATE \"pg_unicode_fast\"),
             casefold($2 COLLATE \"pg_unicode_fast\"))>0
         ), selected AS (SELECT * FROM filtered WHERE $3='all' OR row->>'status'=$3
           ORDER BY created_at DESC,row->>'project_id',row->>'kind',row->>'id' LIMIT $4 OFFSET $5)
         SELECT count(*) FILTER (WHERE row->>'status'='open'),
           count(*) FILTER (WHERE row->>'status'='snoozed'),count(*) FILTER (WHERE row->>'status'='answered'),
           count(DISTINCT (row->>'project_id',row->>'round_id')) FILTER (WHERE row->>'status'='open'),
           COALESCE((SELECT jsonb_agg(({originals}) ORDER BY created_at DESC,row->>'project_id',row->>'kind',row->>'id')
             FROM selected),'[]'::jsonb) FROM filtered");
    type Counted = (i64, i64, i64, i64, sqlx::types::Json<Vec<Value>>);
    let (open, snoozed, answered, rounds, selected): Counted =
        sqlx::query_as(sqlx::AssertSqlSafe(statement))
            .bind(&scope.ids)
            .bind(text)
            .bind(scope.query.get("owner_inbox_status").unwrap_or("open"))
            .bind(window.fetch())
            .bind(window.offset)
            .bind(&scope.media_ids)
            .bind(ready)
            .fetch_one(&mut *db)
            .await?;
    let mut selected = selected.0;
    let mut metadata = json!({"open_count":open.to_string(),"snoozed_count":snoozed.to_string(),
        "answered_count":answered.to_string()});
    {
        review::add(db, scope, &mut selected).await?;
        metadata["review_count"] = json!(rounds.to_string());
        metadata["review_type_count"] = json!(review::types(db, scope).await?.to_string());
    }
    let rows = selected
        .into_iter()
        .map(|row| typed!(RequestSummary, row))
        .collect::<Result<_, _>>()?;
    Ok(Rows {
        rows,
        metadata,
        keys: None,
    })
}

const MEDIA_ROWS: &str =
    "SELECT v.row || jsonb_build_object('revision',v.revisions->>2,
       'form_revision',v.revisions->>3,'blocking',false,'created_at',COALESCE(item.authored_at,'epoch'::timestamptz)),
       COALESCE(item.authored_at,'epoch'::timestamptz),v.row->>'title'
     FROM (
        SELECT id,project,row,revisions FROM drafts WHERE NOT check_draft OR (project,id) IN (
           SELECT entry->>0,entry->>1 FROM jsonb_array_elements($7::jsonb) AS entry)
        UNION ALL SELECT id,project,row,revisions FROM published
     ) v JOIN checklist.media_records item ON item.project_id=v.project AND item.id=v.id";

pub(super) fn event_families(kind: ReadKind) -> &'static [&'static str] {
    use ReadKind::*;
    match kind {
        NeedsYou => &[
            "task",
            "ticket",
            "request",
            "human_request",
            "media_item",
            "media_round",
            "media_review_type",
            "media_intake",
            "media_review_context",
            "attachment",
            "object",
            "project",
            "import_receipt",
        ],
        RequestAnswers => &[
            "request",
            "human_request",
            "message",
            "delivery",
            "attachment",
            "object",
            "task",
            "ticket",
            "import_receipt",
        ],
        RequestFiles => &[
            "request",
            "human_request",
            "attachment",
            "object",
            "manifest",
            "review",
            "review_request",
            "finding",
            "task",
            "ticket",
            "import_receipt",
        ],
        RequestRecipients => &[
            "request",
            "human_request",
            "message",
            "delivery",
            "task",
            "ticket",
            "import_receipt",
        ],
        _ => &[],
    }
}
