//! Validator-first deterministic strong ETags for browser projections (CL-694 Part 2 / CL-913).

use super::{projects::ICON_SQL, *};

/// Deterministic strong ETag computed solely from `(binding, selector, state, cursor_window)`.
/// Cursorless projections pass `cursor_window = None`; cursor-bearing projections bind both
/// the hourly bucket and a one-way `CursorKey` fingerprint.
pub(in crate::browser) fn validator_tag(
    binding: &Value,
    selector: &Value,
    state: &Value,
    cursor_window: Option<(i64, &Digest)>,
) -> Result<String, Error> {
    let hash = Digest::canonical(&(
        "checklist-browser-read-v2",
        binding,
        selector,
        cursor_window,
        state,
    ))?;
    Ok(format!("\"{hash}\""))
}

pub(in crate::browser) fn match_paged_tag<'a>(
    validator: Option<&str>,
    allow_plain: bool,
    plain: &'a str,
    bucketed: &'a str,
) -> Option<&'a str> {
    let given = validator?;
    if allow_plain && given == plain {
        return Some(plain);
    }
    (given == bucketed).then_some(bucketed)
}

pub(super) fn detail_tag(
    binding: &Value,
    selector: &Value,
    kind: &str,
    state: &Value,
) -> Result<String, Error> {
    validator_tag(binding, selector, &json!([kind, state]), None)
}

pub(super) async fn check_project(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    binding: &Value,
    validator: Option<&str>,
) -> Result<Option<String>, Error> {
    let Some(given) = validator else {
        return Ok(None);
    };
    let project = scope.project()?;
    let sql =
        format!("SELECT p.revision::text,({ICON_SQL}) FROM checklist.projects p WHERE p.id=$1");
    let (rev, icon): (String, Option<Value>) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(project)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?;
    let etag = detail_tag(binding, &scope.selector(), "project", &json!([rev, icon]))?;
    Ok((etag == given).then_some(etag))
}

pub(super) async fn ticket_state(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    include_requests: bool,
) -> Result<Value, Error> {
    let row: (String, String, i64, i64, String) = sqlx::query_as(
        "SELECT t.revision::text, p.taxonomy_revision::text,
                COALESCE(f.max_seq, 0), COALESCE(f.event_count, 0),
                COALESCE((SELECT sum(revision)::text FROM checklist.agents_scope_revision
                  WHERE project_id=$1 AND family='sessions'), '0')
         FROM checklist.tickets t
         JOIN checklist.projects p ON p.id=t.project_id
         LEFT JOIN LATERAL (
             SELECT max(max_seq) AS max_seq, sum(event_count)::bigint AS event_count
             FROM checklist.event_fence_counters
             WHERE project_id=$1 AND project_id<>''
               AND ($3::boolean OR family NOT IN ('request','human_request'))
               AND family=ANY('{task,ticket,group,triage,attempt,status,tag,taxonomy,manifest,session,import_receipt,integration,request,human_request,attachment,object,relation,review,review_request,finding,batch,policy,project}'::text[])
         ) f ON true
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.trashed AND NOT t.purged",
    )
    .bind(project)
    .bind(id)
    .bind(include_requests)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(json!([row.0, row.1, row.2, row.3, row.4]))
}

pub(super) async fn require_triage(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
) -> Result<(), Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.triages WHERE project_id=$1 AND id=$2)",
    )
    .bind(project)
    .bind(triage)
    .fetch_one(db)
    .await?;
    if exists { Ok(()) } else { Err(Error::NotFound) }
}

pub(super) async fn read_detail(
    db: &mut PgConnection,
    scope: &mut Scope<'_>,
    binding: &Value,
    validator: Option<&str>,
) -> Result<BrowserResponse, Error> {
    use ReadKind::*;
    match scope.kind {
        Ticket => read_ticket_detail(db, scope, binding, validator).await,
        Taxonomy => read_taxonomy_detail(db, scope, binding, validator).await,
        Policy => read_policy_detail(db, scope, binding, validator).await,
        Project => read_project_detail(db, scope, binding, validator).await,
        Request => scope.wrap_detail(requests::detail(db, scope).await?, None),
        _ => Err(Error::InvalidInput),
    }
}

async fn read_ticket_detail(
    db: &mut PgConnection,
    scope: &mut Scope<'_>,
    binding: &Value,
    validator: Option<&str>,
) -> Result<BrowserResponse, Error> {
    let id = scope.resolve_ticket_id(db, false).await?;
    let project = scope.project()?;
    let include_requests = scope
        .reader
        .require(project, BrowserCapability::NeedsYouRead)
        .is_ok();
    let state = ticket_state(db, project, &id, include_requests).await?;
    scope.object = Some(id);
    let etag = detail_tag(binding, &scope.selector(), "ticket", &state)?;
    if validator == Some(etag.as_str()) {
        return Ok(not_modified_response(etag));
    }
    let value =
        checklist_store_ticket_browser::tickets::detail(db, scope.project()?, scope.object()?)
            .await?;
    scope.wrap_detail(value, Some(etag))
}

async fn read_taxonomy_detail(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    binding: &Value,
    validator: Option<&str>,
) -> Result<BrowserResponse, Error> {
    let project = scope.project()?;
    let rev = scope.project_grant()?.taxonomy_revision.to_string();
    let etag = detail_tag(binding, &scope.selector(), "taxonomy", &json!(rev))?;
    if validator == Some(etag.as_str()) {
        return Ok(not_modified_response(etag));
    }
    let value = projects::taxonomy_detail(db, project, &rev).await?;
    scope.wrap_detail(value, Some(etag))
}

async fn read_policy_detail(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    binding: &Value,
    validator: Option<&str>,
) -> Result<BrowserResponse, Error> {
    let rev = scope.project_grant()?.policy_revision.to_string();
    let etag = detail_tag(binding, &scope.selector(), "policy", &json!(rev))?;
    if validator == Some(etag.as_str()) {
        return Ok(not_modified_response(etag));
    }
    let value = projects::detail(db, scope).await?;
    scope.wrap_detail(value, Some(etag))
}

async fn read_project_detail(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    binding: &Value,
    validator: Option<&str>,
) -> Result<BrowserResponse, Error> {
    if let Some(matched) = check_project(db, scope, binding, validator).await? {
        return Ok(not_modified_response(matched));
    }
    let value = projects::detail(db, scope).await?;
    let state = json!([value["item"]["revision"], value["item"]["icon"]]);
    let etag = detail_tag(binding, &scope.selector(), "project", &state)?;
    scope.wrap_detail(value, Some(etag))
}
