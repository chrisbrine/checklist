use checklist_store_core::Error;
use checklist_store_projects::{Actor, Fault, id, string};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) fn starter_limits(kind: &str) -> &'static [(&'static str, usize)] {
    match kind {
        "bug" => &[
            ("reproduction", 16_000),
            ("expected", 4000),
            ("actual", 4000),
        ],
        "playtest" => &[("build", 500), ("platform", 200), ("clip", 2000)],
        _ => &[],
    }
}

pub(super) fn starter_fields(value: Option<&Value>, kind: &str) -> Result<Option<Value>, Fault> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let fields = value.as_object().ok_or(Error::InvalidInput)?;
    let mut kept = serde_json::Map::new();
    for (key, value) in fields {
        let limit = starter_limits(kind)
            .iter()
            .find_map(|(field, limit)| (*field == key).then_some(*limit))
            .ok_or(Error::InvalidInput)?;
        let text = string(value, limit, true)?;
        if !text.trim().is_empty() {
            kept.insert(key.clone(), value.clone());
        }
    }
    Ok((!kept.is_empty()).then_some(Value::Object(kept)))
}

pub(super) fn validate_kind(value: &str) -> Result<(), Fault> {
    matches!(value, "work" | "bug" | "asset" | "playtest" | "question")
        .then_some(())
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

pub(super) fn validate_priority(value: &str) -> Result<(), Fault> {
    matches!(value, "urgent" | "high" | "normal" | "low" | "none")
        .then_some(())
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

pub(super) async fn assignment<'a>(
    db: &mut PgConnection,
    p: &str,
    task_kind: &str,
    assignment: Option<&'a Value>,
) -> Result<(bool, Option<&'a str>), Fault> {
    let Some(value) = assignment else {
        return Ok((false, None));
    };
    let kind = value
        .as_str()
        .or(value["kind"].as_str())
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    let session = value.get("session_id").map(id).transpose()?;
    match kind {
        "human" if session.is_none() => Ok((true, None)),
        "unassigned" if session.is_none() => Ok((false, None)),
        "agent" if value.is_object() => agent_assignment(db, p, task_kind, value, session).await,
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

pub(super) async fn assignment_provenance<'a>(
    db: &mut PgConnection,
    p: &str,
    assignment: Option<&Value>,
    reason: Option<&'a Value>,
    actor: &Actor,
) -> Result<Option<(&'a str, Value)>, Fault> {
    if !assignment.is_some_and(|value| value["kind"] == "agent") {
        return Ok(None);
    }
    let reason = string(reason.ok_or(Error::InvalidInput)?, 2000, false)?;
    let (revision, at): (i64, String) = sqlx::query_as(
        "SELECT policy_revision::bigint,statement_timestamp()::text
        FROM checklist.projects WHERE id=$1",
    )
    .bind(p)
    .fetch_one(db)
    .await?;
    Ok(Some((
        reason,
        json!({"policy_revision":revision,"at":at,"actor":actor.principal,"origin":actor.origin()}),
    )))
}

pub(super) async fn validate_tags(
    db: &mut PgConnection,
    p: &str,
    value: Option<&Value>,
) -> Result<Vec<String>, Fault> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let tags = value
        .as_array()
        .filter(|t| t.len() <= 200)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    let mut seen = std::collections::HashSet::new();
    let mut ids = Vec::new();
    for tag in tags {
        let tag = id(tag)?;
        if seen.insert(tag) {
            ids.push(tag.to_owned());
        }
    }
    let existing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tags WHERE project_id=$1 AND id=ANY($2::text[])",
    )
    .bind(p)
    .bind(&ids)
    .fetch_one(db)
    .await?;
    if existing as usize != ids.len() {
        return Err(Fault::code("NOT_FOUND"));
    }
    Ok(ids)
}

