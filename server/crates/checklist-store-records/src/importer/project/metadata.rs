use super::{
    Page, opt_pg_text, pg_text,
    receipts::{optional_time, read_metadata},
    split,
};
use crate::importer::{Error, Importer, Result, bundle::integer, digest_text};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

impl Importer {
    pub(super) async fn project_required_metadata(&self, db: &mut PgConnection) -> Result<()> {
        if let Some(source) = singleton(db, "checklist-orchestrator-designation").await? {
            self.project_designation(db, &source).await?;
        }
        let settings = singleton(db, "backup-retention-settings").await?;
        let current = singleton(db, "preupgrade_snapshot").await?;
        let historical =
            read_metadata(db, "backup-protected-history", "backup-protected-history").await?;
        if settings.is_some() || current.is_some() || historical.is_some() {
            self.project_backup_settings(db, settings.unwrap_or_default(), current, historical)
                .await?;
        }
        if let Some(source) = singleton(db, "restore_receipt").await? {
            if source["format"] != 1
                || source["state"] != "complete"
                || uuid(&source["incarnation"])? != self.bundle.incarnation
                || source["dispatch"] != "quarantined"
            {
                return Err(Error::Invalid("legacy recovery boundary"));
            }
            uuid(&source["command_id"])?;
            digest_text(pg_text(&source["manifest_sha256"])?)?;
            digest_text(pg_text(&source["intent_digest"])?)?;
            let restored = optional_time(&source["restored_at"])?
                .ok_or(Error::Invalid("legacy restore time"))?;
            save_history(
                db,
                "legacy_application_restore",
                self.bundle.incarnation,
                Some(restored),
                opt_pg_text(&source["principal"])?,
                &source,
            )
            .await?;
        }
        project_managed_loss(db).await?;
        Ok(())
    }

    async fn project_backup_settings(
        &self,
        db: &mut PgConnection,
        source: Value,
        current: Option<Value>,
        historical: Option<Value>,
    ) -> Result<()> {
        let newest = source
            .get("newest_count")
            .map(integer)
            .transpose()?
            .unwrap_or(5);
        let daily = source
            .get("daily_days")
            .map(integer)
            .transpose()?
            .unwrap_or(7);
        if !(1..=1000).contains(&newest) || !(0..=366).contains(&daily) {
            return Err(Error::Invalid("legacy backup retention settings"));
        }
        let pins = match source.get("pins") {
            None => Vec::new(),
            Some(Value::Array(pins)) => pins
                .iter()
                .map(|pin| {
                    let manifest = pg_text(&pin["manifest_sha256"])?;
                    digest_text(manifest)?;
                    Ok(json!({"manifest_sha256": manifest}))
                })
                .collect::<Result<Vec<_>>>()?,
            _ => return Err(Error::Invalid("legacy backup pins")),
        };
        let current = current.as_ref().map(upgrade_protection).transpose()?;
        let historical = match historical {
            None => Vec::new(),
            Some(Value::Array(rows)) => rows
                .iter()
                .map(upgrade_protection)
                .collect::<Result<Vec<_>>>()?,
            _ => return Err(Error::Invalid("legacy backup protection history")),
        };
        let history = json!({
            "newest_count": newest, "daily_days": daily, "daily_timezone": "UTC",
            "automatic_prune": source["automatic_prune"], "owner_confirmed": source["owner_confirmed"],
            "owner_confirmation": source["owner_confirmation"], "pins": pins,
            "upgrade_protection": {"current": current, "historical": historical}
        });
        save_history(
            db,
            "legacy_backup_retention",
            self.bundle.incarnation,
            optional_time(&source["owner_confirmation"]["confirmed_at"])?,
            opt_pg_text(&source["owner_confirmation"]["principal"])?,
            &history,
        )
        .await?;
        Ok(())
    }

    async fn project_designation(&self, db: &mut PgConnection, source: &Value) -> Result<()> {
        let revision = integer(&source["revision"])?;
        let grant = uuid(&source["grantID"])?;
        let confirmation = sequence(&source["confirmationSequence"])?;
        let revocation = sequence(&source["lastRevocationSequence"])?;
        if revision < 0
            || grant.is_nil()
            || confirmation
                .into_iter()
                .chain(revocation)
                .any(|n| n > self.bundle.high_water)
        {
            return Err(Error::Invalid("legacy orchestrator frontier"));
        }
        // The Swift restore fence can retain a designation from an older incarnation.
        // Its history remains attributable and never becomes a current server grant.
        uuid(&source["incarnation"])?;
        let registration = &source["registration"];
        let session = registration.get("sessionID").map(pg_text).transpose()?;
        let home = designation_home(db, registration, session).await?;
        let answer: Option<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('project_id',r.project_id,'request_id',r.request_id,
                 'response_id',r.id,'text', a.payload->'owner_confirmation'->'answer_text',
                 'answered_at',coalesce(a.payload->'owner_confirmation'->'answered_at',to_jsonb(r.created_at)))
             FROM checklist.events e
             JOIN checklist.request_responses r ON r.project_id=e.project_id
                 AND r.request_id=e.payload->>'request_id' AND r.id=e.payload->>'response_id'
             JOIN checklist.human_requests h ON (h.project_id,h.id)=(r.project_id,r.request_id)
             JOIN checklist.events a ON a.project_id=e.project_id AND a.kind='checklist_orchestrator_answer_applied'
                 AND a.payload->>'request_id'=r.request_id AND a.payload->>'response_id'=r.id
             WHERE e.seq=$1 AND e.kind='human_request_answered' AND e.actor LIKE '%:owner'
                 AND e.entity_id=h.task_id AND e.payload->'complete'='true'::jsonb
                 AND e.payload->>'form_revision'=r.form_revision::text AND r.origin='legacy_human'
                 AND a.payload->>'session_id'=$2 AND a.payload->>'designation_revision'=$3::text
             ORDER BY a.seq DESC LIMIT 1",
        ).bind(confirmation).bind(session).bind(revision.to_string()).fetch_optional(&mut *db).await?;
        let history = json!({"source_incarnation": source["incarnation"], "home_project_id": home,
            "registration": registration, "owner_answer": answer});
        sqlx::query(
            "INSERT INTO checklist.orchestrator_head (revision,grant_id,confirmation_seq,last_revocation_seq)
             VALUES ($1,$2,$3,$4)",
        ).bind(revision).bind(grant).bind(confirmation).bind(revocation).execute(&mut *db).await?;
        save_history(
            db,
            "legacy_orchestrator_designation",
            self.bundle.incarnation,
            None,
            None,
            &history,
        )
        .await?;
        Ok(())
    }
}

