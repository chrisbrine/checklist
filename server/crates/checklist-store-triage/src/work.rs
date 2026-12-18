//! Triage storage and the transaction-local membership hooks used by work commands.

mod membership;
mod orchestration;
pub mod overview;
mod parallel_suggest;
pub mod projection;
pub mod waits;

pub use membership::{WorkAttribution, add_new_task, reconcile_work};
pub use orchestration::{
    SessionAuthorityChange, SessionWorkFences, caller_orchestration, lock_session_work,
    reconcile_session_authority,
};

use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, Fault, id, new_id, revision, string};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Dispatch Pass 33 coordination read projections (`work_wait_list`, `triage_overview`, `work_reservations_preview`, `triage_parallel_suggest`).
pub async fn read_coordination(
    db: &mut PgConnection,
    method: &str,
    caller: overview::OverviewCaller<'_>,
    project: &str,
    args: &Value,
    cursor_seed: &[u8],
) -> Result<Value, checklist_store_projects::ReadError> {
    match method {
        "work_wait_list" => {
            let who = (!caller.owner).then_some(caller.session_id);
            Ok(waits::list_waits(db, project, who, args).await?)
        }
        "triage_overview" => {
            let key: [u8; 32] = checklist_domain::identity::Digest::hash(cursor_seed)
                .as_bytes()
                .try_into()
                .expect("SHA-256 key");
            overview::read_triage_overview(db, caller, project, args, &key).await
        }
        "work_reservations_preview" => Ok(
            checklist_store_tickets::coordination::reservations_preview::preview_reservations(
                db, project, args,
            )
            .await?,
        ),
        "triage_parallel_suggest" => parallel_suggest::read_parallel_suggest(db, project, args).await,
        _ => Err(Error::NotFound.into()),
    }
}

pub async fn lock_project(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    // Match the ordering of package 3A's ticket and Epic writers.
    lock_epic_references(db).await?;
    checklist_store_core::lock_project_work(db, project).await
}

async fn lock_epic_references(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT index_ready FROM checklist.epic_reference_fence FOR SHARE")
        .execute(db)
        .await?;
    Ok(())
}

pub async fn retry_discovery(db: &mut PgConnection) -> Error {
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

pub struct TriageWrite<'a> {
    pub project: &'a str,
    pub actor: &'a Actor,
    pub events: Vec<EventDraft>,
}

impl TriageWrite<'_> {
    pub fn event(&mut self, triage: &str, kind: &str, revision: i64, data: Value) {
        self.events.push(
            self.actor
                .event(self.project, (triage, "group"), kind, revision, data),
        );
    }

    pub async fn create(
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
        checklist_store_core::lock_record_order(db).await?;
        sqlx::query(
            "INSERT INTO checklist.triages (project_id,id,key,revision,name,created_at,updated_at,details)
             VALUES ($1,$2,$3,1,$4,statement_timestamp(),statement_timestamp(),$5)",
        ).bind(self.project).bind(&id).bind(key).bind(name.trim()).bind(details).execute(db).await?;
        self.event(&id, "triage_created", 1, json!({}));
        Ok(id)
    }

    pub async fn edit(&mut self, db: &mut PgConnection, args: &Value) -> Result<String, Fault> {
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

pub fn group_id(args: &Value) -> Result<&str, Fault> {
    match (args.get("triage_id"), args.get("group_id")) {
        (Some(value), None) | (None, Some(value)) => id(value),
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

pub fn row_revision(row: &Value) -> Result<i64, Error> {
    row["revision"].as_i64().ok_or(Error::Conflict)
}

pub fn metadata(args: &Value) -> Result<Value, Fault> {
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

pub async fn touch(db: &mut PgConnection, project: &str, triage: &str) -> Result<i64, Error> {
    Ok(sqlx::query_scalar(
        "UPDATE checklist.triages SET revision=revision+1,updated_at=statement_timestamp()
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(project)
    .bind(triage)
    .fetch_one(db)
    .await?)
}

pub fn etag(binding: &Value, project: &str, args: &Value, data: &Value) -> Result<String, Error> {
    let mut versioned = data.clone();
    if args.get("triage_id").is_some()
        && let Some(revision) = data["groups"][0]["revision"].as_i64()
    {
        versioned["revision"] = json!(revision);
    }
    checklist_store_projects::resource_etag(
        binding,
        "triage_list",
        Some(project),
        args,
        &versioned,
        None,
    )
}

#[cfg(test)]
#[test]
fn group_id_takes_exactly_one_of_triage_id_or_group_id() {
    let id = "0b5f1f9e-3a0c-4f43-9d3b-6c1b8f7e2a10";
    assert_eq!(group_id(&json!({"triage_id": id})).ok(), Some(id));
    assert_eq!(group_id(&json!({"group_id": id})).ok(), Some(id));
    assert!(group_id(&json!({})).is_err());
    assert!(group_id(&json!({"triage_id": id, "group_id": id})).is_err());
}
