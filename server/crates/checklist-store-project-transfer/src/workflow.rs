//! Scoped transfer effects inside the caller's existing transaction.

mod epic;

use crate::{history, materialize, state};
use checklist_domain::{
    identity::{Digest, identifier_valid},
    project_transfer::{Bundle, HISTORICAL, Method, is_digest, string},
};
use checklist_store_admission::{
    CommandOutcome, ReceiptBody, Terminal, TransactionWork, body_for_storage, read_receipt_payload,
};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct Work<'a> {
    project: &'a str,
    command: &'a Value,
    actor: &'a str,
    proof: Option<Uuid>,
}

impl<'a> Work<'a> {
    pub fn new(project: &'a str, command: &'a Value, actor: &'a str, proof: Option<Uuid>) -> Self {
        Self {
            project,
            command,
            actor,
            proof,
        }
    }

    pub fn project(&self) -> &str {
        self.project
    }
}

impl Work<'_> {
    pub fn check(&self, row: &Value) -> Result<(), Fault> {
        if self.proof.is_none() && row["agent_rule_changes"] != "allowed" {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        if row["archived"] == true {
            return Err(Fault::code("PROJECT_ARCHIVED"));
        }
        Ok(())
    }

    fn namespace(&self) -> &str {
        self.command["source_namespace"]
            .as_str()
            .expect("validated namespace")
    }

    pub(super) fn epic(&self) -> Option<&str> {
        self.command["epic_id"].as_str()
    }

    fn digest(&self, bundle: &Bundle, destination: &str, epic: Option<&str>) -> Result<String, Error> {
        Ok(Digest::canonical(&(&bundle.schema, self.namespace(), &bundle.source_hash, destination, epic))
            .map_err(Error::from)?
            .to_string())
    }

    pub async fn preview(
        &self,
        db: &mut PgConnection,
        row: &Value,
        bundle: &Bundle,
    ) -> Result<Value, Fault> {
        let epic = epic::resolve_epic(db, self.project, self.epic()).await?;
        let blockers = materialize::blockers(db, self.project, bundle, epic.as_deref()).await?;
        let destination = state::digest(db, self.project, None).await?;
        let digest = self.digest(bundle, &destination, epic.as_deref())?;
        let revision = row["revision"].as_i64().ok_or(Error::Conflict)?;
        Ok(bundle.preview(self.namespace(), revision, &digest, &blockers))
    }

    pub async fn finish(
        &self,
        db: &mut PgConnection,
        method: Method,
        source: Result<Option<Bundle>, &'static str>,
        snapshot: Option<Result<Value, Fault>>,
    ) -> Result<TransactionWork<Terminal>, Error> {
        let project = self.project;
        let row = state::project(db, project).await?;
        if let Err(fault) = self.check(&row) {
            return terminal(db, Err(fault), Vec::new()).await;
        }
        let source = match source {
            Ok(source) => source,
            Err(code) => return terminal(db, Err(Fault::code(code)), Vec::new()).await,
        };
        if let Some(snapshot) = snapshot {
            return terminal(db, snapshot, Vec::new()).await;
        }
        state::lock(db, project).await?;
        let row = state::project(db, project).await?;
        let mut events = Vec::new();
        let value = match self.check(&row) {
            Ok(()) if method == Method::Commit => {
                self.commit(
                    db,
                    &row,
                    source.as_ref().ok_or(Error::Conflict)?,
                    &mut events,
                )
                .await
            }
            Ok(()) if method == Method::Rollback => self.rollback(db, &mut events).await,
            Ok(()) => Err(Error::Conflict.into()),
            Err(fault) => Err(fault),
        };
        terminal(db, value, events).await
    }

    async fn commit(
        &self,
        db: &mut PgConnection,
        row: &Value,
        bundle: &Bundle,
        events: &mut Vec<EventDraft>,
    ) -> Result<Value, Fault> {
        if let Some(result) = self.previous_import(db, bundle).await? {
            return Ok(result);
        }
        let epic = epic::validate_commit_epic(self, db, row, bundle).await?;
        let receipt = Uuid::new_v4().to_string();
        let created = materialize::Mapper::new(self.project, self.namespace(), &receipt, bundle)
            .apply(db, bundle, row, epic.as_deref(), self.actor)
            .await?;
        let audit = self.event(&receipt,"project_imported",1,
            json!({"source_namespace":self.namespace(),"source_sha256":bundle.source_hash,"authority":HISTORICAL}));
        let meta = json!({
            "source_namespace":self.namespace(), "source_sha256":bundle.source_hash,"source_schema":bundle.schema,
            "previous_project":{"next_ticket_number":row["next_ticket_number"],
                "next_epic_number":row["next_epic_number"],"next_triage_number":row["next_triage_number"]},
            "import_event":audit.id.to_string(),
            "origin":if self.proof.is_some() {"human_ui"} else {"agent"},
            "created_by":self.actor,"authority":HISTORICAL
        });
        // Rollback material is private and may exceed a single JSONB row.
        let payload = history::write_value(
            db,
            &json!({
                "created":created,"previous_project":meta["previous_project"],
                "files":bundle.files.iter().map(|file|file.review()).collect::<Vec<_>>(),
                "diagnostics":bundle.diagnostics,
            }),
        )
        .await?;
        let mut meta = meta;
        meta.as_object_mut()
            .ok_or(Error::Conflict)?
            .remove("previous_project");
        sqlx::query(
            "INSERT INTO checklist.workflow_records(id,project_id,revision,family,state,actor,created_at,details,payload_id)
             VALUES($1,$2,1,'import_receipt','committed',$3,statement_timestamp(),$4,$5)",
        ).bind(&receipt).bind(self.project).bind(self.actor).bind(meta).bind(payload).execute(&mut *db).await?;
        history::archive(db, self.project, &receipt, self.namespace(), bundle).await?;
        let post = state::digest(db, self.project, None).await?;
        sqlx::query("UPDATE checklist.workflow_records SET details=details||jsonb_build_object('post_digest',$3::text)
                     WHERE project_id=$1 AND id=$2 AND family='import_receipt'")
            .bind(self.project).bind(&receipt).bind(post).execute(db).await?;
        events.push(audit);
        let count = |table| created[table].as_array().map_or(0, Vec::len);
        let live_count: usize = created
            .as_object()
            .ok_or(Error::Conflict)?
            .values()
            .filter_map(Value::as_array)
            .map(Vec::len)
            .sum();
        Ok(
            json!({"receipt_id":receipt,"task_count":count("tickets"),"source_sha256":bundle.source_hash,
            "created_records":live_count+bundle.entries.len()+1,"authority":HISTORICAL}),
        )
    }

    async fn previous_import(
        &self,
        db: &mut PgConnection,
        bundle: &Bundle,
    ) -> Result<Option<Value>, Fault> {
        if let Some((id,state,hash)) = sqlx::query_as::<_, (String,Option<String>,Option<String>)>(
            "SELECT id::text,state,details->>'source_sha256'
             FROM checklist.workflow_records WHERE project_id=$1 AND family='import_receipt'
               AND details ? 'source_namespace' AND (details->>'source_namespace') COLLATE \"C\"=$2",
        ).bind(self.project).bind(self.namespace()).fetch_optional(&mut *db).await? {
            if state.as_deref() != Some("committed") || hash.as_deref() != Some(&bundle.source_hash) {
                return Err(Fault::code("IMPORT_SOURCE_CONFLICT"));
            }
            return Ok(Some(json!({"receipt_id":id,"source_replayed":true})));
        }
        Ok(None)
    }

    pub(super) async fn validate_destination(
        &self,
        db: &mut PgConnection,
        row: &Value,
        bundle: &Bundle,
        epic: Option<&str>,
    ) -> Result<(), Fault> {
        self.revision(row["revision"].as_i64())?;
        let destination = state::digest(db, self.project, None).await?;
        if self.command["preview_digest"] != self.digest(bundle, &destination, epic)? {
            return Err(Fault::code("IMPORT_PREVIEW_CHANGED"));
        }
        let blockers = materialize::blockers(db, self.project, bundle, epic).await?;
        if !blockers.is_empty() {
            let code = if blockers.iter().all(|reason| {
                reason.starts_with("epic_required:") || reason == "destination_epic_unavailable"
            }) {
                "EPIC_REQUIRED"
            } else {
                "IMPORT_MAPPING_REQUIRED"
            };
            // The commit refusal is written after the semantic savepoint rolls
            // back. Its inline summary points to the full list in Preview.
            return Err(Fault::Rule(
                code,
                json!({
                    "blocker_count":blockers.len(),
                    "blockers":blockers.iter().filter(|reason| reason.len() <= 1_000).take(10).collect::<Vec<_>>(),
                    "preview_digest":self.command["preview_digest"]
                }),
            ));
        }
        Ok(())
    }

    async fn rollback(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<EventDraft>,
    ) -> Result<Value, Fault> {
        let receipt = self.command["receipt_id"]
            .as_str()
            .ok_or(Error::InvalidInput)?;
        let (revision, private) = self.rollback_material(db, receipt).await?;
        history::remove(db, self.project, receipt).await?;
        materialize::remove(db, self.project, &private["created"]).await?;
        let previous = &private["previous_project"];
        sqlx::query(
            "UPDATE checklist.projects SET revision=revision+1,
               next_ticket_number=($2->>'next_ticket_number')::bigint,next_epic_number=($2->>'next_epic_number')::bigint,
               next_triage_number=($2->>'next_triage_number')::bigint,updated_at=statement_timestamp()
             WHERE id=$1",
        ).bind(self.project).bind(previous).execute(&mut *db).await?;
        sqlx::query(
            "UPDATE checklist.workflow_records SET revision=revision+1,state='rolled_back',
               details=details||jsonb_build_object('rolled_back_by',$3::text)
             WHERE project_id=$1 AND id=$2 AND family='import_receipt'",
        )
        .bind(self.project)
        .bind(receipt)
        .bind(self.actor)
        .execute(db)
        .await?;
        let revision = revision.checked_add(1).ok_or(Error::Conflict)?;
        events.push(self.event(
            receipt,
            "project_import_rolled_back",
            revision,
            json!({"preserved_managed_bytes":true}),
        ));
        Ok(
            json!({"receipt_id":receipt,"state":"rolled_back","revision":revision,"preserved_managed_bytes":true}),
        )
    }

    async fn rollback_material(
        &self,
        db: &mut PgConnection,
        receipt: &str,
    ) -> Result<(i64, Value), Fault> {
        let (revision, status, meta, payload): (i64, Option<String>, Value, Option<Uuid>) =
            sqlx::query_as(
                "SELECT revision::bigint,state,details,payload_id FROM checklist.workflow_records
             WHERE project_id=$1 AND id=$2 AND family='import_receipt'",
            )
            .bind(self.project)
            .bind(receipt)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)?;
        self.revision(Some(revision))?;
        let import_event = meta["import_event"]
            .as_str()
            .ok_or_else(|| Fault::code("IMPORT_ROLLBACK_CHANGED"))?;
        if status.as_deref() != Some("committed")
            || meta["post_digest"] != state::digest(db, self.project, Some(import_event)).await?
        {
            return Err(Fault::code("IMPORT_ROLLBACK_CHANGED"));
        }
        let audit_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.events WHERE project_id=$1 AND id=$2 AND entity_id=$3 AND kind='project_imported')",
        ).bind(self.project).bind(import_event).bind(receipt).fetch_one(&mut *db).await?;
        if !audit_exists {
            return Err(Fault::code("IMPORT_ROLLBACK_CHANGED"));
        }
        let private = read_receipt_payload(db, payload.ok_or(Error::Conflict)?).await?;
        Ok((revision, private))
    }

    fn revision(&self, actual: Option<i64>) -> Result<(), Fault> {
        if self.command["expected_revision"].as_i64() != actual {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        Ok(())
    }

    fn event(&self, receipt: &str, kind: &str, revision: i64, payload: Value) -> EventDraft {
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(self.project.into()),
            entity_id: Some(receipt.into()),
            actor: self.actor.into(),
            kind: kind.into(),
            entity_kind: Some("import_receipt".into()),
            entity_revision: Some(revision),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: self.proof,
            payload,
        }
    }
}

