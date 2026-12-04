use super::{Authority, Error, Issuer};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    attachment_id: String,
    #[serde(default)]
    action: Action,
    description: Option<String>,
    expected_revision: Option<i64>,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    #[default]
    Describe,
    Unlink,
    RestoreLink,
    KeepOriginal,
    ReleaseOwnHold,
}

impl Update {
    pub fn parse(args: Value) -> Result<Self, Error> {
        let update: Self = serde_json::from_value(args).map_err(|_| Error::InvalidInput)?;
        if !valid_id(&update.attachment_id)
            || update.expected_revision.is_some_and(|value| value < 0)
            || update
                .description
                .as_ref()
                .is_some_and(|value| value.len() > 4000)
        {
            return Err(Error::InvalidInput);
        }
        Ok(update)
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 300 && !id.chars().any(char::is_control)
}

pub(super) async fn edit_authority(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
) -> Result<Authority, Error> {
    let authority = issuer.lock(db, project).await?;
    let change: String = sqlx::query_scalar(
        "SELECT agent_rule_changes FROM checklist.projects WHERE id=$1 FOR SHARE",
    )
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Missing)?;
    if !issuer.owner && change != "allowed" {
        return Err(Error::Rule("HUMAN_CHANNEL_REQUIRED"));
    }
    Ok(authority)
}

type AttachmentState = (i64, bool, bool, Value);

pub async fn update(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    input: &Update,
) -> Result<Value, Error> {
    let authority = edit_authority(db, project, issuer).await?;
    let id = &input.attachment_id;
    let (revision, mut keep, mut unlinked, mut details) = select(db, project, id).await?;
    if input
        .expected_revision
        .is_some_and(|expected| expected != revision)
    {
        return Err(Error::Conflict);
    }
    let fields = details.as_object_mut().ok_or(Error::Conflict)?;
    match input.action {
        Action::Describe => {
            if let Some(description) = &input.description {
                fields.insert("description".into(), json!(description));
            } else {
                fields.remove("description");
            }
        }
        Action::KeepOriginal => keep = true,
        Action::ReleaseOwnHold => {
            keep = false;
            fields.insert("hold_released_by".into(), json!(authority.principal));
            fields.insert(
                "hold_release_origin".into(),
                json!(if issuer.owner { "human_ui" } else { "agent" }),
            );
        }
        Action::Unlink => unlinked = true,
        Action::RestoreLink => unlinked = false,
    }
    save(db, project, id, (keep, unlinked, details)).await
}

async fn select(db: &mut PgConnection, project: &str, id: &str) -> Result<AttachmentState, Error> {
    let task: Option<String> = sqlx::query_scalar(
        "SELECT task_id::text FROM checklist.attachments WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Missing)?;
    let task = task.ok_or(Error::Rule("MEDIA_STORAGE_UNAVAILABLE"))?;
    super::lock_ticket(db, project, Some(&task)).await?;
    let row = sqlx::query_as(
        "SELECT revision::bigint,keep_original,unlinked,details::jsonb FROM checklist.attachments
         WHERE project_id=$1 AND id=$2 AND task_id=$3 FOR UPDATE",
    )
    .bind(project)
    .bind(id)
    .bind(task)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Conflict)?;
    Ok(row)
}

async fn save(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    (keep, unlinked, details): (bool, bool, Value),
) -> Result<Value, Error> {
    // The attachment flag and visibility do not change another authority's
    // object references, reader leases, backup proofs or retention holds.
    let value = sqlx::query_scalar(
        "UPDATE checklist.attachments SET keep_original=$3,unlinked=$4,details=$5,revision=revision+1
         WHERE project_id=$1 AND id=$2
         RETURNING jsonb_strip_nulls(jsonb_build_object(
          'id',id,'project_id',project_id,'task_id',task_id,'artifact_id',artifact_id,
          'revision',revision,'name',name,'mode',mode,'availability',availability,
          'sha256',encode(sha256,'hex'),'size',size,'keep_original',keep_original,'unlinked',unlinked,
          'description',details->>'description','author',details->>'author','origin',details->>'origin',
          'hold_released_by',details->>'hold_released_by','hold_release_origin',details->>'hold_release_origin'))",
    )
    .bind(project)
    .bind(id)
    .bind(keep)
    .bind(unlinked)
    .bind(details)
    .fetch_one(db)
    .await?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_update_accepts_only_metadata_link_and_flag_actions() {
        for action in [
            "describe",
            "unlink",
            "restore_link",
            "keep_original",
            "release_own_hold",
        ] {
            assert!(Update::parse(json!({"attachment_id":"attachment","action":action})).is_ok());
        }
        for args in [
            json!({"attachment_id":"attachment","action":"replace"}),
            json!({"attachment_id":"attachment","storage_hold_id":"unknown"}),
            json!({"attachment_id":"attachment","expected_revision":-1}),
            json!({"attachment_id":"","action":"unlink"}),
        ] {
            assert!(Update::parse(args).is_err());
        }
    }
}
