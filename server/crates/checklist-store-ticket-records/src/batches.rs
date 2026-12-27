//! Reads 2 & 3: `TriageBatches` (`/triages/{g}/batches`) and `BatchDetail` (`/batches/{b}`).

use crate::{
    RecordReply, RecordScope,
    fence::{BATCH_MEMBERS_DOMAIN, PreparedRead},
    format::{
        TicketRefCols, cap_facts, clean_id, clean_timestamp, json_bytes, opt_non_empty, push_fact,
    },
};
use checklist_domain::protocol::{
    MAX_ROWS, PAGE_BYTES,
    dto::{Batch, BatchDetail, BatchMember, Fact, Reason},
};
use checklist_store_activity::Cursor;
use checklist_store_core::Error;
use serde_json::json;
use sqlx::PgConnection;

const TRIAGE_BATCHES_SQL: &str = concat!(
    "SELECT ",
    include_str!("sql/batch_summary_cols.sql"),
    "\n",
    include_str!("sql/triage_batches.sql")
);

const BATCH_DETAIL_SQL: &str = concat!(
    "SELECT ",
    include_str!("sql/batch_summary_cols.sql"),
    ",\n",
    include_str!("sql/batch_detail.sql")
);

#[derive(sqlx::FromRow)]
struct BatchSummaryCols {
    id: String,
    project_id: String,
    triage_id: Option<String>,
    name: Option<String>,
    phase: String,
    member_count: i64,
    created_at: String,
    submitted_at: Option<String>,
    finished_at: Option<String>,
    has_claim: bool,
    has_attempts: bool,
    active_attempts: i64,
    completed_members: i64,
    disposition_state: Option<String>,
    disposition_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct BatchDetailRow {
    #[sqlx(flatten)]
    summary: BatchSummaryCols,
    revision: i64,
    policy_revision: i64,
    triage_revision: Option<i64>,
    digest_hex: String,
    reason: Option<String>,
    dispatch_text: Option<String>,
    dispatch_actor: Option<String>,
    dispatch_at: Option<String>,
    disposition_text: Option<String>,
    disposition_actor: Option<String>,
}

#[derive(sqlx::FromRow)]
struct BatchMemberRow {
    #[sqlx(flatten)]
    ticket: TicketRefCols,
    ticket_completed: bool,
    attempt_state: Option<String>,
    has_manifest: bool,
    current_target: bool,
    latest_request_state: Option<String>,
    latest_verdict: Option<String>,
    verdict_reason: Option<String>,
    has_blocking_finding: bool,
}

pub(crate) async fn read_list(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<RecordReply, Error> {
    let rows: Vec<BatchSummaryCols> = prep
        .page
        .fetch_scoped(db, sqlx::query_as(TRIAGE_BATCHES_SQL), scope, false)
        .await?;
    prep.page
        .finish(scope, rows, |row| json!(row.into_batch()), prep.etags())
}

pub(crate) async fn read_detail(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<RecordReply, Error> {
    let member_cursor = prep.sub_cursor(scope, BATCH_MEMBERS_DOMAIN)?;
    let offset = prep.page.offset;
    let row: BatchDetailRow = sqlx::query_as(BATCH_DETAIL_SQL)
        .bind(scope.project)
        .bind(scope.object)
        .bind(scope.can_read_agents)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let members_rows: Vec<BatchMemberRow> = sqlx::query_as(include_str!("sql/batch_members.sql"))
        .bind(scope.project)
        .bind(scope.object)
        .bind(&row.digest_hex)
        .bind(&row.summary.phase)
        .bind(MAX_ROWS as i64 + 1)
        .bind(offset as i64)
        .fetch_all(&mut *db)
        .await?;
    if offset > 0 && members_rows.is_empty() {
        return Err(Error::CursorReset);
    }
    let has_more_after = members_rows.len() > MAX_ROWS;
    let members: Vec<BatchMember> = members_rows
        .into_iter()
        .take(MAX_ROWS)
        .map(|m| project_member(m, scope.project))
        .collect();
    let detail = assemble_detail(row, scope.can_read_agents);
    let (detail, has_cursor) =
        fit_members(detail, members, has_more_after, offset, &member_cursor)?;
    let etag = if has_cursor || scope.query.has("members") {
        prep.bucketed.clone()
    } else {
        prep.plain.clone()
    };
    RecordReply::json(
        scope,
        json!({"schema_version": 1, "item": detail}),
        Some(etag),
    )
}

impl BatchSummaryCols {
    fn into_batch(self) -> Batch {
        let state = derive_batch_state(&self);
        let finished_at = clean_timestamp(self.disposition_at.as_deref())
            .or_else(|| clean_timestamp(self.finished_at.as_deref()));
        Batch {
            id: self.id,
            project_id: self.project_id,
            triage_id: clean_id(self.triage_id.as_deref(), "none"),
            name: opt_non_empty(self.name.as_deref()),
            phase: clean_id(Some(&self.phase), "implementation"),
            state,
            member_count: self.member_count.max(0).to_string(),
            created_at: self.created_at,
            submitted_at: clean_timestamp(self.submitted_at.as_deref()),
            finished_at,
        }
    }
}

fn derive_batch_state(row: &BatchSummaryCols) -> String {
    if let Some(disp) = row.disposition_state.as_deref() {
        return clean_id(Some(disp), "discarded");
    }
    if !(row.has_claim || row.has_attempts) {
        return "prepared".to_owned();
    }
    if row.member_count > 0 && row.active_attempts == 0 && row.completed_members >= row.member_count
    {
        return "completed".to_owned();
    }
    "claimed".to_owned()
}

fn assemble_detail(row: BatchDetailRow, can_read_agents: bool) -> BatchDetail {
    let disp_at = clean_timestamp(row.summary.disposition_at.as_deref());
    let summary = row.summary.into_batch();
    let dispatch = row.dispatch_text.map(|text| Reason {
        text,
        actor: can_read_agents
            .then(|| opt_non_empty(row.dispatch_actor.as_deref()))
            .flatten(),
        at: clean_timestamp(row.dispatch_at.as_deref()),
    });
    let disposition = row.disposition_text.map(|text| Reason {
        text,
        actor: can_read_agents
            .then(|| opt_non_empty(row.disposition_actor.as_deref()))
            .flatten(),
        at: disp_at,
    });
    let mut facts: Vec<Fact> = Vec::new();
    push_fact(&mut facts, "Batch ID", &summary.id);
    push_fact(&mut facts, "Revision", row.revision.to_string());
    push_fact(
        &mut facts,
        "Policy revision",
        row.policy_revision.to_string(),
    );
    if let Some(triage_rev) = row.triage_revision {
        push_fact(&mut facts, "Triage revision", triage_rev.to_string());
    }
    push_fact(&mut facts, "Digest", row.digest_hex);
    cap_facts(&mut facts, Vec::new());
    BatchDetail {
        summary,
        reason: opt_non_empty(row.reason.as_deref()),
        members: Vec::new(),
        more_members: None,
        dispatch,
        disposition,
        facts,
    }
}

fn project_member(row: BatchMemberRow, project_id: &str) -> BatchMember {
    let state = derive_member_state(&row);
    BatchMember {
        ticket: row.ticket.into_ref(project_id),
        state: state.to_owned(),
        verdict: opt_non_empty(row.latest_verdict.as_deref()),
        reason: opt_non_empty(row.verdict_reason.as_deref()),
    }
}

fn derive_member_state(row: &BatchMemberRow) -> &'static str {
    let Some(att) = row.attempt_state.as_deref() else {
        return "unclaimed";
    };
    if att == "active" {
        return "active";
    }
    if !row.has_manifest {
        return "remaining";
    }
    match row.latest_request_state.as_deref() {
        Some("reject" | "rejected") => return "failed",
        Some("evidence_requested") => return "evidence_requested",
        _ => {}
    }
    if !row.current_target {
        return "stale";
    }
    if row.has_blocking_finding {
        return "failed";
    }
    if row.latest_verdict.as_deref() == Some("pass") {
        return if row.ticket_completed {
            "completed"
        } else {
            "accepted"
        };
    }
    "remaining"
}

fn fit_members(
    mut detail: BatchDetail,
    members: Vec<BatchMember>,
    has_more_after: bool,
    offset: usize,
    cursor: &Cursor<'_>,
) -> Result<(BatchDetail, bool), Error> {
    let total_loaded = members.len();
    detail.members = members;
    loop {
        let count = detail.members.len();
        let more = has_more_after || count < total_loaded;
        detail.more_members = (more && count > 0)
            .then(|| cursor.seal_stable((offset + count) as i64))
            .transpose()?;
        let wrapped = json!({"data": {"schema_version": 1, "item": &detail}});
        if json_bytes(&wrapped)? <= PAGE_BYTES {
            let has_cursor = detail.more_members.is_some();
            return Ok((detail, has_cursor));
        }
        if count <= 1 {
            return Err(Error::ResultTooLarge);
        }
        detail.members.pop();
    }
}
