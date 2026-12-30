use std::collections::BTreeSet;

use checklist_domain::{
    project_transfer::{Entry, status_signature, string, strings},
    tickets::closing,
};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

use super::{Keys, Mapper, StatusInput, TaskImport, Taxonomy, copy_text, id};

impl Mapper<'_> {
    pub(super) async fn task(
        &mut self,
        db: &mut PgConnection,
        entry: &Entry,
        taxonomy: &mut Taxonomy,
        keys: &mut Keys,
        scope: TaskImport<'_>,
    ) -> Result<(), Fault> {
        let TaskImport { epic, actor } = scope;
        let raw = &entry.payload;
        let task = self.rows["task"][entry.id.as_str()].clone();
        let source_epic = raw["epic_id"]
            .as_str()
            .and_then(|source| self.lookup("group", source));
        let group = source_epic
            .or(epic)
            .ok_or_else(|| Fault::code("EPIC_REQUIRED"))?
            .to_owned();
        let (status, tags) = self.resolve_task_taxonomy(db, raw, taxonomy).await?;
        let title = string(&raw["title"], 400).unwrap_or(&entry.id);
        let brief = string(&raw["brief"], 65_536).or_else(|| string(&raw["detail"], 65_536));
        let kind = raw["kind"]
            .as_str()
            .filter(|kind| matches!(*kind, "work" | "bug" | "asset" | "playtest" | "question"))
            .unwrap_or("work");
        let key = keys.next(db, self.project, "tickets").await?;
        let category = taxonomy.category.get(&status).ok_or(Error::Conflict)?;
        let mut details = self.origin();
        let acceptance = raw["acceptance"]
            .as_array()
            .filter(|entries| {
                entries.len() <= 100 && entries.iter().all(|entry| string(entry, 4_000).is_some())
            })
            .filter(|entries| {
                serde_json::to_vec(entries).is_ok_and(|bytes| bytes.len() < 64 * 1024)
            });
        details["acceptance"] = json!(acceptance.map(Vec::as_slice).unwrap_or_default());
        details["acceptance_revision"] = json!(1);
        details["created_by"] = json!(actor);
        details["source_id"] = json!(entry.id);
        details["tag_ids"] = json!(tags);
        details["historical_unverified"] = json!(true);
        copy_text(&mut details, raw, &["note", "state"], 16_384);
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,readiness,priority,created_at,updated_at,
              archived,closed_at,close_activity_at,details)
             VALUES($1,$2,$3,1,$4,$5,$6,$7,$8,'draft','normal',statement_timestamp(),statement_timestamp(),
              $9,CASE WHEN $10 THEN statement_timestamp() END,CASE WHEN $10 THEN statement_timestamp() END,$11)"
        )
        .bind(self.project).bind(&task).bind(key).bind(group).bind(status).bind(title).bind(brief)
        .bind(kind).bind(raw["archived"] == true).bind(closing(category)).bind(details).execute(&mut *db).await?;
        let tags: Vec<_> = tags.into_iter().collect();
        sqlx::query("INSERT INTO checklist.ticket_tags(project_id,ticket_id,tag_id) SELECT $1,$2,unnest($3::text[])")
            .bind(self.project).bind(&task).bind(tags).execute(&mut *db).await?;
        let aliases: BTreeSet<_> = std::iter::once(string(&raw["key"], 4_000).unwrap_or(&entry.id))
            .chain(strings(&raw["aliases"]))
            .collect();
        for alias in aliases {
            self.alias(db, &task, alias, "active").await?;
        }
        self.record("tickets", task);
        Ok(())
    }

    async fn resolve_task_taxonomy(
        &mut self,
        db: &mut PgConnection,
        raw: &Value,
        taxonomy: &mut Taxonomy,
    ) -> Result<(String, BTreeSet<String>), Fault> {
        let mut made = Vec::new();
        let status = match self.mapped("status", &raw["status_id"]) {
            Some(status) => status.to_owned(),
            None => {
                self.resolve_fallback_status(db, raw, taxonomy, &mut made)
                    .await?
            }
        };
        let mut tags: BTreeSet<String> = strings(&raw["tag_ids"])
            .filter_map(|tag| self.lookup("tag", tag).map(str::to_owned))
            .collect();
        for name in strings(&raw["tags"]) {
            tags.insert(
                self.resolve_fallback_tag(db, name, taxonomy, &mut made)
                    .await?,
            );
        }
        for (table, id) in made {
            self.record(table, id);
        }
        Ok((status, tags))
    }

    async fn resolve_fallback_status(
        &self,
        db: &mut PgConnection,
        raw: &Value,
        taxonomy: &mut Taxonomy,
        made: &mut Vec<(&'static str, String)>,
    ) -> Result<String, Fault> {
        let signature = status_signature(raw);
        if let Some(status) = taxonomy.fallback_status.get(&signature) {
            return Ok(status.clone());
        }
        let category = match raw["state"].as_str() {
            Some("done") => "done",
            Some("canceled" | "cancelled" | "split") => "canceled",
            Some("parked" | "later" | "blocked" | "you") => "parked",
            _ => "queued",
        };
        let status = id();
        taxonomy
            .status(
                db,
                self.project,
                StatusInput {
                    id: &status,
                    name: &format!("Imported {signature}"),
                    category,
                    raw: &json!({"sort_order":999}),
                },
            )
            .await?;
        taxonomy.fallback_status.insert(signature, status.clone());
        made.push(("statuses", status.clone()));
        Ok(status)
    }

    async fn resolve_fallback_tag(
        &self,
        db: &mut PgConnection,
        name: &str,
        taxonomy: &mut Taxonomy,
        made: &mut Vec<(&'static str, String)>,
    ) -> Result<String, Fault> {
        if let Some(tag) = taxonomy.fallback_tag.get(name) {
            return Ok(tag.clone());
        }
        let tag = id();
        taxonomy
            .tag(db, self.project, &tag, name, &Value::Null)
            .await?;
        taxonomy.fallback_tag.insert(name.into(), tag.clone());
        made.push(("tags", tag.clone()));
        Ok(tag)
    }
}
