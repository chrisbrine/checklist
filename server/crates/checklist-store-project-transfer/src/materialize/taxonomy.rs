use std::collections::BTreeMap;

use checklist_domain::project_transfer::{Entry, string};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Taxonomy {
    pub(super) category: BTreeMap<String, String>,
    pub(super) fallback_status: BTreeMap<String, String>,
    pub(super) fallback_tag: BTreeMap<String, String>,
}

pub(super) struct StatusInput<'a> {
    pub(super) id: &'a str,
    pub(super) name: &'a str,
    pub(super) category: &'a str,
    pub(super) raw: &'a Value,
}

impl Taxonomy {
    pub(super) async fn status(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        input: StatusInput<'_>,
    ) -> Result<(), Fault> {
        let StatusInput {
            id,
            name,
            category,
            raw,
        } = input;
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,color,sort_order,updated_at)
             VALUES($1,$2,1,$3,$4,$5,$6,statement_timestamp())",
        ).bind(project).bind(id).bind(name).bind(category).bind(string(&raw["color"],100))
            .bind(raw["sort_order"].as_i64().unwrap_or_default()).execute(db).await?;
        self.category.insert(id.into(), category.into());
        Ok(())
    }

    pub(super) async fn tag(
        &self,
        db: &mut PgConnection,
        project: &str,
        id: &str,
        name: &str,
        raw: &Value,
    ) -> Result<(), Fault> {
        sqlx::query(
            "INSERT INTO checklist.tags(project_id,id,revision,name,color,sort_order)
             VALUES($1,$2,1,$3,$4,$5)",
        )
        .bind(project)
        .bind(id)
        .bind(name)
        .bind(string(&raw["color"], 100))
        .bind(raw["sort_order"].as_i64().unwrap_or_default())
        .execute(db)
        .await?;
        Ok(())
    }
}

pub(super) struct Keys {
    prefix: String,
    pub(super) ticket: i64,
    pub(super) epic: i64,
    pub(super) triage: i64,
}

impl Keys {
    pub(super) fn read(row: &Value) -> Result<Self, Error> {
        Ok(Self {
            prefix: row["key_prefix"].as_str().ok_or(Error::Conflict)?.into(),
            ticket: row["next_ticket_number"].as_i64().ok_or(Error::Conflict)?,
            epic: row["next_epic_number"].as_i64().ok_or(Error::Conflict)?,
            triage: row["next_triage_number"].as_i64().ok_or(Error::Conflict)?,
        })
    }

    pub(super) async fn next(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        table: &str,
    ) -> Result<String, Error> {
        let (number, marker) = match table {
            "tickets" => (&mut self.ticket, ""),
            "epics" => (&mut self.epic, "E"),
            "triages" => (&mut self.triage, "T"),
            _ => return Err(Error::InvalidInput),
        };
        let sql =
            format!("SELECT EXISTS(SELECT FROM checklist.{table} WHERE project_id=$1 AND key=$2)");
        for _ in 0..1_000 {
            let key = format!("{}-{marker}{number}", self.prefix);
            *number = number.checked_add(1).ok_or(Error::Conflict)?;
            if !sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(project)
                .bind(&key)
                .fetch_one(&mut *db)
                .await?
            {
                return Ok(key);
            }
        }
        Err(Error::Conflict)
    }
}

pub(super) fn label(entry: &Entry) -> &str {
    string(&entry.payload["name"], 400).unwrap_or("Imported")
}

pub(super) fn id() -> String {
    Uuid::new_v4().to_string()
}

pub(super) fn copy_text(details: &mut Value, raw: &Value, fields: &[&str], limit: usize) {
    for field in fields {
        if let Some(value) = string(&raw[*field], limit) {
            details[*field] = json!(value);
        }
    }
}
