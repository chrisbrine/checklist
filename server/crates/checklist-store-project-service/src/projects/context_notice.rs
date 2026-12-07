use checklist_store_projects::Fault;
use checklist_store_projects::context::{applicable_decisions, pins};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;

const BATCH_SIZE: i64 = 32;

/// The immutable context delta. A brief change targets every eligible ticket.
#[derive(Deserialize, Serialize)]
pub struct ContextNotice {
    previous_id: String,
    next_pins: Option<Value>,
}

impl ContextNotice {
    pub(super) fn new(previous_id: String, next_pins: Option<Value>) -> Self {
        Self {
            previous_id,
            next_pins,
        }
    }

    pub fn id(&self) -> &str {
        &self.previous_id
    }

    /// The project's work lock covers both the cutoff and the settings commit.
    pub async fn cutoff(db: &mut PgConnection, project: &str) -> Result<Option<i64>, Fault> {
        Ok(sqlx::query_scalar(
            "SELECT storage_order FROM checklist.tickets
             WHERE project_id=$1 AND NOT archived AND NOT trashed AND NOT purged
             ORDER BY storage_order DESC LIMIT 1",
        )
        .bind(project)
        .fetch_optional(db)
        .await?)
    }

    /// Return targets and the last examined row, including pages with no targets.
    pub async fn batch(
        &self,
        db: &mut PgConnection,
        project: &str,
        after: i64,
        cutoff: i64,
    ) -> Result<(Vec<String>, Option<i64>), Fault> {
        let page = ticket_page(db, project, after, cutoff, self.next_pins.is_some()).await?;
        let checkpoint = page.last().map(|row| row.storage_order);
        let targets = match &self.next_pins {
            Some(next) => self.pin_targets(db, project, page, next).await?,
            None => page
                .into_iter()
                .filter(|row| row.active)
                .map(|row| row.id)
                .collect(),
        };
        Ok((targets, checkpoint))
    }

    async fn pin_targets(
        &self,
        db: &mut PgConnection,
        project: &str,
        page: Vec<TicketScope>,
        next: &Value,
    ) -> Result<Vec<String>, Fault> {
        let previous: Value = sqlx::query_scalar(
            "SELECT details::jsonb FROM checklist.project_revisions
             WHERE project_id=$1 AND id=$2 AND family='project_context_revision'",
        )
        .bind(project)
        .bind(&self.previous_id)
        .fetch_one(db)
        .await?;
        let previous = pins(&previous)?;
        let next = next
            .as_array()
            .ok_or(checklist_store_core::Error::Conflict)?;
        let mut targets = Vec::new();
        for row in page.into_iter().filter(|row| row.active) {
            let before = applicable_decisions(previous, &row.kind, &row.tags)?;
            let after = applicable_decisions(next, &row.kind, &row.tags)?;
            targets.extend((before != after).then_some(row.id));
        }
        Ok(targets)
    }
}

#[derive(sqlx::FromRow)]
struct TicketScope {
    storage_order: i64,
    id: String,
    kind: String,
    tags: sqlx::types::Json<Vec<Value>>,
    active: bool,
}

async fn ticket_page(
    db: &mut PgConnection,
    project: &str,
    after: i64,
    cutoff: i64,
    need_tags: bool,
) -> Result<Vec<TicketScope>, sqlx::Error> {
    sqlx::query_as(
        "WITH page AS MATERIALIZED (
            SELECT id,kind,storage_order,status_id FROM checklist.tickets
            WHERE project_id=$1 AND NOT archived AND NOT trashed AND NOT purged
              AND storage_order>$2 AND storage_order<=$3
            ORDER BY storage_order LIMIT $5
         )
         SELECT t.storage_order,t.id::text,COALESCE(t.kind,'work') AS kind,
                COALESCE(s.category='active',false) AS active,
                CASE WHEN $4 AND s.category='active' THEN to_jsonb(ARRAY(
                    SELECT x.tag_id::text FROM checklist.ticket_tags x
                    WHERE x.project_id=$1 AND x.ticket_id=t.id
                )) ELSE '[]'::jsonb END AS tags
         FROM page t LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=($1,t.status_id)
         ORDER BY t.storage_order",
    )
    .bind(project)
    .bind(after)
    .bind(cutoff)
    .bind(need_tags)
    .bind(BATCH_SIZE)
    .fetch_all(db)
    .await
}
