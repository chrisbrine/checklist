use crate::{
    ActivityCursorCodec, PeopleScope,
    activity_page::{
        CursorState, PageBuildSpec, build_activity_page, decode_cursor, empty_page, serialize_page,
    },
};
use checklist_domain::protocol::{PAGE_BYTES, ReadKind};
use checklist_store_core::Error;
use checklist_store_workspace_queries::{
    SelectionAudience, scoped_projects, validate_activity_filter,
};
use checklist_wire_people::ActivityRow;
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Json};

#[derive(sqlx::FromRow)]
struct InstallationWindow {
    floor: i64,
    head: i64,
    epoch: i64,
    now: i64,
}

#[derive(sqlx::FromRow)]
struct RawActivityPage {
    total: i64,
    basis: String,
    rows: Json<Vec<ActivityRow>>,
}

struct ActivityFetch<'a> {
    audience: SelectionAudience,
    projects: &'a [String],
    text: &'a str,
    state: CursorState,
    limit: usize,
}

pub async fn read_activity(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
    codec: &impl ActivityCursorCodec,
) -> Result<Value, Error> {
    if scope.kind != ReadKind::WorkspaceActivity {
        return Err(Error::InvalidInput);
    }
    if scope.ids.is_empty() && scope.has_grants {
        return Err(Error::CapabilityForbidden);
    }
    let req_limit = scope.query.get("limit").and_then(|v| v.parse().ok());
    let (limit, text) =
        validate_activity_filter(scope.project, scope.query.get("text"), req_limit)?;
    let window = installation_window(db).await?;
    let projects = effective_projects(db, scope).await?;
    let norm = normalized_scope(scope, text, limit, &window, &projects);
    let state = open_cursor_state(codec, &norm, scope.query.get("cursor"), &window)?;
    let fetch = ActivityFetch {
        audience: scope.audience,
        projects: &projects,
        text,
        state,
        limit,
    };
    project_activity_page(db, scope.project, fetch, &window, &norm, codec).await
}

async fn project_activity_page(
    db: &mut PgConnection,
    project: Option<&str>,
    fetch: ActivityFetch<'_>,
    window: &InstallationWindow,
    norm: &Value,
    codec: &impl ActivityCursorCodec,
) -> Result<Value, Error> {
    if fetch.projects.is_empty() || fetch.state.head <= 0 {
        if !fetch.state.basis.is_empty() {
            return Err(Error::CursorReset);
        }
        return serialize_page(empty_page(project));
    }
    let raw = fetch_rows(db, &fetch, window.floor).await?;
    if !fetch.state.basis.is_empty() && fetch.state.basis != raw.basis {
        return Err(Error::CursorReset);
    }
    let spec = PageBuildSpec {
        project,
        state: CursorState {
            basis: raw.basis,
            ..fetch.state
        },
        now: window.now,
        limit: fetch.limit,
        total: raw.total,
        cap: PAGE_BYTES,
    };
    serialize_page(build_activity_page(&spec, norm, codec, raw.rows.0)?)
}

async fn installation_window(db: &mut PgConnection) -> Result<InstallationWindow, Error> {
    Ok(sqlx::query_as(
        "SELECT event_floor AS floor, event_head AS head, event_window_epoch AS epoch,
                extract(epoch FROM transaction_timestamp())::bigint AS now
         FROM checklist.installation WHERE singleton",
    )
    .fetch_one(db)
    .await?)
}

async fn effective_projects(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
) -> Result<Vec<String>, Error> {
    if scope.ids.is_empty() {
        return Ok(Vec::new());
    }
    let allowed: Vec<String> = scope.ids.iter().map(|id| (*id).to_owned()).collect();
    scoped_projects(
        db,
        &allowed,
        scope.project,
        scope.allow_archived(),
        scope.audience,
    )
    .await
}

fn normalized_scope(
    scope: &PeopleScope<'_>,
    text: &str,
    limit: usize,
    window: &InstallationWindow,
    projects: &[String],
) -> Value {
    let audience = match scope.audience {
        SelectionAudience::Owner => "owner",
        SelectionAudience::Browser => "browser",
    };
    json!([
        "workspace-activity-v1",
        audience,
        scope.project,
        text,
        limit,
        window.floor,
        window.epoch,
        projects
    ])
}

fn open_cursor_state(
    codec: &impl ActivityCursorCodec,
    norm: &Value,
    token: Option<&str>,
    window: &InstallationWindow,
) -> Result<CursorState, Error> {
    let Some(token) = token else {
        return Ok(CursorState {
            head: window.head,
            basis: String::new(),
            offset: 0,
            prev: None,
        });
    };
    let bytes = codec.open(norm, window.now, token)?;
    let state = decode_cursor(&bytes)?;
    if !(window.floor..=window.head).contains(&state.head) {
        return Err(Error::CursorReset);
    }
    Ok(state)
}

async fn fetch_rows(
    db: &mut PgConnection,
    fetch: &ActivityFetch<'_>,
    floor: i64,
) -> Result<RawActivityPage, Error> {
    // Imported events can arrive out of timestamp order. Use the retained
    // sequence range rather than assuming the two endpoints are time extrema.
    let (start, end): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT min(occurred_at)::text, max(occurred_at)::text FROM checklist.event_ids
         WHERE seq > $1 AND seq <= $2",
    )
    .bind(floor)
    .bind(fetch.state.head)
    .fetch_one(&mut *db)
    .await?;
    let raw: RawActivityPage = sqlx::query_as(include_str!("activity.sql"))
        .bind(fetch.projects)
        .bind(fetch.state.head)
        .bind(fetch.text)
        .bind(fetch.state.offset)
        .bind(fetch.limit as i64)
        .bind(fetch.audience == SelectionAudience::Owner)
        .bind(start)
        .bind(end)
        .bind(floor)
        .fetch_one(db)
        .await?;
    Ok(raw)
}
