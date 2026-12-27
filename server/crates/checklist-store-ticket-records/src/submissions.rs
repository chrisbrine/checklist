//! Reads 8 & 9: `Submissions` (`/tickets/{t}/submissions`) and `SubmissionDetail` (`/tickets/{t}/submissions/{m}`).
//! Executes a fixed statement count regardless of whether a submission references 1 or 1,000 files.

use crate::{
    RecordReply, RecordScope,
    fence::PreparedRead,
    format::{MAX_SOURCE_RUNS, cap_facts, opt_non_empty, push_fact},
    sources::{SourceRunRow, project_source_run},
    submission_parts::{
        SubmissionFileRow, build_checks, build_measures, build_playtest, build_submission_files,
        collect_file_ids,
    },
};
use checklist_domain::protocol::dto::{Fact, Reason, SourceRun, Submission, SubmissionDetail};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

#[derive(sqlx::FromRow)]
struct SubmissionSummaryCols {
    id: String,
    project_id: String,
    task_id: String,
    is_current: bool,
    kind: String,
    author: Option<String>,
    created_at: String,
    file_count: i64,
    check_count: i64,
    has_playtest: bool,
}

#[derive(sqlx::FromRow)]
struct SubmissionDetailRow {
    #[sqlx(flatten)]
    summary: SubmissionSummaryCols,
    revision: i64,
    digest_hex: String,
    acceptance_revision: i64,
    policy_revision: Option<i64>,
    evidence: Value,
    inspection_snapshots: Value,
}

pub(crate) async fn read_list(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<RecordReply, Error> {
    let rows: Vec<SubmissionSummaryCols> = prep
        .page
        .fetch_scoped(
            db,
            sqlx::query_as(include_str!("sql/submissions_page.sql")),
            scope,
            true,
        )
        .await?;
    prep.page.finish(
        scope,
        rows,
        |row| json!(row.into_submission(scope.can_read_agents)),
        prep.etags(),
    )
}

pub(crate) async fn read_detail(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<RecordReply, Error> {
    let sub_id = scope.item.ok_or(Error::InvalidInput)?;
    let row: SubmissionDetailRow = sqlx::query_as(include_str!("sql/submission_detail.sql"))
        .bind(scope.project)
        .bind(scope.object)
        .bind(sub_id)
        .bind(scope.can_read_agents)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let file_ids = collect_file_ids(&row.evidence);
    let files_by_id = load_files_batch(db, scope.project, scope.object, &file_ids).await?;
    let (sources, sources_truncated) = load_sources(db, scope, sub_id, &row.evidence).await?;
    let item = assemble_detail(
        row,
        &files_by_id,
        sources,
        sources_truncated,
        scope.can_read_agents,
    );
    RecordReply::json(
        scope,
        json!({"schema_version": 1, "item": item}),
        Some(prep.plain.clone()),
    )
}

async fn load_files_batch(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    ids: &[String],
) -> Result<BTreeMap<String, SubmissionFileRow>, Error> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<SubmissionFileRow> = sqlx::query_as(include_str!("sql/submission_files.sql"))
        .bind(project)
        .bind(task)
        .bind(ids)
        .fetch_all(&mut *db)
        .await?;
    Ok(rows.into_iter().map(|r| (r.id.clone(), r)).collect())
}

async fn load_sources(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    sub_id: &str,
    evidence: &Value,
) -> Result<(Vec<SourceRun>, bool), Error> {
    let capture_id = evidence["source_capture"]["capture_id"]
        .as_str()
        .filter(|s| !s.is_empty());
    let archive_att_id = evidence["source_capture"]["archive_attachment_id"]
        .as_str()
        .filter(|s| !s.is_empty());
    let rows: Vec<SourceRunRow> = sqlx::query_as(include_str!("sql/submission_sources.sql"))
        .bind(scope.project)
        .bind(scope.object)
        .bind(sub_id)
        .bind(capture_id)
        .bind(archive_att_id)
        .fetch_all(&mut *db)
        .await?;
    let truncated = rows.len() > MAX_SOURCE_RUNS;
    let sources = rows
        .into_iter()
        .take(MAX_SOURCE_RUNS)
        .map(project_source_run)
        .collect();
    Ok((sources, truncated))
}

impl SubmissionSummaryCols {
    fn into_submission(self, can_read_agents: bool) -> Submission {
        Submission {
            id: self.id,
            project_id: self.project_id,
            task_id: self.task_id,
            is_current: self.is_current,
            kind: if self.kind == "decision" {
                "decision".to_owned()
            } else {
                "files".to_owned()
            },
            author: can_read_agents
                .then(|| opt_non_empty(self.author.as_deref()))
                .flatten(),
            created_at: self.created_at,
            file_count: self.file_count.max(0).to_string(),
            check_count: self.check_count.max(0).to_string(),
            has_playtest: self.has_playtest,
        }
    }
}

fn assemble_detail(
    row: SubmissionDetailRow,
    by_id: &BTreeMap<String, SubmissionFileRow>,
    sources: Vec<SourceRun>,
    sources_truncated: bool,
    can_read_agents: bool,
) -> SubmissionDetail {
    let summary = row.summary.into_submission(can_read_agents);
    let mut notes = Vec::new();
    let files = build_submission_files(&row.evidence, &row.inspection_snapshots, by_id, &mut notes);
    let checks = build_checks(&row.evidence, &mut notes);
    let measures = build_measures(&row.evidence, &mut notes);
    let playtest = build_playtest(&row.evidence, &row.inspection_snapshots, by_id, &mut notes);
    if sources_truncated {
        notes.push("additional source runs omitted".to_owned());
    }
    let decision = extract_decision(&row.evidence, &summary);
    let mut facts: Vec<Fact> = Vec::new();
    push_fact(&mut facts, "Manifest ID", &summary.id);
    push_fact(&mut facts, "Digest", row.digest_hex);
    push_fact(&mut facts, "Revision", row.revision.max(1).to_string());
    push_fact(
        &mut facts,
        "Acceptance revision",
        row.acceptance_revision.max(1).to_string(),
    );
    if let Some(pol) = row.policy_revision.filter(|v| *v > 0) {
        push_fact(&mut facts, "Policy revision", pol.to_string());
    }
    if let Some(raw_kind) = opt_non_empty(row.evidence["kind"].as_str()) {
        push_fact(&mut facts, "Evidence kind", raw_kind);
    }
    cap_facts(&mut facts, notes);
    SubmissionDetail {
        summary,
        decision,
        files,
        checks,
        measures,
        playtest,
        sources,
        facts,
    }
}

fn extract_decision(evidence: &Value, summary: &Submission) -> Option<Reason> {
    let text = opt_non_empty(evidence["decision"]["text"].as_str())?;
    Some(Reason {
        text,
        actor: summary.author.clone(),
        at: Some(summary.created_at.clone()),
    })
}