pub async fn admit(
    db: &mut PgConnection,
    project: &str,
    method: Method,
    args: &Value,
    proof: Option<Uuid>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let row = state::project(db, project).await?;
    if proof.is_none() && row["agent_rule_changes"] != "allowed" {
        return Err(Error::Unauthorized);
    }
    Ok(TransactionWork::new(CommandOutcome::Queue {
        intent: ReceiptBody::Inline(json!({
            "method":method.name(),"project_id":project,"owner_proof_id":proof,"args":args
        })),
    }))
}

async fn terminal(
    db: &mut PgConnection,
    result: Result<Value, Fault>,
    events: Vec<EventDraft>,
) -> Result<TransactionWork<Terminal>, Error> {
    let outcome = match result {
        Ok(value) => {
            if serde_json::to_vec(&value)
                .map_err(|_| Error::InvalidInput)?
                .len()
                > checklist_domain::project_transfer::MAX_DOCUMENT
            {
                Terminal::Failure {
                    code: "RESULT_TOO_LARGE".into(),
                    body: None,
                }
            } else {
                Terminal::Success(body_for_storage(db, &value).await?)
            }
        }
        Err(Fault::Rule(code, details)) => Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        },
        Err(Fault::Store(error)) => return Err(error),
    };
    Ok(TransactionWork {
        outcome,
        events,
        wake_jobs: false,
        protected_refcount: 0,
    })
}

