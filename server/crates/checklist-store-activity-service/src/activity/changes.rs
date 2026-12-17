//! Meaningful, cursor-paged change reads for a ticket, Triage, or caller's work (CL-642).

mod classify;
mod delta;
mod queries;
mod scope;

pub use delta::{attach_checkpoint_changes, summarize_resume_changes};

use super::{ActivityRequest, AuthorizeActivity, Coverage, Cursor, CursorKey, Window};
use checklist_domain::identity::Audience;
use checklist_store_core::{Error, Identity, Lane, Primary};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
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

/// Read meaningful changes since the caller's opaque cursor without mutating deliveries or state.
pub async fn activity_changes(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    key: &CursorKey,
    query: ChangesQuery<'_>,
) -> Result<Value, ReadError> {
    let parsed = scope::parse_query(query)?;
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
    if coverage.subject.audience() == Audience::Machine {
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
    parsed: scope::ParsedQuery<'_>,
) -> Result<Value, ReadError> {
    let resolved = scope::resolve(db, coverage, &parsed).await?;
    let window = Window::read(db).await?;
    let cursor_ctx = Cursor::new(
        key,
        window.now,
        "changes_list",
        &coverage.binding(identity),
        &json!([
            resolved.mode,
            resolved.project_binding,
            resolved.subject_binding,
            window.epoch,
            window.floor
        ]),
    )?;
    let after_seq = open_cursor(&cursor_ctx, parsed.cursor, &window)?;
    let limit = parsed.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let raw_limit = (limit * RAW_MULTIPLIER).min(MAX_RAW_FETCH);
    let bounds = checklist_store_events::event_time_bounds(db, after_seq, window.head).await?;

    let (raw_rows, hydrated) = match bounds {
        Some((ref min_at, ref max_at)) => {
            queries::fetch_scoped_events(
                db,
                &resolved,
                coverage,
                (after_seq, window.head, min_at, max_at, raw_limit),
            )
            .await?
        }
        None => (Vec::new(), queries::HydratedContext::default()),
    };
    let raw_hit_cap = raw_rows.len() as i64 >= raw_limit;
    let last_raw_seq = raw_rows.last().map(|r| r.seq);
    let (changes, last_emitted, emitted_truncated) = classify::build_page(
        raw_rows,
        &resolved.subjects,
        &hydrated,
        coverage.subject.issuer_id(),
        coverage.owner(),
        limit as usize,
    );
    let has_more = emitted_truncated || raw_hit_cap;
    let next_seq = if emitted_truncated {
        last_emitted.map_or(after_seq, |(seq, _)| seq)
    } else if raw_hit_cap {
        last_raw_seq.unwrap_or(after_seq)
    } else {
        after_seq.max(window.head)
    };
    let next_cursor = cursor_ctx.seal(next_seq)?;
    Ok(build_changes_reply(resolved, changes, has_more, next_cursor))
}

fn build_changes_reply(
    resolved: scope::ResolvedScope,
    changes: Vec<Value>,
    has_more: bool,
    next_cursor: String,
) -> Value {
    let actionable_count = changes
        .iter()
        .filter(|item| item["actionable"] == true)
        .count();
    json!({
        "scope": resolved.scope_summary,
        "changes": changes,
        "count": changes.len(),
        "actionable_count": actionable_count,
        "has_more": has_more,
        "next_cursor": next_cursor,
        "refresh_hint": {
            "tool": "changes_list",
            "arguments": resolved.refresh_args
        }
    })
}

fn open_cursor(
    cursor: &Cursor<'_>,
    token: Option<&str>,
    window: &Window,
) -> Result<i64, ReadError> {
    let Some(token) = token else {
        return Ok(0);
    };
    let seq = cursor.open(token)?;
    if seq < window.floor || seq > window.head {
        return Err(Error::CursorReset.into());
    }
    Ok(seq)
}
