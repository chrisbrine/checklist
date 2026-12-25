mod approval;
mod manifest;
mod reconciliation;
mod refresh;
use super::{
    Admission, Fault, Method, Record, array, get, item, media, new_record, observe, round, rule,
    string,
};
use checklist_domain::media_decisions::{entity, text};
use checklist_store_media_authoring::project_context::ProjectContext;
pub use manifest::build_manifest;
use refresh::refresh_manifest;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

const RECONCILIATION: &str = "media_context_reconciliation";
const MAX_CONTEXT_ROUNDS: i64 = 4096;

pub async fn apply(
    db: &mut PgConnection,
    project: &str,
    method: Method,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    if method == Method::ContextApprove {
        approval::approve(db, project, args, auth).await
    } else {
        reconciliation::reconcile(db, project, args, auth).await
    }
}

fn covers(source: &Value, round: &Record, item: Option<&str>) -> bool {
    (!source["type_id"].is_string() || source["type_id"] == round.body["type_id"])
        && (!source["round_id"].is_string() || source["round_id"] == round.id())
        && item.is_none_or(|item| {
            array(&source["item_ids"]).is_empty()
                || array(&source["item_ids"]).iter().any(|id| id == item)
        })
}