pub(super) async fn replace_tags(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    tags: &[String],
) -> Result<(), Error> {
    sqlx::query("DELETE FROM checklist.ticket_tags WHERE project_id=$1 AND ticket_id=$2 AND NOT (tag_id=ANY($3::text[]))")
        .bind(p).bind(task).bind(tags).execute(&mut *db).await?;
    sqlx::query(
        "INSERT INTO checklist.ticket_tags(project_id,ticket_id,tag_id)
        SELECT $1,$2,unnest($3::text[]) ON CONFLICT DO NOTHING",
    )
    .bind(p)
    .bind(task)
    .bind(tags)
    .execute(db)
    .await?;
    Ok(())
}

fn present_value<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(de).map(Some)
}

fn parse_agent_provider(value: &Value) -> Result<Option<String>, Fault> {
    #[derive(Default, Deserialize)]
    #[serde(default, deny_unknown_fields)]
    struct AgentAssignment {
        #[serde(rename = "kind")]
        _kind: Option<serde::de::IgnoredAny>,
        #[serde(deserialize_with = "present_value")]
        provider: Option<Value>,
        #[serde(rename = "session_id")]
        _session_id: Option<serde::de::IgnoredAny>,
    }
    let parsed: AgentAssignment =
        serde_json::from_value(value.clone()).map_err(|_| Fault::code("INVALID_INPUT"))?;
    parsed
        .provider
        .as_ref()
        .map(|v| string(v, 100, false).map(str::to_owned))
        .transpose()
}

async fn agent_assignment<'a>(
    db: &mut PgConnection,
    p: &str,
    task_kind: &str,
    value: &Value,
    session: Option<&'a str>,
) -> Result<(bool, Option<&'a str>), Fault> {
    if value["access_mode"] == "observer_messenger" {
        return Err(Fault::code("FORBIDDEN"));
    }
    let declared = parse_agent_provider(value)?;
    let recorded = if let Some(session) = session {
        let scoped: Option<String> = sqlx::query_scalar("SELECT s.provider FROM checklist.session_projects m
                    JOIN checklist.sessions s ON s.id=m.session_id WHERE m.project_id=$1 AND m.session_id=$2
                        AND COALESCE(s.details->>'role','worker')='worker' AND s.state NOT IN ('revoked','ended')
                        AND s.ended_at IS NULL")
                    .bind(p).bind(session).fetch_optional(&mut *db).await?;
        Some(scoped.ok_or_else(|| Fault::code("FORBIDDEN"))?)
    } else {
        None
    };
    if declared
        .as_deref()
        .zip(recorded.as_deref())
        .is_some_and(|(entered, actual)| entered != actual)
    {
        return Err(Fault::code("POLICY_DENIED"));
    }
    let provider = recorded.as_deref().or(declared.as_deref());
    let current = checklist_store_projects::project(db, p).await?;
    let policy = checklist_store_projects::effective_policy(&current["policy"], task_kind);
    let rule = policy["roles"]["implementer"]["providers"].as_array();
    let is_eligible = provider.is_some_and(|provider| {
        matches!(provider, "codex" | "claude" | "gemini" | "t3")
            && rule.is_some_and(|providers| providers.iter().any(|p| p == provider))
    });
    if !is_eligible {
        return Err(Fault::Rule(
            "POLICY_DENIED",
            json!({"eligible_providers":rule}),
        ));
    }
    Ok((false, session))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_assignment_rejects_explicit_null_provider_and_allows_absent() {
        assert_eq!(
            parse_agent_provider(&json!({"kind": "agent", "session_id": "sess-1"})).unwrap(),
            None
        );
        assert_eq!(
            parse_agent_provider(&json!({"kind": "agent", "provider": "codex"})).unwrap(),
            Some("codex".into())
        );
        for bad in [
            json!({"kind": "agent", "session_id": "sess-1", "provider": null}),
            json!({"kind": "agent", "provider": null}),
            json!({"kind": "agent", "provider": 123}),
            json!({"kind": "agent", "provider": ""}),
            json!({"kind": "agent", "provider": "codex\0"}),
            json!({"kind": "agent", "unknown": true}),
        ] {
            let err = parse_agent_provider(&bad).unwrap_err();
            assert!(matches!(err, Fault::Rule("INVALID_INPUT", _)), "{bad}");
        }
    }
}
