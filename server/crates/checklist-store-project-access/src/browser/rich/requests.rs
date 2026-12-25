use super::{
    pages::{Rows, Window},
    *,
};

mod forms;
mod history;
mod readiness;
mod review;

pub(super) use history::history;

const REQUEST_ROW: &str =
    "jsonb_build_object('id',r.id,'project_id',r.project_id,'task_id',r.task_id,
      'revision',r.revision::text,'form_revision',r.form_revision::text,'blocking',r.blocking,
      'title',COALESCE(NULLIF(r.form->>'title',''),NULLIF(t.title,''),'Human Request'),
      'status',CASE WHEN r.state IN ('answered','resolved') THEN 'answered'
           WHEN r.owner_snoozed THEN 'snoozed' ELSE 'open' END,'created_at',r.created_at,
      'kind','request','target_id',NULL,'round_id',NULL)";

const VISIBLE_REQUEST: &str =
    "FROM checklist.human_requests r LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(r.project_id,r.task_id)
      AND NOT t.purged AND NOT t.trashed
     WHERE (r.task_id IS NULL OR t.id IS NOT NULL)
       AND r.state IN ('open','pending','answered','resolved')
       AND COALESCE(r.details->>'kind',r.form->>'kind','') NOT IN ('backup','recovery','owner_admission','configuration')";

/// Needs You lists requests; pending media decisions are the separate `owner_inbox_kind=media` list.
fn source(media: bool) -> String {
    if media {
        return MEDIA_ROWS.to_owned();
    }
    format!(
        "SELECT {REQUEST_ROW},r.created_at,
             concat_ws(' ',r.form->>'title',r.form->>'explanation',t.title,t.key,r.requester_label)
             {VISIBLE_REQUEST} AND r.project_id=ANY($1::text[])"
    )
}

pub(super) async fn page(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Rows, Error> {
    let workspace =
        include_str!("../../../../checklist-store-owner-service/src/owner_inbox/workspace.sql")
            .replace("$2", "'media'");
    let text = scope.query.get("text").unwrap_or_default();
    let media = scope.query.get("owner_inbox_kind") == Some("media");
    let ready = if media {
        readiness::retained(db, scope, text).await?
    } else {
        json!([])
    };
    let source = source(media);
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
    if media {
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

pub(super) async fn detail(db: &mut PgConnection, scope: &Scope<'_>) -> Result<Value, Error> {
    let p = scope.project()?;
    let r = scope.object()?;
    let query = format!(
        "SELECT {REQUEST_ROW},r.form,CASE WHEN r.target_digest IS NOT NULL
           AND (EXISTS (SELECT FROM checklist.attachments a WHERE a.project_id=r.project_id
                 AND a.id=r.target_attachment_id AND a.task_id IS NOT DISTINCT FROM r.task_id
                 AND a.sha256=r.target_digest AND NOT a.unlinked)
             OR EXISTS (SELECT FROM checklist.manifests m WHERE m.project_id=r.project_id
                 AND m.id=r.target_manifest_id AND m.task_id=r.task_id AND m.digest=r.target_digest))
           THEN jsonb_build_object('manifest_id',r.target_manifest_id,'attachment_id',r.target_attachment_id,
             'sha256',encode(r.target_digest,'hex')) END
         {VISIBLE_REQUEST} AND r.project_id=$1 AND r.id=$2");
    let (summary, form, target): (Value, Value, Option<Value>) =
        sqlx::query_as(sqlx::AssertSqlSafe(query))
            .bind(p)
            .bind(r)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)?;
    let fields = forms::fields(&form);
    let answers = forms::answers(db, p, r).await?;
    detail!(
        RequestDetail,
        json!({"summary":summary,"description":form["explanation"].as_str().unwrap_or_default(),
        "fields":fields,"answers":answers,"target":target})
    )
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
