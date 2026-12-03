//! Existing command attribution and the events produced by a message write.
use checklist_store_admission::TransactionWork;
use checklist_store_events::EventDraft;
use checklist_store_projects::Fault;
use checklist_store_routing::routing;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

/// Attribution from the admitted command. The owner proof, when present,
/// comes from the verified owner path and must already exist in storage.
#[derive(Clone)]
pub struct Actor {
    pub principal: String,
    pub session: Option<String>,
    pub generation: Option<i64>,
    pub proof: Option<Uuid>,
    pub grant: Option<routing::ReplyGrant>,
    pub kind: &'static str,
}

impl Actor {
    pub fn system() -> Self {
        Self {
            principal: "system".into(),
            session: None,
            generation: None,
            proof: None,
            grant: None,
            kind: "system",
        }
    }

    pub fn origin(&self) -> &'static str {
        match self.kind {
            "owner" => "owner_verified",
            "worker" => "agent",
            _ => "system",
        }
    }

    pub fn worker(&self) -> Result<(&str, i64), Fault> {
        self.session
            .as_deref()
            .zip(self.generation)
            .ok_or_else(|| Fault::code("FORBIDDEN"))
    }

    pub fn event(
        &self,
        project: &str,
        entity: &str,
        draft: (&str, &str, i64),
        payload: Value,
    ) -> EventDraft {
        let (kind, family, revision) = draft;
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(project.into()),
            entity_id: Some(entity.into()),
            actor: self.principal.clone(),
            kind: kind.into(),
            entity_kind: Some(family.into()),
            entity_revision: Some(revision),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: self.proof,
            payload,
        }
    }
}

pub struct Write<'a> {
    pub project: &'a str,
    pub actor: Actor,
    pub events: Vec<EventDraft>,
}

impl Write<'_> {
    pub fn emit(&mut self, entity: &str, kind: &str, family: &str, revision: i64, payload: Value) {
        self.events.push(
            self.actor
                .event(self.project, entity, (kind, family, revision), payload),
        );
    }

    pub fn done<T>(self, outcome: T) -> TransactionWork<T> {
        let mut work = TransactionWork::new(outcome);
        work.events = self.events;
        work
    }

    pub async fn settings_edit(&self, db: &mut PgConnection) -> Result<(), Fault> {
        let allowed: bool = sqlx::query_scalar(
            "SELECT agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1 FOR SHARE",
        )
        .bind(self.project)
        .fetch_one(db)
        .await?;
        if self.actor.proof.is_some() || allowed {
            Ok(())
        } else {
            Err(Fault::code("FORBIDDEN"))
        }
    }
}
