//! Meaningful, anchor-aware, cursor-paged change reads for a ticket, Triage, or caller's work (CL-642, CL-720).

mod classify;
mod delta;
mod hydrate;
mod merge;
mod queries;
mod scope;

pub use delta::{attach_checkpoint_changes, summarize_resume_changes};

use super::{ActivityRequest, AuthorizeActivity, Coverage, Cursor, CursorKey, Window};
use checklist_domain::identity::Audience;
use checklist_store_activity::{
    AnchorResolution, AnchorScopeInput, ChangesAnchor, ChangesAnchorError, ChangesCursorOrigin,
    ChangesCursorState, ChangesReadQuery, ChangesScopeTarget, ParsedChangesQuery,
    ResolvedAnchorInfo, build_changes_reply, encode_changes_cursor, mint_snapshot_continuation,
    next_cursor_seq, parse_changes_query, resolve_anchor,
};
use checklist_store_core::{Error, Identity, Lane, Primary};
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 100;
pub(super) const RAW_MULTIPLIER: i64 = 4;
pub(super) const MAX_RAW_FETCH: i64 = 400;

/// Caller parameters for `changes_list`.
#[derive(Clone, Copy, Debug)]
pub struct ChangesQuery<'a> {
    pub project: Option<&'a str>,
    pub task: Option<&'a str>,
    pub triage: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub limit: Option<i64>,
}

/// Mint a scoped `changes_continuation` payload inside an open `Lane::Snapshot` transaction.
pub async fn mint_changes_continuation(
    db: &mut PgConnection,
    coverage: Option<&Coverage>,
    identity: Identity,
    key: &CursorKey,
    target: ChangesScopeTarget<'_>,
    origin: ChangesCursorOrigin,
) -> Result<Value, ReadError> {
    let binding = coverage.map(|c| c.binding(identity));
    Ok(mint_snapshot_continuation(db, binding.as_ref(), key, target, origin).await?)
}

/// Default cursorless entry point for `changes_list` (anchors cursorless reads at `current_snapshot`).
pub async fn activity_changes(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    key: &CursorKey,
    query: ChangesQuery<'_>,
) -> Result<Value, ReadError> {
    let anchored = ChangesReadQuery {
        project: query.project,
        task: query.task,
        triage: query.triage,
        scope: query.scope,
        cursor: query.cursor,
        start_from: None,
        limit: query.limit,
    };
    activity_changes_anchored(primary, auth, key, anchored).await
}

/// Read meaningful changes from an explicit anchor or opaque continuation cursor without mutating state.
pub async fn activity_changes_anchored(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    key: &CursorKey,
    query: ChangesReadQuery<'_>,
) -> Result<Value, ReadError> {
    let parsed = parse_changes_query(query).map_err(anchor_err)?;
    let (mut tx, installation) = primary.begin(Lane::Snapshot).await?;
    let coverage = auth
        .authorize(
            &mut tx,
            ActivityRequest {
                method: "changes_list",
                project: parsed.project,
            },
        )
        .await?;
    coverage.check_subject(installation.authority_epoch)?;
    if coverage.subject().audience() == Audience::Machine {
        return Err(Error::Unauthorized.into());
    }
    if let Some(project) = parsed.project
        && !coverage.includes(project)
    {
        return Err(Error::Unauthorized.into());
    }
    let result = read_changes(&mut tx, &coverage, primary.identity(), key, parsed).await?;
    tx.commit().await?;
    Ok(result)
}

async fn read_changes(
    db: &mut PgConnection,
    coverage: &Coverage,
    identity: Identity,
    key: &CursorKey,
    parsed: ParsedChangesQuery<'_>,
) -> Result<Value, ReadError> {
    let resolved = scope::resolve(db, coverage, &parsed).await?;
    if parsed.cursor.is_none()
        && matches!(
            parsed.start_from,
            None | Some(ChangesAnchor::CurrentSnapshot)
        )
    {
        return read_snapshot_anchor(db, coverage, identity, key, resolved, parsed.start_from)
            .await;
    }
    let window = Window::read(db).await?;
    let target = resolved.target();
    let cursor_ctx = Cursor::new(
        key,
        window.now,
        "changes_list",
        &coverage.binding(identity),
        &target.cursor_binding(window.epoch, window.floor),
    )?;
    let mw_projects: Vec<String> = resolved
        .per_project
        .iter()
        .map(|p| p.project_id.clone())
        .collect();
    let scope_in = AnchorScopeInput {
        target,
        project_id: resolved.project_id.as_deref(),
        subject_id: &resolved.subject_id,
        created_at: resolved.created_at.as_deref(),
        my_work_projects: &mw_projects,
    };
    let anchor = resolve_anchor(db, &scope_in, &parsed, &cursor_ctx, window.snapshot())
        .await
        .map_err(anchor_err)?;
    let limit = parsed.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let raw_limit = (limit * RAW_MULTIPLIER).min(MAX_RAW_FETCH);
    let (raw_rows, hydrated) =
        load_anchored_events(db, &resolved, coverage, &anchor, (window.head, raw_limit)).await?;
    seal_page_reply(
        (&resolved, coverage, &anchor, &cursor_ctx),
        (raw_rows, hydrated),
        (limit, raw_limit, window.head, window.now),
    )
}

