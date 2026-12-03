//! Triage storage and the transaction-local membership hooks used by work commands.

mod access;
pub(crate) mod commands;
mod membership;
mod orchestration;
mod projection;
pub(crate) mod transition;

pub use access::{command, list};
pub use membership::{WorkAttribution, reconcile_work};
pub use orchestration::{
    SessionAuthorityChange, SessionWorkFences, lock_session_work, reconcile_session_authority,
};
pub(crate) use projection::project_view;
pub(crate) use transition::discover;

use crate::{
    Error,
    events::EventDraft,
    projects::{Actor, Fault, id, new_id, revision, string},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) async fn lock_project(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    // Match the ordering of package 3A's ticket and Epic writers.
    lock_epic_references(db).await?;
    crate::projects::lock_project_work(db, project).await
}

async fn lock_epic_references(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT index_ready FROM checklist.epic_reference_fence FOR SHARE")
        .execute(db)
        .await?;
    Ok(())
}

pub(crate) async fn retry_discovery(db: &mut PgConnection) -> Error {
    match sqlx::query(
        "DO $$ BEGIN RAISE EXCEPTION USING ERRCODE = '40001',
             MESSAGE = 'Triage lock set changed before the project work fence'; END $$",
    )
    .execute(db)
    .await
    {
        Err(error) => error.into(),
        Ok(_) => Error::Conflict,
    }
}

pub(crate) struct TriageWrite<'a> {
    pub project: &'a str,
    pub actor: &'a Actor,
    pub events: Vec<EventDraft>,
}

impl TriageWrite<'_> {
    fn event(&mut self, triage: &str, kind: &str, revision: i64, data: Value) {
        self.events.push(
            self.actor
                .event(self.project, triage, "group", kind, revision, data),
        );
    }

    pub(crate) async fn create(
        &mut self,
        db: &mut PgConnection,
        name: &str,
        details: Value,
    ) -> Result<String, Fault> {
        let id = new_id();
        let key: String = sqlx::query_scalar(
            "UPDATE checklist.projects SET next_triage_number=next_triage_number+1 WHERE id=$1
             RETURNING key_prefix || '-T' || (next_triage_number-1)::text",
        )
        .bind(self.project)
        .fetch_one(&mut *db)
        .await?;
        crate::base::lock_record_order(db).await?;
        sqlx::query(
            "INSERT INTO checklist.triages (project_id,id,key,revision,name,created_at,updated_at,details)
             VALUES ($1,$2,$3,1,$4,statement_timestamp(),statement_timestamp(),$5)",
        ).bind(self.project).bind(&id).bind(key).bind(name.trim()).bind(details).execute(db).await?;
        self.event(&id, "triage_created", 1, json!({}));
        Ok(id)
    }

    pub(crate) async fn edit(
        &mut self,
        db: &mut PgConnection,
        args: &Value,
    ) -> Result<String, Fault> {
        let triage = group_id(args)?;
        let group = projection::group(db, self.project, triage).await?;
        revision(args, row_revision(&group)?)?;
        let name = args
            .get("name")
            .map(|v| string(v, 200, false))
            .transpose()?
            .map(str::trim);
        let archived = args
            .get("archived")
            .map(|v| v.as_bool().ok_or_else(|| Fault::code("INVALID_INPUT")))
            .transpose()?;
        if archived == Some(true)
            && orchestration::current(db, self.project, triage)
                .await?
                .is_some()
        {
            return Err(Fault::code("INVALID_TRANSITION"));
        }
        let details = metadata(args)?;
        let rev: i64 = sqlx::query_scalar(
            "UPDATE checklist.triages SET name=COALESCE($4,name),archived=COALESCE($5,archived),
             revision=revision+1,updated_at=statement_timestamp(),details=details || $6::jsonb
             WHERE project_id=$1 AND id=$2 AND revision=$3 RETURNING revision::bigint",
        )
        .bind(self.project)
        .bind(triage)
        .bind(row_revision(&group)?)
        .bind(name)
        .bind(archived)
        .bind(details)
        .fetch_one(db)
        .await?;
        self.event(triage, "group_edited", rev, json!({}));
        Ok(triage.to_owned())
    }
}

pub(crate) fn group_id(args: &Value) -> Result<&str, Fault> {
    match (args.get("triage_id"), args.get("group_id")) {
        (Some(value), None) | (None, Some(value)) => id(value),
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

fn row_revision(row: &Value) -> Result<i64, Error> {
    row["revision"].as_i64().ok_or(Error::Conflict)
}

pub(crate) fn metadata(args: &Value) -> Result<Value, Fault> {
    let mut details = json!({});
    if let Some(purpose) = args.get("purpose").or_else(|| args.get("brief")) {
        details["purpose"] = json!(string(purpose, 65536, true)?);
    }
    if let Some(milestone) = args.get("default_exit") {
        if serde_json::to_vec(milestone)
            .map_err(|_| Error::InvalidInput)?
            .len()
            > 16384
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        details["default_exit"] = milestone.clone();
    }
    Ok(details)
}

async fn touch(db: &mut PgConnection, project: &str, triage: &str) -> Result<i64, Error> {
    Ok(sqlx::query_scalar(
        "UPDATE checklist.triages SET revision=revision+1,updated_at=statement_timestamp()
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(project)
    .bind(triage)
    .fetch_one(db)
    .await?)
}

pub(crate) fn etag(
    binding: &Value,
    project: &str,
    args: &Value,
    data: &Value,
) -> Result<String, Error> {
    let mut versioned = data.clone();
    if args.get("triage_id").is_some()
        && let Some(revision) = data["groups"][0]["revision"].as_i64()
    {
        versioned["revision"] = json!(revision);
    }
    crate::projects::resource_etag(
        binding,
        "triage_list",
        Some(project),
        args,
        &versioned,
        None,
    )
}
