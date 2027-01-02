use super::*;
use checklist_store_projects::context::{array, pins};
use std::collections::BTreeSet;

const MAX_PINNED_DECISIONS: usize = 25;

pub(super) struct ContextChange {
    pub(super) revision: i64,
    patch: Value,
    previous: Value,
}

impl ContextChange {
    pub(super) async fn prepare(
        db: &mut PgConnection,
        project: &str,
        current: &Value,
        args: &Value,
        actor: &Actor,
    ) -> Result<Option<Self>, Fault> {
        if args.get("brief").is_none() && args.get("pinned_decisions").is_none() {
            return Ok(None);
        }
        let old_brief = current["brief"].as_str().unwrap_or_default();
        let brief = args
            .get("brief")
            .map(|brief| string(brief, 65_536, true))
            .transpose()?
            .unwrap_or(old_brief);
        let previous_pins = pins(current)?;
        let selected = args.get("pinned_decisions").map(pin_inputs).transpose()?;
        let brief_changed = brief != old_brief;
        if !brief_changed && selected.is_none_or(|input| input == previous_pins) {
            return Ok(None);
        }
        if actor.proof.is_some() {
            // The trusted owner path also publishes media approvals and
            // requires-action directions. This worker operation cannot mint them.
            return Err(Fault::code("CONTEXT_CHANGE_UNAVAILABLE"));
        }
        let mut next_pins = match selected.filter(|input| *input != previous_pins) {
            Some(input) => normalize_pins(db, project, previous_pins, input, actor).await?,
            None => previous_pins.to_vec(),
        };
        if !brief_changed && next_pins == previous_pins {
            return Ok(None);
        }
        let mut change = Self::new(current, project, actor, (old_brief, previous_pins))?;
        change.bind_amendments(&mut next_pins);
        change.patch["brief"] = json!(brief);
        change.patch["pinned_decisions"] = json!(next_pins);
        change.patch["brief_revision"] =
            json!(number(current, "brief_revision") + i64::from(brief_changed));
        change.patch["decisions_revision"] =
            json!(number(current, "decisions_revision") + i64::from(next_pins != previous_pins));
        Ok(Some(change))
    }

    fn bind_amendments(&self, pins: &mut [Value]) {
        let sources = pins
            .iter_mut()
            .filter_map(|pin| pin.get_mut("supersedes_clause"));
        for source in sources.filter(|v| v.is_object() && v.get("context_revision_id").is_none()) {
            source["context_revision_id"] = self.previous["id"].clone();
        }
    }

    fn new(
        current: &Value,
        project: &str,
        actor: &Actor,
        (brief, pins): (&str, &[Value]),
    ) -> Result<Self, Fault> {
        let previous_id = new_id();
        let revision = current["context_revision"]
            .as_i64()
            .ok_or(Error::Conflict)?
            + 1;
        let previous = json!({"id":previous_id,"project_id":project,"project_revision":current["revision"],
            "brief":brief,"pinned_decisions":pins,"brief_revision":number(current,"brief_revision"),
            "decisions_revision":number(current,"decisions_revision"),
            "previous_context_revision_id":current["previous_context_revision_id"],
            "origin":"retained_project_context","revision":1});
        Ok(Self {
            revision,
            patch: json!({"previous_context_revision_id":previous_id,"context_approved_by":actor.principal}),
            previous,
        })
    }

    pub(super) async fn apply(
        &self,
        db: &mut PgConnection,
        project: &str,
        details: &mut Value,
    ) -> Result<(), Fault> {
        self.retain(db, project).await?;
        let details = details.as_object_mut().ok_or(Error::Conflict)?;
        let context = self.patch.as_object().ok_or(Error::Conflict)?;
        details.extend(context.clone());
        Ok(())
    }

    pub(super) async fn enqueue(
        &self,
        db: &mut PgConnection,
        project: &str,
        effects: &Effects<'_>,
    ) -> Result<(), Fault> {
        let next_pins = (self.previous["brief"] == self.patch["brief"])
            .then(|| self.patch["pinned_decisions"].clone());
        let notice =
            crate::projects::ContextNotice::new(id(&self.previous["id"])?.to_owned(), next_pins);
        effects
            .hooks
            .queue_context_notice(db, project, effects.actor, &notice)
            .await
    }

    async fn retain(&self, db: &mut PgConnection, project: &str) -> Result<(), Fault> {
        let inserted = sqlx::query(
            "INSERT INTO checklist.project_revisions(project_id,id,family,revision,version,created_at,details)
             SELECT $1,$2,'project_context_revision',1,$3,statement_timestamp(),$4
             WHERE octet_length($4::jsonb::text) <= 262144",
        )
        .bind(project)
        .bind(id(&self.previous["id"])?)
        .bind(self.previous["project_revision"].as_i64().ok_or(Error::Conflict)?)
        .bind(&self.previous)
        .execute(db)
        .await?;
        if inserted.rows_affected() != 1 {
            return Err(Fault::code("RESULT_TOO_LARGE"));
        }
        Ok(())
    }
}