fn seal_page_reply(
    (resolved, coverage, anchor, cursor_ctx): (
        &scope::ResolvedScope,
        &Coverage,
        &AnchorResolution,
        &Cursor<'_>,
    ),
    (raw_rows, hydrated): (Vec<queries::RawEvent>, queries::HydratedContext),
    (limit, raw_limit, head, now): (i64, i64, i64, i64),
) -> Result<Value, ReadError> {
    let raw_hit_cap = raw_rows.len() as i64 >= raw_limit;
    let last_raw_seq = raw_rows.last().map(|r| r.seq);
    let (changes, last_emitted, truncated) = classify::build_page(
        raw_rows,
        &resolved.subjects,
        &hydrated,
        coverage.subject().issuer_id(),
        coverage.owner(),
        limit as usize,
    );
    let next_seq = next_cursor_seq(
        anchor.after_seq,
        head,
        last_emitted,
        last_raw_seq,
        (truncated, raw_hit_cap),
    );
    let next_cursor = encode_changes_cursor(
        cursor_ctx,
        ChangesCursorState {
            after_seq: next_seq,
            origin: ChangesCursorOrigin::ChangesList,
            snapshot_epoch: Some(now),
        },
    )?;
    Ok(build_changes_reply(
        &resolved.scope_summary,
        resolved.target(),
        &anchor.info,
        changes,
        (truncated || raw_hit_cap, next_cursor),
    ))
}

async fn read_snapshot_anchor(
    db: &mut PgConnection,
    coverage: &Coverage,
    identity: Identity,
    key: &CursorKey,
    resolved: scope::ResolvedScope,
    requested: Option<ChangesAnchor>,
) -> Result<Value, ReadError> {
    let target = resolved.target();
    let cont = mint_changes_continuation(
        db,
        Some(coverage),
        identity,
        key,
        target,
        ChangesCursorOrigin::ChangesList,
    )
    .await?;
    let next_cursor = cont["cursor"].as_str().ok_or(Error::Conflict)?.to_owned();
    let snapshot_at = cont["snapshot_at"].as_str().unwrap_or_default().to_owned();
    let info = ResolvedAnchorInfo {
        requested,
        resolved: ChangesAnchor::CurrentSnapshot.as_str(),
        default_applied: requested.is_none(),
        snapshot_at,
        cursor_origin: None,
        checkpoint_id: None,
        checkpoint_at: None,
        attempt_id: None,
        pre_creation_project_history_excluded: false,
    };
    Ok(build_changes_reply(
        &resolved.scope_summary,
        target,
        &info,
        Vec::new(),
        (false, next_cursor),
    ))
}

async fn load_anchored_events(
    db: &mut PgConnection,
    resolved: &scope::ResolvedScope,
    coverage: &Coverage,
    anchor: &AnchorResolution,
    (head, raw_limit): (i64, i64),
) -> Result<(Vec<queries::RawEvent>, queries::HydratedContext), ReadError> {
    let Some((min_bound, max_at)) =
        checklist_store_events::event_time_bounds(db, anchor.after_seq, head).await?
    else {
        return Ok((Vec::new(), queries::HydratedContext::default()));
    };
    let min_at = match anchor.min_occurred_at.as_deref() {
        Some(floor_at) => {
            sqlx::query_scalar("SELECT GREATEST($1::timestamptz, $2::timestamptz)::text")
                .bind(min_bound.as_str())
                .bind(floor_at)
                .fetch_one(&mut *db)
                .await?
        }
        None => min_bound,
    };
    queries::fetch_scoped_events(
        db,
        resolved,
        coverage,
        (
            anchor.after_seq,
            head,
            min_at.as_str(),
            max_at.as_str(),
            raw_limit,
        ),
    )
    .await
}

fn anchor_err(err: ChangesAnchorError) -> ReadError {
    match err {
        ChangesAnchorError::Store(e) => e.into(),
        ChangesAnchorError::Rule(code, details) => ReadError::Rule(code, details),
    }
}
