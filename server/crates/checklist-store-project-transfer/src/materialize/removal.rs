use std::collections::BTreeSet;

use checklist_domain::{project_transfer::Bundle, projects::status_category};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;

pub async fn blockers(
    db: &mut PgConnection,
    project: &str,
    bundle: &Bundle,
    epic: Option<&str>,
) -> Result<Vec<String>, Error> {
    let mut blockers = bundle.blockers.clone();
    let tasks: Vec<_> = bundle
        .entries
        .iter()
        .filter(|entry| entry.family == "task")
        .collect();
    let groups: BTreeSet<_> = bundle
        .entries
        .iter()
        .filter(|entry| {
            entry.family == "group"
                && entry.payload["kind"] == "epic"
                && entry.payload["archived"] != true
        })
        .map(|entry| entry.id.as_str())
        .collect();
    let valid_epic = match epic {
        Some(id) if !tasks.is_empty() => sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.epics WHERE project_id=$1 AND id=$2 AND NOT archived)",
        ).bind(project).bind(id).fetch_one(db).await?,
        _ => false,
    };
    if epic.is_some() && !tasks.is_empty() && !valid_epic {
        blockers.push("destination_epic_unavailable".into());
    }
    for entry in tasks {
        match entry.payload["epic_id"].as_str() {
            Some(id)
                if groups.contains(id)
                    || valid_epic
                        && !bundle
                            .entries
                            .iter()
                            .any(|row| row.family == "group" && row.id == id) => {}
            None if valid_epic => {}
            _ => blockers.push(format!("epic_required:{}", entry.id)),
        }
    }
    for entry in bundle
        .entries
        .iter()
        .filter(|entry| entry.family == "status")
    {
        if !entry.payload["category"]
            .as_str()
            .is_some_and(status_category)
        {
            blockers.push(format!("unsupported_status_category:{}", entry.id));
        }
    }
    Ok(blockers)
}

pub async fn remove(db: &mut PgConnection, project: &str, created: &Value) -> Result<(), Error> {
    for table in [
        "triage_memberships",
        "relations",
        "attachments",
        "workflow_records",
        "tickets",
        "epics",
        "triages",
        "statuses",
        "tags",
    ] {
        let Some(ids) = created.get(table) else {
            continue;
        };
        let ids: Vec<String> = serde_json::from_value(ids.clone()).map_err(|_| Error::Conflict)?;
        let sql = sqlx::AssertSqlSafe(format!(
            "DELETE FROM checklist.{table} WHERE project_id=$1 AND id=ANY($2)"
        ));
        sqlx::query(sql)
            .bind(project)
            .bind(ids)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}
