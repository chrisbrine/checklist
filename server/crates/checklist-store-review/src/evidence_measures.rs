use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

const MAX_SNAPSHOTS: usize = 100;
const MAX_BYTES: usize = 64 * 1024;

#[derive(sqlx::FromRow)]
struct Snapshot {
    data: Value,
    is_current: bool,
}

pub(super) async fn read(db: &mut PgConnection, project: &str, task: &str) -> Result<Value, ReadError> {
    let rows = sqlx::query_as(include_str!("evidence_measures.sql"))
        .bind(project)
        .bind(task)
        .bind(MAX_SNAPSHOTS as i64 + 1)
        .fetch_all(db)
        .await?;
    Ok(project_snapshots(rows))
}

fn project_snapshots(rows: Vec<Snapshot>) -> Value {
    let mut snapshots = Vec::new();
    let mut warnings = Vec::new();
    let mut truncated = rows.len() > MAX_SNAPSHOTS;
    let mut remaining = MAX_BYTES;
    let notices = rows
        .iter()
        .take(MAX_SNAPSHOTS)
        .filter(|row| row.is_current)
        .flat_map(|row| over_budget(&row.data));
    for notice in notices {
        if !push_within_budget(&mut warnings, notice, &mut remaining) {
            truncated = true;
            break;
        }
    }
    for row in rows.into_iter().take(MAX_SNAPSHOTS) {
        if !push_within_budget(&mut snapshots, row.data, &mut remaining) {
            truncated = true;
            break;
        }
    }
    json!({"snapshots":snapshots,"warnings":warnings,"truncated":truncated,"advisory_only":true})
}

fn push_within_budget(output: &mut Vec<Value>, value: Value, remaining: &mut usize) -> bool {
    let bytes = value.to_string().len() + 1;
    if bytes > *remaining {
        return false;
    }
    *remaining -= bytes;
    output.push(value);
    true
}

fn over_budget(snapshot: &Value) -> impl Iterator<Item = Value> {
    snapshot["measures"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|measure| {
            let after = measure["after"].as_f64()?;
            let limit = measure["limit"].as_f64()?;
            (after > limit).then(|| {
                json!({
                    "name":measure["name"],"unit":measure["unit"],"after":measure["after"],
                    "limit":measure["limit"],"source_id":snapshot["source_id"],
                    "manifest_id":snapshot["manifest_id"]
                })
            })
        })
}

#[cfg(test)]
mod tests;
