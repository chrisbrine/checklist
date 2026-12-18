use super::{Actor, CommandResult, Fault, ReadState, id, new_id, revision, string};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_cursors::{open_page, seal_page};
use checklist_store_events::{EPIC_DELETED, EventDraft};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Instant;

macro_rules! sql_epic { () => { "SELECT details || jsonb_strip_nulls(jsonb_build_object('id',id,'project_id',project_id,
    'key',key,'revision',revision,'name',name,'archived',archived,'kind','epic','created_at',created_at,'updated_at',updated_at))
    FROM checklist.epics" }; }

pub async fn get(db: &mut PgConnection, p: &str, id: &str) -> Result<Value, Error> {
    sqlx::query_scalar(concat!(sql_epic!(), " WHERE project_id=$1 AND id=$2"))
        .bind(p)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

async fn projection(db: &mut PgConnection, p: &str, mut epic: Value) -> Result<Value, Error> {
    let id = epic["id"].as_str().ok_or(Error::Conflict)?;
    let members: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('task_id',id,
        'joined_at',COALESCE(details->>'epic_joined_at',created_at::text)) FROM checklist.tickets
        WHERE project_id=$1 AND epic_id=$2 AND NOT purged ORDER BY storage_order LIMIT 10001",
    )
    .bind(p)
    .bind(id)
    .fetch_all(db)
    .await?;
    if members.len() > 10000 {
        return Err(Error::Conflict);
    }
    epic["task_ids"] = json!(members.iter().map(|v| &v["task_id"]).collect::<Vec<_>>());
    epic["members"] = json!(members);
    Ok(epic)
}

pub async fn record_membership(db: &mut PgConnection, p: &str, epic: &str) -> Result<i64, Error> {
    sqlx::query_scalar("UPDATE checklist.epics SET details=details || '{\"has_held_ticket\":true}',
        revision=revision+1,updated_at=statement_timestamp() WHERE project_id=$1 AND id=$2 RETURNING revision::bigint")
        .bind(p).bind(epic).fetch_optional(db).await?.ok_or(Error::NotFound)
}

mod catalog;
mod delete;
mod membership;
mod page;
mod write;
pub use delete::{delete, proof_budget_spent};
pub use membership::membership;
pub use page::list;
pub use write::write;
