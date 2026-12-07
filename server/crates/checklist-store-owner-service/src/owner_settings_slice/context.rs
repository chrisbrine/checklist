use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use checklist_store_identity::owner::VerifiedOwner;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Default)]
pub struct ContextPatch {
    pub brief: Option<String>,
    pub pinned_decisions: Option<Vec<Decision>>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_kinds: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_ids: Option<Vec<String>>,
}

impl ContextPatch {
    pub fn is_empty(&self) -> bool {
        self.brief.is_none() && self.pinned_decisions.is_none()
    }

    pub(super) fn bind_arguments(&self, args: &mut Value) -> Result<(), Error> {
        if self
            .brief
            .as_ref()
            .is_some_and(|brief| brief.len() > 65_536 || brief.contains('\0'))
            || self
                .pinned_decisions
                .as_deref()
                .is_some_and(invalid_decisions)
        {
            return Err(Error::InvalidInput);
        }
        if let Some(brief) = &self.brief {
            args["brief"] = json!(brief);
        }
        if let Some(decisions) = &self.pinned_decisions {
            args["pinned_decisions"] = json!(decisions);
        }
        Ok(())
    }
}

fn invalid_decisions(decisions: &[Decision]) -> bool {
    let mut ids = BTreeSet::new();
    decisions.len() > 25
        || decisions
            .iter()
            .any(|pin| !pin.valid() || pin.id.as_ref().is_some_and(|id| !ids.insert(id)))
}

impl Decision {
    fn valid(&self) -> bool {
        const KINDS: &[&str] = &["work", "bug", "asset", "playtest", "question"];
        valid_text(&self.body, 4_000)
            && self
                .title
                .as_deref()
                .is_none_or(|title| valid_text(title, 200))
            && self.id.as_deref().is_none_or(identifier_valid)
            && self.task_kinds.as_deref().is_none_or(|kinds| {
                kinds.len() <= 100 && kinds.iter().all(|kind| KINDS.contains(&kind.as_str()))
            })
            && self.tag_ids.as_deref().is_none_or(|tags| {
                tags.len() <= 100 && tags.iter().all(|tag| identifier_valid(tag))
            })
    }

    fn normalize(
        &self,
        previous: &[Value],
        owner: &VerifiedOwner,
        now: &Value,
    ) -> Result<Value, Error> {
        let prior = self
            .id
            .as_ref()
            .map(|id| {
                previous
                    .iter()
                    .find(|row| row["id"] == *id)
                    .ok_or(Error::InvalidInput)
            })
            .transpose()?;
        let id = self
            .id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let mut pin = json!({"id":id,"body":self.body,"task_kinds":self.task_kinds.as_deref().unwrap_or(&[]),
            "tag_ids":self.tag_ids.as_deref().unwrap_or(&[])});
        if let Some(title) = &self.title {
            pin["title"] = json!(title);
        }
        if let Some(row) = prior
            && ["body", "title", "task_kinds", "tag_ids"]
                .iter()
                .all(|field| row.get(field) == pin.get(field))
        {
            return Ok(row.clone());
        }
        pin["revision"] = json!(prior.map_or(0, |row| number(row, "revision")) + 1);
        pin["origin"] = json!("human_ui");
        pin["approved_by"] = json!(owner.principal());
        pin["approved_at"] = now.clone();
        Ok(pin)
    }
}

fn valid_text(text: &str, max: usize) -> bool {
    text.len() <= max && !text.trim().is_empty() && !text.contains('\0')
}

fn number(value: &Value, field: &str) -> i64 {
    value[field].as_i64().unwrap_or(0)
}

async fn stored(db: &mut PgConnection, project: &str) -> Result<Value, Error> {
    let (details, revision) = details(db, project).await?;
    Ok(projection(&details, revision))
}

pub(super) async fn details(db: &mut PgConnection, project: &str) -> Result<(Value, i64), Error> {
    Ok(sqlx::query_as(
        "SELECT details::jsonb,context_revision::bigint FROM checklist.projects WHERE id=$1",
    )
    .bind(project)
    .fetch_one(db)
    .await?)
}

pub(super) fn projection(details: &Value, revision: i64) -> Value {
    json!({
        "brief": details.get("brief").cloned().unwrap_or_else(|| json!("")),
        "pinned_decisions": details.get("pinned_decisions").cloned().unwrap_or_else(|| json!([])),
        "brief_revision": number(details, "brief_revision"),
        "decisions_revision": number(details, "decisions_revision"),
        "context_revision": revision,
        "context_approved_by": details["context_approved_by"],
        "previous_context_revision_id": details["previous_context_revision_id"],
    })
}

