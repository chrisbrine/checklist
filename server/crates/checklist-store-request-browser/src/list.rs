use super::*;

const LIST: &str = concat!(
    include_str!("search.sql"),
    include_str!("summary.sql"),
    " AS row ",
    include_str!("joins.sql"),
    include_str!("match.sql"),
    include_str!("../../checklist-store-core/src/readable_request.sql"),
    include_str!("text.sql"),
    include_str!("../../checklist-store-core/src/owner_visible_message.sql"),
    " AND ",
    include_str!("../../checklist-store-core/src/browser_history_message.sql"),
    include_str!("end.sql")
);

impl Access<'_> {
    pub async fn list(
        &self,
        db: &mut PgConnection,
        ids: &[&str],
        query: &ReadQuery,
        offset: i64,
        fetch: i64,
    ) -> Result<Section, Error> {
        type List = (String, String, String, sqlx::types::Json<Vec<Value>>);
        let (open, snoozed, answered, rows): List = sqlx::query_as(LIST)
            .bind(ids)
            .bind(query.get("text").unwrap_or_default())
            .bind(query.get("owner_inbox_status").unwrap_or("open"))
            .bind(fetch)
            .bind(offset)
            .bind(self.owner)
            .bind(&self.tickets)
            .bind(&self.agents)
            .bind(&self.files)
            .fetch_one(db)
            .await?;
        let rows = rows
            .0
            .into_iter()
            .map(|row| {
                let summary: RequestSummary =
                    serde_json::from_value(row).map_err(|_| Error::Conflict)?;
                serde_json::to_value(summary).map_err(|_| Error::Conflict)
            })
            .collect::<Result<_, _>>()?;
        Ok(Section {
            rows,
            meta: json!({"open_count":open,"snoozed_count":snoozed,"answered_count":answered}),
        })
    }
}
