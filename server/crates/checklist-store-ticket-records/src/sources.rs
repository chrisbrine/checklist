//! Read 7: `TicketSources` (`/v1/projects/{p}/tickets/{t}/sources`) plus shared `SourceRun` mapper.
//! Non-cacheable (`no-store`, never 304) because standalone `source_capture` commits without an event.

use crate::{
    RecordReply, RecordScope,
    fence::uncached_cursor,
    format::{
        cap_facts, clean_digest, clean_id, clean_timestamp, opt_id, opt_non_empty, push_fact,
    },
};
use checklist_domain::protocol::dto::{Fact, SourceRun};
use checklist_store_activity::CursorKey;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
pub(crate) struct SourceRunRow {
    pub id: String,
    pub project_id: String,
    pub task_id: String,
    pub family: String,
    pub revision: i64,
    pub state: Option<String>,
    pub created_at: Option<String>,
    pub submission_id: Option<String>,
    pub details: Value,
}

pub(crate) async fn read_list(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    key: &CursorKey,
    binding: &Value,
) -> Result<RecordReply, Error> {
    let page = uncached_cursor(db, scope, key, binding).await?;
    let rows: Vec<SourceRunRow> = page
        .fetch_scoped(
            db,
            sqlx::query_as(include_str!("sql/ticket_sources.sql")),
            scope,
            false,
        )
        .await?;
    page.finish(scope, rows, |row| json!(project_source_run(row)), None)
}

pub(crate) fn project_source_run(row: SourceRunRow) -> SourceRun {
    let is_capture = row.family == "source_capture";
    let default_kind = if is_capture {
        "git_capture"
    } else {
        "source_execution"
    };
    let kind = opt_id(row.details["kind"].as_str()).unwrap_or_else(|| default_kind.to_owned());
    let state = clean_id(row.state.as_deref(), "unknown");
    let result = opt_non_empty(row.details["result"].as_str())
        .or_else(|| opt_non_empty(row.details["status"].as_str()))
        .or_else(|| (is_capture && state == "verified").then(|| "clean".to_owned()));
    let started_at = clean_timestamp(row.details["started_at"].as_str())
        .or_else(|| clean_timestamp(row.created_at.as_deref()));
    let finished_at = clean_timestamp(row.details["finished_at"].as_str()).or_else(|| {
        (is_capture && state == "verified")
            .then(|| clean_timestamp(row.created_at.as_deref()))
            .flatten()
    });
    let facts = if is_capture {
        capture_facts(&row.details, row.revision)
    } else {
        execution_facts(&row.details, row.revision)
    };
    SourceRun {
        id: row.id,
        project_id: row.project_id,
        task_id: row.task_id,
        submission_id: opt_id(row.submission_id.as_deref()),
        state,
        kind,
        result,
        started_at,
        finished_at,
        facts,
    }
}

/// Strictly allowlisted facts for `source_capture`: never leaks `git_path`, `workspace_id`,
/// `machine_id`, `session_id`, `authorization_generation`, `binding_scope`, or `root_fingerprint`.
fn capture_facts(details: &Value, revision: i64) -> Vec<Fact> {
    let mut facts = Vec::new();
    if let Some(commit) = clean_commit(details["base_revision"].as_str()) {
        push_fact(&mut facts, "Commit", commit);
    }
    if let Some(sha) = clean_digest(details["archive_sha256"].as_str()) {
        push_fact(&mut facts, "Archive SHA-256", sha);
    }
    if let Some(sha) = clean_digest(details["sha256"].as_str()) {
        push_fact(&mut facts, "Source SHA-256", sha);
    }
    if let Some(bytes) = details["bytes"].as_i64().filter(|b| *b >= 0) {
        push_fact(&mut facts, "Size", bytes.to_string());
    }
    if let Some(acc) = details["acceptance_revision"].as_i64().filter(|v| *v > 0) {
        push_fact(&mut facts, "Acceptance revision", acc.to_string());
    }
    if let Some(changed) = details["changed_files"].as_i64().filter(|v| *v >= 0) {
        push_fact(&mut facts, "Changed files", changed.to_string());
    }
    if let Some(refs) = details["instruction_refs"].as_array() {
        push_fact(&mut facts, "Instruction files", refs.len().to_string());
    }
    if let Some(ver) = safe_git_version(details["git_version"].as_str()) {
        push_fact(&mut facts, "Git version", ver);
    }
    push_fact(&mut facts, "Revision", revision.max(1).to_string());
    cap_facts(&mut facts, Vec::new());
    facts
}

/// Strictly allowlisted facts for `source_execution`: never leaks `output_path`,
/// `working_directory`, `workspace_path`, `host_path`, `machine_id`, or `session_id`.
fn execution_facts(details: &Value, revision: i64) -> Vec<Fact> {
    let mut facts = Vec::new();
    if let Some(suite) = safe_short_text(details["suite"].as_str()) {
        push_fact(&mut facts, "Suite", suite);
    }
    if let Some(label) = safe_short_text(details["label"].as_str()) {
        push_fact(&mut facts, "Label", label);
    }
    if let Some(code) = details["exit_code"].as_i64() {
        push_fact(&mut facts, "Exit code", code.to_string());
    }
    if let Some(sha) = clean_digest(details["output_sha256"].as_str()) {
        push_fact(&mut facts, "Output SHA-256", sha);
    }
    push_fact(&mut facts, "Revision", revision.max(1).to_string());
    cap_facts(&mut facts, Vec::new());
    facts
}

fn clean_commit(raw: Option<&str>) -> Option<&str> {
    let text = raw?.trim();
    let valid = (7..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    valid.then_some(text)
}

fn safe_git_version(raw: Option<&str>) -> Option<&str> {
    let text = raw?.trim();
    let valid = text.starts_with("git version ")
        && text.len() <= 128
        && !text.chars().any(char::is_control);
    valid.then_some(text)
}

fn safe_short_text(raw: Option<&str>) -> Option<&str> {
    let text = raw?.trim();
    let valid = !text.is_empty()
        && text.len() <= 256
        && !text.starts_with('/')
        && !text.contains(":\\")
        && !text.chars().any(char::is_control);
    valid.then_some(text)
}