fn number(record: &Value, key: &str) -> i64 {
    record[key].as_i64().unwrap_or(0)
}

fn pin_inputs(value: &Value) -> Result<&[Value], Fault> {
    value
        .as_array()
        .filter(|values| values.len() <= MAX_PINNED_DECISIONS)
        .map(Vec::as_slice)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

async fn normalize_pins(
    db: &mut PgConnection,
    project: &str,
    previous: &[Value],
    input: &[Value],
    actor: &Actor,
) -> Result<Vec<Value>, Fault> {
    let now: Value = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp())")
        .fetch_one(&mut *db)
        .await?;
    let mut seen = BTreeSet::new();
    let mut decisions = Vec::with_capacity(input.len());
    for value in input {
        let value = match value {
            Value::String(body) => json!({"body":body}),
            Value::Object(_) => value.clone(),
            _ => return Err(Fault::code("INVALID_INPUT")),
        };
        let pin = normalize_pin(&value, previous, actor, &now)?;
        if !seen.insert(id(&pin["id"])?.to_owned()) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        check_tags(db, project, array(&pin, "tag_ids")?).await?;
        decisions.push(pin);
    }
    Ok(decisions)
}

fn pin_body(input: &Value, key: String) -> Result<Value, Fault> {
    const KINDS: &[&str] = &["work", "bug", "asset", "playtest", "question"];
    let kinds = array(input, "task_kinds")?;
    if kinds
        .iter()
        .any(|kind| !kind.as_str().is_some_and(|kind| KINDS.contains(&kind)))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let mut pin = json!({"id":key,"body":string(&input["body"], 4_000, false)?,
        "task_kinds":kinds,"tag_ids":array(input, "tag_ids")?});
    if let Some(title) = input.get("title") {
        pin["title"] = json!(string(title, 200, false)?);
    }
    Ok(pin)
}

fn normalize_pin(
    input: &Value,
    previous: &[Value],
    actor: &Actor,
    now: &Value,
) -> Result<Value, Fault> {
    const CORE: &[&str] = &["id", "body", "title", "task_kinds", "tag_ids"];
    const ATTRIBUTION: &[&str] = &[
        "revision",
        "origin",
        "approved_by",
        "approved_at",
        "supersedes_clause",
    ];
    let fields = input.as_object().ok_or(Error::InvalidInput)?;
    if !fields
        .keys()
        .all(|key| CORE.contains(&key.as_str()) || ATTRIBUTION.contains(&key.as_str()))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let prior = input
        .get("id")
        .map(|value| known_pin(previous, value))
        .transpose()?;
    let key = prior.map_or_else(new_id, |record| {
        record["id"].as_str().unwrap_or_default().to_owned()
    });
    let mut pin = pin_body(input, key)?;
    amendment(input, prior, &mut pin)?;
    if let Some(prior) = prior
        && CORE.iter().all(|field| pin.get(field) == prior.get(field))
    {
        return Ok(prior.clone());
    }
    pin["revision"] = json!(prior.map_or(0, |record| number(record, "revision")) + 1);
    pin["origin"] = json!(actor.origin());
    pin["approved_by"] = json!(actor.principal);
    pin["approved_at"] = now.clone();
    Ok(pin)
}

// A clause is one non-empty line of a specific pin revision. Only the current
// body is published. Retained contexts own the old text and attribution.
fn amendment(input: &Value, prior: Option<&Value>, pin: &mut Value) -> Result<(), Fault> {
    let Some(change) = input.get("supersedes_clause") else {
        return Ok(());
    };
    let invalid = || Fault::code("INVALID_INPUT");
    let before = prior.ok_or_else(invalid)?;
    if before.get("supersedes_clause") == Some(change) {
        if before["body"] != pin["body"] {
            return Err(invalid());
        }
        pin["supersedes_clause"] = change.clone();
        return Ok(());
    }
    let line = change["line"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or_else(invalid)?;
    let revision = before["revision"].as_u64().ok_or_else(invalid)?;
    if *change != json!({"line":line,"revision":revision})
        || before["task_kinds"] != pin["task_kinds"]
        || before["tag_ids"] != pin["tag_ids"]
    {
        return Err(invalid());
    }
    check_line(before, pin, line)?;
    pin["supersedes_clause"] = change.clone();
    Ok(())
}

fn check_line(before: &Value, pin: &Value, line: usize) -> Result<(), Fault> {
    let invalid = || Fault::code("INVALID_INPUT");
    let mut lines: Vec<_> = string(&before["body"], 4000, false)?.split('\n').collect();
    let replacement = string(&pin["body"], 4000, false)?
        .split('\n')
        .nth(line - 1)
        .ok_or_else(invalid)?;
    let old = lines.get_mut(line - 1).ok_or_else(invalid)?;
    if old.trim().is_empty() || replacement.trim().is_empty() || old.trim() == replacement.trim() {
        return Err(invalid());
    }
    *old = replacement;
    if lines.join("\n") != pin["body"] {
        return Err(invalid());
    }
    Ok(())
}

fn known_pin<'a>(previous: &'a [Value], value: &Value) -> Result<&'a Value, Fault> {
    let key = id(value)?;
    previous
        .iter()
        .find(|record| record["id"] == key)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

