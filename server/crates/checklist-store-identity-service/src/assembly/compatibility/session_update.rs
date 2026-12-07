use super::CompatibilityWrite;
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::{Fault, id};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

impl CompatibilityWrite {
    pub(super) async fn update_session(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<EventDraft>,
    ) -> Result<Value, Fault> {
        let args = &self.args;
        let session = &self.actor.issuer;
        if args.get("state").is_some()
            && !matches!(args["state"].as_str(), Some("active" | "connected"))
        {
            return Err(Fault::code("FORBIDDEN"));
        }
        let observation = observation(args.get("observation"))?;
        let revision = args["expected_revision"]
            .as_i64()
            .filter(|revision| *revision > 0)
            .ok_or(Error::InvalidInput)?;
        let roles = role_changes(args.get("roles"))?;
        let (data, refused): (Option<Value>, bool) =
            sqlx::query_as(include_str!("session_update.sql"))
                .bind(session)
                .bind(revision)
                .bind(self.actor.generation)
                .bind(&self.project)
                .bind(observation)
                .bind(roles)
                .bind(self.store.incarnation)
                .bind(self.epoch)
                .bind(&self.actor.principal)
                .fetch_one(db)
                .await?;
        if refused {
            return Err(Fault::code("FORBIDDEN"));
        }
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
}

fn observation(value: Option<&Value>) -> Result<Option<&Value>, Error> {
    let Some(value) = value else { return Ok(None) };
    let bytes = serde_json::to_vec(value).map_err(|_| Error::InvalidInput)?;
    if !matches!(value, Value::Object(_) | Value::String(_)) || bytes.len() > 8192 {
        return Err(Error::InvalidInput);
    }
    Ok(Some(value))
}

fn role_changes(value: Option<&Value>) -> Result<Value, Fault> {
    let Some(value) = value else {
        return Ok(json!([]));
    };
    let entries = value.as_array().ok_or(Error::InvalidInput)?;
    let mut changes = BTreeMap::new();
    for entry in entries {
        let (kind, target) = role_target(entry)?;
        changes.insert((kind, target), role_change(entry, kind, target)?);
    }
    Ok(Value::Array(changes.into_values().collect()))
}

fn role_target(entry: &Value) -> Result<(&'static str, Option<&str>), Fault> {
    let fields = entry.as_object().ok_or(Error::InvalidInput)?;
    let allowed = ["ticket_id", "triage_id", "role", "note"];
    if !fields.keys().all(|key| allowed.contains(&key.as_str())) {
        return Err(Error::InvalidInput.into());
    }
    match (fields.get("ticket_id"), fields.get("triage_id")) {
        (Some(ticket), None) => Ok(("ticket", Some(id(ticket)?))),
        (None, Some(triage)) => Ok(("triage", Some(id(triage)?))),
        (None, None) => Ok(("session", None)),
        (Some(_), Some(_)) => Err(Error::InvalidInput.into()),
    }
}

fn role_change(entry: &Value, kind: &str, target: Option<&str>) -> Result<Value, Error> {
    let role = entry.get("role").ok_or(Error::InvalidInput)?;
    let note = &entry["note"];
    if !role.is_null()
        && !matches!(
            role.as_str(),
            Some("orchestrator" | "implementer" | "reviewer" | "tester" | "planner" | "other")
        )
    {
        return Err(Error::InvalidInput);
    }
    if !note.is_null()
        && note
            .as_str()
            .is_none_or(|note| note.contains('\0') || note.chars().count() > 120)
    {
        return Err(Error::InvalidInput);
    }
    Ok(json!({"kind":kind,"target":target,"role":role,"note":note}))
}