async fn project_managed_loss(db: &mut PgConnection) -> Result<()> {
    let mut page = Page::new("records/metadata--storage-managed-loss.ndjson");
    while let Some(rows) = page.next(db).await? {
        for row in rows {
            let key = pg_text(&row.key[0])?;
            let body = &row.body["value"];
            if !key.starts_with("storage-managed-loss:") || !body.is_object() {
                return Err(Error::Invalid("managed loss history"));
            }
            let (inline, payload) = split(db, body).await?;
            sqlx::query(
                "INSERT INTO checklist.workflow_records
                 (id,project_id,task_id,family,revision,state,details,payload_id)
                 SELECT $1,p.id,t.id,'legacy_managed_loss',1,'historical',COALESCE($4,'{}'::jsonb),$5
                 FROM (SELECT 1) source
                 LEFT JOIN checklist.projects p ON p.id=$2
                 LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(p.id,$3)",
            ).bind(key).bind(opt_pg_text(&body["project_id"])?).bind(opt_pg_text(&body["task_id"])?)
                .bind(inline).bind(payload).execute(&mut *db).await?;
        }
    }
    Ok(())
}

async fn designation_home(
    db: &mut PgConnection,
    registration: &Value,
    session: Option<&str>,
) -> Result<Option<String>> {
    if let Some(project) = registration.get("projectID") {
        Ok(Some(pg_text(project)?.into()))
    } else {
        Ok(sqlx::query_scalar(
            "SELECT details->>'project_id' FROM checklist.sessions
                 WHERE id=$1 AND jsonb_typeof(details->'project_id')='string'",
        )
        .bind(session)
        .fetch_optional(&mut *db)
        .await?)
    }
}

fn upgrade_protection(source: &Value) -> Result<Value> {
    let proof = source
        .as_object()
        .ok_or(Error::Invalid("legacy backup protection receipt"))?;
    if let Some(manifest) = proof.get("manifest_sha256") {
        digest_text(pg_text(manifest)?)?;
    }
    Ok(Value::Object(
        [
            "operation_id",
            "manifest_sha256",
            "source_fingerprint",
            "target_migration_checksum",
            "protected",
            "prepared_online",
        ]
        .into_iter()
        .filter_map(|key| proof.get(key).map(|value| (key.to_owned(), value.clone())))
        .collect(),
    ))
}

async fn save_history(
    db: &mut PgConnection,
    family: &str,
    incarnation: Uuid,
    at: Option<time::OffsetDateTime>,
    actor: Option<&str>,
    details: &Value,
) -> Result<()> {
    let (inline, payload) = split(db, details).await?;
    sqlx::query(
        "INSERT INTO checklist.workflow_records (id,family,revision,state,created_at,actor,details,payload_id)
         VALUES ($1,$2,1,'historical',$3,$4,COALESCE($5,'{}'::jsonb),$6)",
    )
    .bind(format!("{family}:{incarnation}"))
    .bind(family)
    .bind(at)
    .bind(actor)
    .bind(inline)
    .bind(payload)
    .execute(db)
    .await?;
    Ok(())
}

async fn singleton(db: &mut PgConnection, key: &str) -> Result<Option<Value>> {
    let value = read_metadata(db, key, key).await?;
    if value.as_ref().is_some_and(|v| !v.is_object()) {
        return Err(Error::Invalid("historical singleton metadata"));
    }
    Ok(value)
}

fn uuid(value: &Value) -> Result<Uuid> {
    Uuid::parse_str(pg_text(value)?).map_err(|_| Error::Invalid("legacy metadata UUID"))
}

fn sequence(value: &Value) -> Result<Option<i64>> {
    if value.is_null() {
        return Ok(None);
    }
    let value = integer(value)?;
    if value <= 0 {
        return Err(Error::Invalid("legacy orchestrator event sequence"));
    }
    Ok(Some(value))
}