async fn check_tags(db: &mut PgConnection, project: &str, tags: &[Value]) -> Result<(), Fault> {
    if tags.is_empty() {
        return Ok(());
    }
    let ids: BTreeSet<_> = tags.iter().map(id).collect::<Result<_, _>>()?;
    let requested: Vec<_> = ids.into_iter().collect();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tags WHERE project_id=$1 AND id = ANY($2::text[])",
    )
    .bind(project)
    .bind(&requested)
    .fetch_one(db)
    .await?;
    if count != requested.len() as i64 {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> Actor {
        Actor {
            principal: "agent-1".into(),
            issuer: "session-1".into(),
            generation: 1,
            key_version: 1,
            proof: None,
            command_id: "command-1".into(),
        }
    }

    #[test]
    fn context_pin_changes_retain_ids_and_replace_claimed_owner_attribution() {
        let previous = json!({
            "id":"pin-1","body":"Prior","task_kinds":[],"tag_ids":[],
            "revision":2,"origin":"human_ui","approved_by":"owner","approved_at":"old"
        });
        let mut input = previous.clone();
        input["body"] = json!("New");
        input["revision"] = json!(99);
        let normalized = normalize_pin(&input, &[previous], &agent(), &json!("new")).unwrap();
        assert_eq!(normalized["id"], "pin-1");
        assert_eq!(normalized["revision"], 3);
        assert_eq!(normalized["origin"], "agent");
        assert_eq!(normalized["approved_by"], "agent-1");
    }

    #[test]
    fn context_pin_unchanged_preserves_provenance_and_scopes_notes() {
        let prior = json!({"id":"pin-1","body":"Existing","task_kinds":["bug"],"tag_ids":["tag-1"],
            "revision":1,"origin":"human_ui","approved_by":"owner","approved_at":"old"});
        let mut input = prior.clone();
        input["origin"] = json!("agent");
        let normalized = normalize_pin(
            &input,
            std::slice::from_ref(&prior),
            &agent(),
            &json!("new"),
        )
        .unwrap();
        assert_eq!(normalized, prior);
        let tickets = [
            ("bug", json!(["tag-1"]), true),
            ("bug", json!(["tag-2"]), false),
            ("work", json!(["tag-1"]), false),
        ];
        for (kind, tags, affected) in tickets {
            let selected = checklist_store_projects::context::applicable_decisions(
                std::slice::from_ref(&prior),
                kind,
                tags.as_array().unwrap(),
            )
            .unwrap();
            assert_eq!(!selected.is_empty(), affected);
        }
    }
    #[test]
    fn clause_replacement_checks_revision_line_scope_and_unaffected_text() {
        let prior = json!({"id":"pin-1","body":"Old\nKeep","task_kinds":[],"tag_ids":[],
            "revision":2,"origin":"human_ui"});
        let replace = |line: u64, revision: u64, body: &str, kinds: Value| {
            let mut input = prior.clone();
            input["body"] = json!(body);
            input["task_kinds"] = kinds;
            input["supersedes_clause"] = json!({"line":line,"revision":revision});
            normalize_pin(
                &input,
                std::slice::from_ref(&prior),
                &agent(),
                &json!("now"),
            )
        };
        let updated = replace(1, 2, "New\nKeep", json!([])).unwrap();
        assert_eq!(updated["origin"], "agent");
        assert_eq!(updated["revision"], 3);
        assert_eq!(updated["supersedes_clause"], json!({"line":1,"revision":2}));
        assert!(!updated.to_string().contains("Old"));
        assert_eq!(prior["body"], "Old\nKeep");
        assert!(replace(1, 1, "New\nKeep", json!([])).is_err());
        assert!(replace(0, 2, "New\nKeep", json!([])).is_err());
        assert!(replace(3, 2, "New\nKeep", json!([])).is_err());
        assert!(replace(1, 2, "New\nDifferent", json!([])).is_err());
        assert!(replace(1, 2, "New\nKeep", json!(["bug"])).is_err());
    }
}
