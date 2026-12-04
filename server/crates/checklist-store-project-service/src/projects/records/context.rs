use super::*;
use checklist_store_projects::context::{applicable_decisions, array, pins};
use std::collections::BTreeSet;

const MAX_PINNED_DECISIONS: usize = 25;
const NOTICE_PAGE: usize = 128;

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
        let next_pins = match selected.filter(|input| *input != previous_pins) {
            Some(input) => normalize_pins(db, project, previous_pins, input, actor).await?,
            None => previous_pins.to_vec(),
        };
        if !brief_changed && next_pins == previous_pins {
            return Ok(None);
        }
        let mut change = Self::new(current, project, actor, (old_brief, previous_pins))?;
        change.patch["brief"] = json!(brief);
        change.patch["pinned_decisions"] = json!(next_pins);
        change.patch["brief_revision"] =
            json!(number(current, "brief_revision") + i64::from(brief_changed));
        change.patch["decisions_revision"] =
            json!(number(current, "decisions_revision") + i64::from(next_pins != previous_pins));
        Ok(Some(change))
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

    pub(super) async fn send_notices(
        &self,
        db: &mut PgConnection,
        project: &str,
        effects: &mut Effects<'_>,
    ) -> Result<(), Fault> {
        let brief_changed = self.previous["brief"] != self.patch["brief"];
        let (old_pins, new_pins) = (pins(&self.previous)?, pins(&self.patch)?);
        let mut after = String::new();
        loop {
            let page = ticket_page(db, project, &after, !brief_changed).await?;
            let Some(last) = page.last() else {
                return Ok(());
            };
            after.clone_from(&last.id);
            let targets = notice_targets(page, brief_changed, (old_pins, new_pins))?;
            if !targets.is_empty() {
                effects
                    .hooks
                    .context_notices(db, project, effects.actor, &targets, effects.events)
                    .await?;
            }
        }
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

fn notice_targets(
    page: Vec<TicketScope>,
    brief_changed: bool,
    (old_pins, new_pins): (&[Value], &[Value]),
) -> Result<Vec<String>, Fault> {
    let mut targets = Vec::with_capacity(page.len());
    for ticket in page {
        if brief_changed || ticket.pins_changed(old_pins, new_pins)? {
            targets.push(ticket.id);
        }
    }
    Ok(targets)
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

fn normalize_pin(
    input: &Value,
    previous: &[Value],
    actor: &Actor,
    now: &Value,
) -> Result<Value, Fault> {
    const CORE: &[&str] = &["id", "body", "title", "task_kinds", "tag_ids"];
    const ATTRIBUTION: &[&str] = &["revision", "origin", "approved_by", "approved_at"];
    const KINDS: &[&str] = &["work", "bug", "asset", "playtest", "question"];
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

#[derive(sqlx::FromRow)]
struct TicketScope {
    id: String,
    kind: String,
    tags: Value,
}

impl TicketScope {
    fn pins_changed(&self, previous: &[Value], next: &[Value]) -> Result<bool, Fault> {
        let tags = self.tags.as_array().ok_or(Error::Conflict)?;
        Ok(applicable_decisions(previous, &self.kind, tags)?
            != applicable_decisions(next, &self.kind, tags)?)
    }
}

async fn ticket_page(
    db: &mut PgConnection,
    project: &str,
    after: &str,
    need_tags: bool,
) -> Result<Vec<TicketScope>, Error> {
    Ok(sqlx::query_as(
        "SELECT t.id::text,COALESCE(t.kind,'work') AS kind,
                CASE WHEN $3 THEN to_jsonb(ARRAY(SELECT x.tag_id::text FROM checklist.ticket_tags x
                     WHERE x.project_id=t.project_id AND x.ticket_id=t.id)) ELSE '[]'::jsonb END AS tags
         FROM checklist.tickets t JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND t.id > ($2::text COLLATE \"C\")
           AND s.category='active' AND NOT t.archived AND NOT t.trashed AND NOT t.purged
         ORDER BY t.id LIMIT $4",
    )
    .bind(project)
    .bind(after)
    .bind(need_tags)
    .bind(NOTICE_PAGE as i64)
    .fetch_all(db)
    .await?)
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
            let ticket = TicketScope {
                id: "ticket".into(),
                kind: kind.into(),
                tags,
            };
            assert_eq!(
                ticket
                    .pins_changed(&[], std::slice::from_ref(&prior))
                    .unwrap(),
                affected
            );
        }
    }
}
