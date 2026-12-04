mod policy_acknowledge;
mod policy_apply;

use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::compatibility_policy::preview_policy;
use checklist_store_projects::{self as projects, Actor, Fault};
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(Clone)]
pub struct CompatibilityWrite {
    pub project: String,
    pub method: &'static str,
    pub args: Value,
    pub actor: Actor,
    pub store: checklist_store_core::Identity,
    pub epoch: i64,
    pub role: &'static str,
}

impl CompatibilityWrite {
    pub async fn apply(
        &self,
        db: &mut PgConnection,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        let mut events = Vec::new();
        let outcome = match self.change(db, &mut events).await {
            Ok(data) => Terminal::Success(ReceiptBody::Inline(data)),
            Err(Fault::Rule(code, details)) => Terminal::Failure {
                code: code.to_owned(),
                body: Some(ReceiptBody::Inline(details)),
            },
            Err(Fault::Store(error)) => return Err(error),
        };
        let mut work = TransactionWork::new(CommandOutcome::Complete(outcome));
        work.events = events;
        Ok(work)
    }

    async fn change(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<checklist_store_events::EventDraft>,
    ) -> Result<Value, Fault> {
        let project = &self.project;
        let fields: &[&str] = match self.method {
            "session_update" => &["state", "observation", "expected_revision"],
            "policy_propose" => &["policy", "mode"],
            "policy_apply" => &[
                "policy",
                "mode",
                "proposal_id",
                "digest",
                "reason",
                "expected_revision",
            ],
            "policy_acknowledge" => &[
                "attempt_id",
                "claim_token",
                "task_id",
                "reason",
                "expected_revision",
            ],
            "project_icon_clear" => &["expected_revision"],
            _ => return Err(Fault::code("NOT_FOUND")),
        };
        if self
            .args
            .as_object()
            .is_none_or(|args| !args.keys().all(|key| fields.contains(&key.as_str())))
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let current = projects::project(db, project).await?;
        if current["archived"] == true {
            return Err(Fault::code("PROJECT_ARCHIVED"));
        }
        match self.method {
            "session_update" => self.update_session(db, events).await,
            "policy_propose" => self.propose_policy(db, &current, events).await,
            "policy_apply" => self.apply_policy(db, &current, events).await,
            "policy_acknowledge" => self.acknowledge_policy(db, events).await,
            "project_icon_clear" => self.clear_icon(db, &current, events).await,
            _ => Err(Fault::code("NOT_FOUND")),
        }
    }

    async fn update_session(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<checklist_store_events::EventDraft>,
    ) -> Result<Value, Fault> {
        let args = &self.args;
        let session = &self.actor.issuer;
        if args.get("state").is_some()
            && !matches!(args["state"].as_str(), Some("active" | "connected"))
        {
            return Err(Fault::code("FORBIDDEN"));
        }
        let observation = args
            .get("observation")
            .map(|value| {
                let bytes = serde_json::to_vec(value).map_err(|_| Error::InvalidInput)?;
                if !matches!(value, Value::Object(_) | Value::String(_)) || bytes.len() > 8192 {
                    return Err(Error::InvalidInput);
                }
                Ok(value)
            })
            .transpose()?;
        let revision = args["expected_revision"]
            .as_i64()
            .filter(|r| *r > 0)
            .ok_or(Error::InvalidInput)?;
        let data: Option<Value> = sqlx::query_scalar(
            "UPDATE checklist.sessions s SET revision=s.revision+1,last_seen=statement_timestamp(),
                 details=s.details || jsonb_strip_nulls(jsonb_build_object('observation',$5::jsonb))
             FROM checklist.session_projects sp
             WHERE s.id=$1 AND s.revision=$2 AND s.authorization_generation=$3
               AND s.state='active' AND s.ended_at IS NULL AND sp.project_id=$4
               AND sp.session_id=s.id AND sp.generation=$3 AND sp.status='active'
             RETURNING jsonb_strip_nulls(jsonb_build_object('id',s.id,'project_id',sp.project_id,
               'revision',s.revision,'label',s.details->>'label','provider',s.provider,
               'state',s.state,'last_seen',s.last_seen,'authorization_generation',s.authorization_generation::text))",
        ).bind(session).bind(revision).bind(self.actor.generation).bind(&self.project)
            .bind(observation).fetch_optional(db).await?;
        let data = data.ok_or_else(|| Fault::code("REVISION_CONFLICT"))?;
        events.push(self.actor.event(
            &self.project,
            (session, "session"),
            "session_updated",
            revision + 1,
            json!({}),
        ));
        Ok(data)
    }

    async fn propose_policy(
        &self,
        db: &mut PgConnection,
        current: &Value,
        events: &mut Vec<checklist_store_events::EventDraft>,
    ) -> Result<Value, Fault> {
        let mut preview = preview_policy(db, &self.project, current, &self.args).await?;
        let id = projects::new_id();
        preview["id"] = json!(id);
        preview["revision"] = json!(1);
        preview["state"] = json!("proposed");
        preview["proposed_by"] = json!(self.actor.principal);
        let saved = sqlx::query_scalar(
            "INSERT INTO checklist.workflow_records
                 (id,project_id,family,revision,state,actor,created_at,details)
             VALUES ($1,$2,'policy_proposal',1,'proposed',$3,statement_timestamp(),$4)
             RETURNING details || jsonb_build_object('created_at',created_at)",
        )
        .bind(&id)
        .bind(&self.project)
        .bind(&self.actor.principal)
        .bind(preview)
        .fetch_one(db)
        .await?;
        events.push(self.actor.event(
            &self.project,
            (&id, "policy_proposal"),
            "policy_proposed",
            1,
            json!({"project_revision":current["revision"]}),
        ));
        Ok(saved)
    }

    async fn clear_icon(
        &self,
        db: &mut PgConnection,
        current: &Value,
        events: &mut Vec<checklist_store_events::EventDraft>,
    ) -> Result<Value, Fault> {
        if self.actor.proof.is_none() && current["policy"]["agent_rule_changes"] != "allowed" {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        let revision = current["revision"].as_i64().ok_or(Error::Conflict)?;
        projects::revision(&self.args, revision)?;
        projects::compatibility_policy::retire_icon_reference(db, &self.project).await?;
        sqlx::query(
            "UPDATE checklist.projects SET revision=revision+1,updated_at=statement_timestamp(),
               details=details-'icon_path'-'icon_asset' WHERE id=$1",
        )
        .bind(&self.project)
        .execute(&mut *db)
        .await?;
        events.push(self.actor.event(
            &self.project,
            (&self.project, "project"),
            "project_icon_cleared",
            revision + 1,
            json!({}),
        ));
        Ok(projects::project(db, &self.project).await?)
    }
}