pub(super) async fn extend_view(
    db: &mut PgConnection,
    project: &str,
    data: &mut Value,
) -> Result<(), Error> {
    let fields = stored(db, project).await?;
    data.as_object_mut()
        .ok_or(Error::Conflict)?
        .extend(fields.as_object().ok_or(Error::Conflict)?.clone());
    Ok(())
}

pub(super) async fn apply(
    db: &mut PgConnection,
    project: &str,
    revision: i64,
    patch: &ContextPatch,
    owner: &VerifiedOwner,
) -> Result<Notice, Error> {
    if patch.is_empty() {
        return Ok(Notice::default());
    }
    let past = stored(db, project).await?;
    let old_brief = past["brief"].as_str().ok_or(Error::Conflict)?;
    let brief = patch.brief.as_deref().unwrap_or(old_brief);
    let old_pins = past["pinned_decisions"].as_array().ok_or(Error::Conflict)?;
    let decisions = decisions(db, project, patch, old_pins, owner).await?;
    let brief_changed = brief != old_brief;
    let pins_changed = decisions != *old_pins;
    if !brief_changed && !pins_changed {
        return Ok(Notice::default());
    }
    let tickets = notice_targets(db, project, old_pins, &decisions, brief_changed).await?;
    let previous = retain(db, project, revision, past.clone()).await?;
    let details = json!({
        "brief":brief,"pinned_decisions":decisions,"previous_context_revision_id":previous,
        "brief_revision":number(&past,"brief_revision")+i64::from(brief_changed),
        "decisions_revision":number(&past,"decisions_revision")+i64::from(pins_changed),
        "context_approved_by":owner.principal(),
    });
    sqlx::query(
        "UPDATE checklist.projects SET details=details || $2::jsonb,
                 context_revision=context_revision+1,updated_at=statement_timestamp() WHERE id=$1",
    )
    .bind(project)
    .bind(details)
    .execute(db)
    .await?;
    Ok(Notice {
        changed: true,
        tickets,
    })
}

#[derive(Default)]
pub(super) struct Notice {
    pub changed: bool,
    pub tickets: Vec<String>,
}

#[derive(sqlx::FromRow)]
struct Ticket {
    id: String,
    kind: String,
    tags: sqlx::types::Json<Vec<Value>>,
}

async fn notice_targets(
    db: &mut PgConnection,
    project: &str,
    previous: &[Value],
    next: &[Value],
    brief_changed: bool,
) -> Result<Vec<String>, Error> {
    use checklist_store_projects::context::applicable_decisions;
    let rows: Vec<Ticket> = sqlx::query_as(include_str!("context_targets.sql"))
        .bind(project)
        .bind(!brief_changed)
        .fetch_all(db)
        .await?;
    let mut targets = Vec::new();
    for row in rows {
        let (before, after) = (
            applicable_decisions(previous, &row.kind, &row.tags.0),
            applicable_decisions(next, &row.kind, &row.tags.0),
        );
        if brief_changed
            || before.map_err(|_| Error::Conflict)? != after.map_err(|_| Error::Conflict)?
        {
            targets.push(row.id);
        }
    }
    Ok(targets)
}

async fn decisions(
    db: &mut PgConnection,
    project: &str,
    patch: &ContextPatch,
    previous: &[Value],
    owner: &VerifiedOwner,
) -> Result<Vec<Value>, Error> {
    let Some(input) = &patch.pinned_decisions else {
        return Ok(previous.to_vec());
    };
    let tags: BTreeSet<&str> = input
        .iter()
        .flat_map(|pin| pin.tag_ids.iter().flatten())
        .map(String::as_str)
        .collect();
    if !tags.is_empty() {
        let tags: Vec<_> = tags.into_iter().collect();
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.tags WHERE project_id=$1 AND id=ANY($2::text[])",
        )
        .bind(project)
        .bind(&tags)
        .fetch_one(&mut *db)
        .await?;
        if count != tags.len() as i64 {
            return Err(Error::InvalidInput);
        }
    }
    let now: Value = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp())")
        .fetch_one(db)
        .await?;
    input
        .iter()
        .map(|pin| pin.normalize(previous, owner, &now))
        .collect()
}

async fn retain(
    db: &mut PgConnection,
    project: &str,
    revision: i64,
    mut details: Value,
) -> Result<String, Error> {
    let id = Uuid::new_v4().to_string();
    details["id"] = json!(id);
    details["project_id"] = json!(project);
    details["project_revision"] = json!(revision);
    details["origin"] = json!("retained_project_context");
    details["revision"] = json!(1);
    let inserted = sqlx::query(
        "INSERT INTO checklist.project_revisions(project_id,id,family,revision,version,created_at,details)
         SELECT $1,$2,'project_context_revision',1,$3,statement_timestamp(),$4
         WHERE octet_length($4::jsonb::text)<=262144",
    ).bind(project).bind(&id).bind(revision).bind(details).execute(db).await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(id)
}
