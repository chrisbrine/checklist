//! Read 1: `TriageStays` (`/v1/projects/{p}/triages/{g}/stays`).

use crate::{
    RecordReply, RecordScope,
    fence::PreparedRead,
    format::{TicketRefCols, clean_timestamp, opt_non_empty},
};
use checklist_domain::protocol::dto::TriageStay;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct StayRow {
    id: String,
    project_id: String,
    triage_id: String,
    joined_at: String,
    join_reason: Option<String>,
    exited_at: Option<String>,
    exit_reason: Option<String>,
    actor: Option<String>,
    #[sqlx(flatten)]
    ticket: TicketRefCols,
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<RecordReply, Error> {
    let query = sqlx::query_as(include_str!("sql/triage_stays.sql"))
        .bind(scope.project)
        .bind(scope.object)
        .bind(scope.query.get("state"))
        .bind(scope.can_read_agents);
    let rows: Vec<StayRow> = prep.page.fetch_tail(db, query).await?;
    prep.page.finish(
        scope,
        rows,
        |row| project_stay(row, scope.can_read_agents),
        prep.etags(),
    )
}

fn project_stay(row: StayRow, can_read_agents: bool) -> Value {
    let project_id = row.project_id;
    let ticket = row.ticket.into_ref(&project_id);
    let stay = TriageStay {
        id: row.id,
        project_id,
        triage_id: row.triage_id,
        ticket,
        joined_at: row.joined_at,
        join_reason: opt_non_empty(row.join_reason.as_deref()),
        exited_at: clean_timestamp(row.exited_at.as_deref()),
        exit_reason: opt_non_empty(row.exit_reason.as_deref()),
        actor: can_read_agents
            .then(|| opt_non_empty(row.actor.as_deref()))
            .flatten(),
    };
    json!(stay)
}
