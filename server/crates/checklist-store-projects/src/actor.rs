use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

pub struct ReadState<'a> {
    pub owner: bool,
    pub grants: &'a [(String, i64)],
    pub workspace_project: Option<&'a str>,
    pub binding: Value,
    pub key: &'a [u8],
}

#[derive(Clone)]
pub struct Actor {
    pub principal: String,
    pub issuer: String,
    pub generation: i64,
    pub key_version: i32,
    pub proof: Option<Uuid>,
    pub command_id: String,
}

impl Actor {
    pub fn origin(&self) -> &'static str {
        if self.proof.is_some() {
            "human_ui"
        } else {
            "agent"
        }
    }

    pub async fn display(&self, db: &mut PgConnection, project: &str) -> Result<String, Error> {
        if self.proof.is_some() {
            return Ok("You".into());
        }
        let label: Option<String> = sqlx::query_scalar(
            "SELECT COALESCE(s.details->>'label','Worker')
             FROM checklist.sessions s JOIN checklist.session_projects p ON p.session_id=s.id
             WHERE s.id=$1 AND p.project_id=$2",
        )
        .bind(&self.issuer)
        .bind(project)
        .fetch_optional(db)
        .await?;
        Ok(label.unwrap_or_else(|| "Worker".into()))
    }

    pub fn event(
        &self,
        project: &str,
        entity: (&str, &str),
        kind: &str,
        rev: i64,
        data: Value,
    ) -> EventDraft {
        let (entity, family) = entity;
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(project.to_owned()),
            entity_id: Some(entity.to_owned()),
            actor: self.principal.clone(),
            kind: kind.to_owned(),
            entity_kind: Some(family.to_owned()),
            entity_revision: Some(rev),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: self.proof,
            payload: data,
        }
    }
}
