use super::{CONTEXT, Fault, Record, array, canonical::signature, get_record};
use crate::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) struct ProjectContext {
    pub(crate) revision: i64,
    pub(crate) body: Value,
    pub(crate) digest: String,
    pub(crate) prior: Option<Record>,
}

impl ProjectContext {
    pub(crate) async fn read(db: &mut PgConnection, project: &str) -> Result<Self, Fault> {
        let (revision, details): (i64, Value) = sqlx::query_as(
            "SELECT revision::bigint,details::jsonb FROM checklist.projects WHERE id=$1",
        )
        .bind(project)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
        let pins: Vec<_> = array(&details["pinned_decisions"])
            .iter()
            .filter(|pin| {
                pin["origin"] == "human_ui"
                    && array(&pin["task_kinds"]).is_empty()
                    && array(&pin["tag_ids"]).is_empty()
            })
            .collect();
        let body = json!({"brief":details["brief"].as_str().unwrap_or_default(),
            "brief_revision":details["brief_revision"].as_u64().unwrap_or_default(),
            "pinned_decisions":pins});
        let digest = signature(&body);
        let latest: Option<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.media_records
             WHERE project_id=$1 AND family='media_review_context' AND details->>'kind'='project_approval'
             ORDER BY storage_order DESC LIMIT 1",
        )
        .bind(project)
        .fetch_optional(&mut *db)
        .await?;
        let prior = match latest {
            Some(id) => Some(get_record(db, project, CONTEXT, &id).await?),
            None => None,
        };
        Ok(Self {
            revision,
            body,
            digest,
            prior,
        })
    }

    pub(crate) fn approval_required(&self) -> bool {
        match &self.prior {
            Some(prior) => prior.body["signature"] != self.digest,
            None => self.body["brief"] != "" || !array(&self.body["pinned_decisions"]).is_empty(),
        }
    }

    pub(crate) fn approval_target(&self, project: &str) -> Value {
        json!({"id":self.target_id(),"project_id":project,"project_revision":self.revision,
            "sha256":self.digest,"body":display(&self.body)})
    }

    pub(crate) fn target_id(&self) -> String {
        format!("project-context-{}", self.revision)
    }
}

pub(super) fn display(body: &Value) -> String {
    serde_json::to_string_pretty(body).expect("JSON value is serializable")
}
