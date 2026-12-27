use crate::cursor::{OverviewCursorCodec, Window, snapshot_now};
use crate::project_rows::{overview_ticket_rows, project_count_rows, recent_review_rows};
use crate::scope::{ResolvedSlices, resolve_slices};
use crate::{
    OverviewScope,
    queries::{fetch_overview_groups, fetch_project_counts},
};
use checklist_store_core::Error;
use checklist_store_workspace_queries::{OverviewGroupRow, requested_surfaces, validate_since};
use checklist_wire_overview::{GroupPage, OverviewEnvelope, OverviewGroups};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

const DETAIL_SURFACES: [&str; 4] = [
    "needs_active",
    "needs_quiet",
    "needs_recovery",
    "recent_reviews",
];

struct GroupContext<'a> {
    codec: &'a dyn OverviewCursorCodec,
    now: i64,
    project: Option<&'a str>,
    since: Option<&'a str>,
}

pub(crate) async fn read_overview(
    db: &mut PgConnection,
    scope: &OverviewScope<'_>,
    codec: &dyn OverviewCursorCodec,
) -> Result<Value, Error> {
    let surface = scope.query.get("surface").ok_or(Error::InvalidInput)?;
    let limit = (surface != "overview" || scope.query.has("limit"))
        .then(|| scope.query.limit(checklist_domain::protocol::MAX_ROWS) as i64);
    let since = scope.query.get("since");
    let cursor = scope.query.get("cursor");
    let requested = requested_surfaces(surface, scope.project, cursor, limit, since)?;
    validate_since(db, since).await?;

    let slices = resolve_slices(db, scope).await?;
    let now = snapshot_now(db).await?;
    let ctx = GroupContext {
        codec,
        now,
        project: scope.project,
        since,
    };

    if surface == "overview" {
        read_combined(db, &ctx, &slices, requested).await
    } else {
        let page_limit = requested
            .get(surface)
            .and_then(Value::as_i64)
            .ok_or(Error::InvalidInput)?;
        read_focused(db, &ctx, &slices, (surface, page_limit, cursor)).await
    }
}

fn needs_detail_grant(surface: &str) -> bool {
    DETAIL_SURFACES.contains(&surface)
}

async fn read_focused(
    db: &mut PgConnection,
    ctx: &GroupContext<'_>,
    slices: &ResolvedSlices,
    (surface, limit, cursor_token): (&str, i64, Option<&str>),
) -> Result<Value, Error> {
    let projects = if needs_detail_grant(surface) {
        &slices.detail_projects
    } else {
        &slices.ticket_projects
    };
    if projects.is_empty() {
        return Err(Error::CapabilityForbidden);
    }

    let window = ctx.window(surface, projects, limit);
    let position = window.open(cursor_token)?;
    let offset = position.0;
    let (total, basis, raw_rows) = if surface == "project_counts" {
        fetch_project_counts(db, projects, offset, limit).await?
    } else {
        let mut selection = Map::new();
        selection.insert(surface.to_owned(), json!(limit));
        let mut fetched = fetch_overview_groups(db, projects, selection, ctx.since, offset).await?;
        let group = fetched.remove(surface).ok_or(Error::Conflict)?;
        (group.total, group.basis, group.rows.0)
    };

    let (next, previous) = window.links(position, limit, raw_rows.len(), total, &basis)?;
    encode_focused_page(surface, raw_rows, total, next, previous)
}

async fn read_combined(
    db: &mut PgConnection,
    ctx: &GroupContext<'_>,
    slices: &ResolvedSlices,
    requested: Map<String, Value>,
) -> Result<Value, Error> {
    if slices.ticket_projects.is_empty() {
        return Err(Error::CapabilityForbidden);
    }

    let project_limit = requested
        .get("project_counts")
        .and_then(Value::as_i64)
        .unwrap_or(20);
    let (pc_total, pc_basis, pc_rows) =
        fetch_project_counts(db, &slices.ticket_projects, 0, project_limit).await?;
    let project_counts = build_preview_page(
        ctx,
        "project_counts",
        &slices.ticket_projects,
        project_limit,
        (pc_total, &pc_basis, project_count_rows(pc_rows)?),
    )?;

    let (ticket_sel, detail_sel) = split_selections(requested);
    let mut fetched = fetch_combined_groups(db, ctx.since, slices, ticket_sel, detail_sel).await?;

    let mut groups = OverviewGroups {
        project_counts: Some(project_counts),
        needs_pickup: take_ticket_preview(
            ctx,
            &slices.ticket_projects,
            &mut fetched,
            "needs_pickup",
        )?,
        needs_review: take_ticket_preview(
            ctx,
            &slices.ticket_projects,
            &mut fetched,
            "needs_review",
        )?,
        completed_since: take_ticket_preview(
            ctx,
            &slices.ticket_projects,
            &mut fetched,
            "completed_since",
        )?,
        ..OverviewGroups::default()
    };

    attach_detail_groups(&mut groups, ctx, slices, &mut fetched)?;

    let envelope = OverviewEnvelope {
        schema_version: 1,
        workspace_version: 1,
        surface: "overview".to_owned(),
        groups,
    };
    serde_json::to_value(envelope).map_err(|_| Error::Conflict)
}

