//! Validator-first deterministic strong ETags for browser projections (CL-694 Part 2 / CL-913 / CL-914).

use super::*;
use checklist_store_workspace_overview::ICON_SQL;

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
    let more = scope.query.has("more");
    let sql = format!(
        "SELECT p.revision::text,({ICON_SQL}),
                CASE WHEN $2::boolean THEN jsonb_build_object(
                  'group_by',COALESCE(nullif(btrim(p.details->'default_view'->>'group_by'),''),'status'),
                  'order_by',COALESCE(nullif(btrim(p.details->'default_view'->>'order_by'),''),'manual')) END
         FROM checklist.projects p WHERE p.id=$1"
    );
    let (rev, icon, default_view): (String, Option<Value>, Option<Value>) =
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(project)
            .bind(more)
            .fetch_optional(db)
            .await?
            .ok_or(Error::NotFound)?;
    let state = if more {
        json!([rev, icon, default_view])
    } else {
        json!([rev, icon])
    };
    let etag = detail_tag(binding, &scope.selector(), "project", &state)?;
    Ok((etag == given).then_some(etag))
}

pub(super) async fn ticket_state(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    include_requests: bool,
) -> Result<Value, Error> {
    type TicketStateRow = (String, bool, String, String, String, i64, i64, String);
    let row: TicketStateRow = sqlx::query_as(include_str!("ticket_state.sql"))
        .bind(project)
        .bind(id)
        .bind(include_requests)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(json!([
        row.0,
        row.1,
        row.2,
        row.3,
        row.4,
        row.5,
        row.6,
        row.7,
        include_requests
    ]))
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
    let include_requests = scope.can_read_project_cap(BrowserCapability::NeedsYouRead);
    let state = ticket_state(db, project, &id, include_requests).await?;
    scope.object = Some(id);
    let etag = detail_tag(binding, &scope.selector(), "ticket", &state)?;
    if validator == Some(etag.as_str()) {
        return Ok(not_modified_response(etag));
    }
    let needs_you = scope.needs_you_projects();
    let rights = scope.reader_rights(&needs_you);
    let value = checklist_store_ticket_browser::tickets::detail(
        db,
        scope.project()?,
        scope.object()?,
        rights,
    )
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
    if !scope.query.has("view")
        && let Some(matched) = check_project(db, scope, binding, validator).await?
    {
        return Ok(not_modified_response(matched));
    }
    let value = projects::detail(db, scope).await?;
    let state = if scope.query.has("view") {
        value["item"].clone()
    } else if scope.query.has("more") {
        json!([
            value["item"]["revision"],
            value["item"]["icon"],
            value["item"]["default_view"]
        ])
    } else {
        json!([value["item"]["revision"], value["item"]["icon"]])
    };
    let etag = detail_tag(binding, &scope.selector(), "project", &state)?;
    if scope.query.has("view") && validator == Some(etag.as_str()) {
        return Ok(not_modified_response(etag));
    }
    scope.wrap_detail(value, Some(etag))
}
