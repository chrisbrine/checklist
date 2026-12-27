//! Read 4: `TicketRequests` (`/v1/projects/{p}/tickets/{t}/requests`).
//! Reuses `checklist-store-request-browser` summary/joins SQL and `readable_request.sql` directly.

use crate::{RecordReply, RecordScope, fence::PreparedRead};
use checklist_domain::protocol::dto::RequestSummary;
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;

const TICKET_REQUESTS_SQL: &str = concat!(
    "SELECT ",
    include_str!("../../checklist-store-request-browser/src/summary.sql"),
    " ",
    include_str!("../../checklist-store-request-browser/src/joins.sql"),
    " CROSS JOIN (SELECT $3::bool AS owner, true AS more, $4::bool AS tickets, $5::bool AS agents) scope
      WHERE r.project_id=$1 AND r.task_id=$2 AND (",
    include_str!("../../checklist-store-core/src/readable_request.sql"),
    ") ORDER BY r.created_at DESC, r.id DESC LIMIT $6 OFFSET $7"
);

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<RecordReply, Error> {
    let raw_rows: Vec<Value> = sqlx::query_scalar(TICKET_REQUESTS_SQL)
        .bind(scope.project)
        .bind(scope.object)
        .bind(scope.request_access.owner)
        .bind(scope.can_read_tickets)
        .bind(scope.can_read_agents)
        .bind(prep.page.fetch_limit())
        .bind(prep.page.fetch_offset())
        .fetch_all(&mut *db)
        .await?;
    let rows: Vec<Value> = raw_rows
        .into_iter()
        .map(|row| {
            let summary: RequestSummary =
                serde_json::from_value(row).map_err(|_| Error::Conflict)?;
            serde_json::to_value(summary).map_err(|_| Error::Conflict)
        })
        .collect::<Result<_, _>>()?;
    prep.page.finish_values(scope, &rows, prep.etags())
}