fn split_selections(requested: Map<String, Value>) -> (Map<String, Value>, Map<String, Value>) {
    let mut ticket = Map::new();
    let mut detail = Map::new();
    for (surface, limit) in requested {
        if surface == "project_counts" {
            continue;
        }
        if needs_detail_grant(&surface) {
            detail.insert(surface, limit);
        } else {
            ticket.insert(surface, limit);
        }
    }
    (ticket, detail)
}

async fn fetch_combined_groups(
    db: &mut PgConnection,
    since: Option<&str>,
    slices: &ResolvedSlices,
    mut ticket_sel: Map<String, Value>,
    detail_sel: Map<String, Value>,
) -> Result<HashMap<String, OverviewGroupRow>, Error> {
    if !slices.detail_projects.is_empty() && slices.ticket_projects == slices.detail_projects {
        ticket_sel.extend(detail_sel);
        return fetch_overview_groups(db, &slices.ticket_projects, ticket_sel, since, 0).await;
    }
    let mut fetched =
        fetch_overview_groups(db, &slices.ticket_projects, ticket_sel, since, 0).await?;
    if !slices.detail_projects.is_empty() && !detail_sel.is_empty() {
        let detail =
            fetch_overview_groups(db, &slices.detail_projects, detail_sel, since, 0).await?;
        fetched.extend(detail);
    }
    Ok(fetched)
}

fn attach_detail_groups(
    groups: &mut OverviewGroups,
    ctx: &GroupContext<'_>,
    slices: &ResolvedSlices,
    fetched: &mut HashMap<String, OverviewGroupRow>,
) -> Result<(), Error> {
    if slices.detail_projects.is_empty() {
        groups.needs_active = Some(GroupPage::unavailable());
        groups.needs_quiet = Some(GroupPage::unavailable());
        groups.needs_recovery = Some(GroupPage::unavailable());
        groups.recent_reviews = Some(GroupPage::unavailable());
        return Ok(());
    }
    groups.needs_active =
        take_ticket_preview(ctx, &slices.detail_projects, fetched, "needs_active")?;
    groups.needs_quiet = take_ticket_preview(ctx, &slices.detail_projects, fetched, "needs_quiet")?;
    groups.needs_recovery =
        take_ticket_preview(ctx, &slices.detail_projects, fetched, "needs_recovery")?;
    if let Some(row) = fetched.remove("recent_reviews") {
        let rows = recent_review_rows(row.rows.0)?;
        groups.recent_reviews = Some(build_preview_page(
            ctx,
            "recent_reviews",
            &slices.detail_projects,
            row.limit,
            (row.total, &row.basis, rows),
        )?);
    }
    Ok(())
}

fn take_ticket_preview(
    ctx: &GroupContext<'_>,
    projects: &[String],
    fetched: &mut HashMap<String, OverviewGroupRow>,
    surface: &str,
) -> Result<Option<GroupPage<checklist_wire_overview::OverviewTicketRow>>, Error> {
    let Some(row) = fetched.remove(surface) else {
        return Ok(None);
    };
    let rows = overview_ticket_rows(row.rows.0)?;
    Ok(Some(build_preview_page(
        ctx,
        surface,
        projects,
        row.limit,
        (row.total, &row.basis, rows),
    )?))
}

fn build_preview_page<T>(
    ctx: &GroupContext<'_>,
    surface: &str,
    projects: &[String],
    limit: i64,
    (total, basis, rows): (i64, &str, Vec<T>),
) -> Result<GroupPage<T>, Error> {
    let total_u64 = u64::try_from(total).map_err(|_| Error::Conflict)?;
    let next = if (rows.len() as i64) < total {
        Some(
            ctx.window(surface, projects, limit)
                .seal(rows.len() as i64, basis)?,
        )
    } else {
        None
    };
    Ok(GroupPage::preview(rows, total_u64, next))
}

impl GroupContext<'_> {
    fn window(&self, surface: &str, projects: &[String], limit: i64) -> Window<'_> {
        let since = self.since.filter(|_| surface == "completed_since");
        Window {
            codec: self.codec,
            now: self.now,
            query: json!([surface, self.project, projects, since, limit]),
        }
    }
}

fn encode_focused_page(
    surface: &str,
    raw_rows: Vec<Value>,
    total: i64,
    next: Option<String>,
    previous: Option<String>,
) -> Result<Value, Error> {
    let total_u64 = u64::try_from(total).map_err(|_| Error::Conflict)?;
    let value = match surface {
        "project_counts" => serde_json::to_value(GroupPage::focused(
            surface,
            project_count_rows(raw_rows)?,
            total_u64,
            next,
            previous,
        )),
        "recent_reviews" => serde_json::to_value(GroupPage::focused(
            surface,
            recent_review_rows(raw_rows)?,
            total_u64,
            next,
            previous,
        )),
        _ => serde_json::to_value(GroupPage::focused(
            surface,
            overview_ticket_rows(raw_rows)?,
            total_u64,
            next,
            previous,
        )),
    };
    value.map_err(|_| Error::Conflict)
}