pub fn validate(method: Method, project: &str, args: &Value) -> Result<(), Error> {
    let fields = match method {
        Method::Preview => &[
            "staged_upload",
            "source_format",
            "source_namespace",
            "epic_id",
        ][..],
        Method::Commit => &[
            "staged_upload",
            "source_format",
            "source_namespace",
            "epic_id",
            "expected_revision",
            "preview_digest",
        ],
        Method::Rollback => &["receipt_id", "expected_revision"],
        Method::Receipt => &["receipt_id"],
        Method::Export => &[],
    };
    let invalid = !identifier_valid(project)
        || args
            .as_object()
            .is_none_or(|object| object.keys().any(|field| !fields.contains(&field.as_str())));
    if invalid {
        return Err(Error::InvalidInput);
    }
    if matches!(method, Method::Preview | Method::Commit)
        && (string(&args["source_format"], 100).is_none()
            || string(&args["source_namespace"], 500).is_none()
            || !args["staged_upload"].as_str().is_some_and(opaque)
            || args
                .get("epic_id")
                .is_some_and(|v| !v.as_str().is_some_and(identifier_valid)))
    {
        return Err(Error::InvalidInput);
    }
    if matches!(method, Method::Commit | Method::Rollback)
        && args["expected_revision"]
            .as_i64()
            .is_none_or(|revision| revision <= 0)
    {
        return Err(Error::InvalidInput);
    }
    if matches!(method, Method::Receipt | Method::Rollback)
        && !args["receipt_id"].as_str().is_some_and(identifier_valid)
    {
        return Err(Error::InvalidInput);
    }
    if method == Method::Commit && !args["preview_digest"].as_str().is_some_and(is_digest) {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn opaque(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !matches!(value, "." | "..")
}
