use super::measurements::observe;
use super::{Digest, Error, Importer, Result, bundle::Line, canonical, digest};
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::BTreeMap;
use std::time::Instant;

mod metadata;
mod receipts;
mod records;

impl Importer {
    /// Build application projections after all streams and object bytes are
    /// sealed. Any unmapped or inconsistent business state leaves the
    /// destination importing, with its staged source rows available to review.
    pub async fn project(&self) -> Result<Digest> {
        let move_lock = self.lock_move().await?;
        let result = self.project_locked().await;
        move_lock.release_now().await?;
        result
    }

    async fn project_locked(&self) -> Result<Digest> {
        self.stage_all().await?;
        let started = Instant::now();
        let existing = self.existing_projection().await?;
        observe(|stats| stats.database += started.elapsed());
        if let Some(projected) = existing {
            observe(|stats| stats.projection_reused = true);
            return Ok(projected);
        }
        self.prepare_managed_references().await?;

        let started = Instant::now();
        let projected = self.projection_digest()?;
        let charge = self.projection_charge()?;
        let mut tx = self.begin_importing().await?;
        self.reserve(&mut tx, charge).await?;
        tx.commit().await?;

        let mut tx = self.begin_importing().await?;
        self.project_sources(&mut tx).await?;
        self.record_projection(&mut tx, projected).await?;
        self.fence.recheck()?;
        tx.commit().await?;
        observe(|stats| stats.database += started.elapsed());
        Ok(projected)
    }

    async fn existing_projection(&self) -> Result<Option<Digest>> {
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        self.require_parts(&mut tx).await?;
        let projected: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT projected_digest::bytea FROM checklist.move_import")
                .fetch_one(&mut *tx)
                .await?;
        if let Some(projected) = projected {
            if mode != "read_only" {
                return Err(Error::Fenced);
            }
            let digest = projected
                .try_into()
                .map_err(|_| Error::Unproved("projection digest"))?;
            if digest != self.projection_digest()? {
                return Err(Error::Conflict("stored projection version or inputs"));
            }
            tx.commit().await?;
            return Ok(Some(digest));
        }
        if mode != "importing" {
            return Err(Error::Fenced);
        }
        tx.commit().await?;
        Ok(None)
    }

    async fn project_sources(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        // Allocate above every captured ordinal, including already retired
        // records. ALTER SEQUENCE RESTART takes effect only at transaction commit.
        sqlx::raw_sql(include_str!("allocation.sql"))
            .execute(&mut **tx)
            .await?;
        self.project_records(tx)
            .await
            .map_err(|error| error.at("records"))?;
        self.project_receipts(tx)
            .await
            .map_err(|error| error.at("command receipts"))?;
        self.project_events(tx)
            .await
            .map_err(|error| error.at("events"))?;
        self.project_orchestrations(tx)
            .await
            .map_err(|error| error.at("Triage history"))?;
        self.project_required_metadata(tx)
            .await
            .map_err(|error| error.at("required metadata"))?;
        self.project_operations(tx)
            .await
            .map_err(|error| error.at("operations"))?;
        self.project_backup_history(tx)
            .await
            .map_err(|error| error.at("backup history"))?;
        self.project_storage(tx)
            .await
            .map_err(|error| error.at("storage references"))?;
        sqlx::raw_sql(include_str!("project/indexes.sql"))
            .execute(&mut **tx)
            .await?;
        sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
            .execute(&mut **tx)
            .await?;

        Ok(())
    }

    fn projection_digest(&self) -> Result<Digest> {
        let part_digests = self
            .bundle
            .files
            .iter()
            .map(|(name, part)| {
                Ok((
                    name,
                    part.digest()?,
                    part.record_count.to_string(),
                    part.bytes()?.to_string(),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(digest(&canonical(&(
            "checklist-move-projection-v6",
            self.destination,
            self.bundle.manifest,
            self.bundle.snapshot,
            self.bundle.high_water.to_string(),
            part_digests,
        ))?))
    }

    async fn record_projection(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        projected: Digest,
    ) -> Result<()> {
        sqlx::query("UPDATE checklist.move_import SET projected_digest=$1")
            .bind(&projected[..])
            .execute(&mut **tx)
            .await?;
        sqlx::query(
            "INSERT INTO checklist.promotion_boundary (source_snapshot_id,source_fence_id,target_incarnation)
             VALUES ($1,$2,$3)",
        ).bind(&self.bundle.snapshot[..]).bind(self.bundle.fence).bind(self.destination.incarnation)
            .execute(&mut **tx).await?;
        sqlx::query("UPDATE checklist.installation SET event_head=$1, admission_mode='read_only'")
            .bind(self.bundle.high_water.max(self.bundle.event_head))
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn project_events(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        let mut page = Page::new("records/events--events.ndjson");
        let mut months = BTreeMap::new();
        let roles = partition_roles(tx).await?;
        while let Some(lines) = page.next(tx).await? {
            for row in lines {
                project_event(tx, &row, &mut months, roles.as_ref()).await?;
            }
        }
        Ok(())
    }
}

async fn partition_roles(db: &mut PgConnection) -> Result<Option<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT pg_get_userbyid(relowner)::text,current_setting('role')
         FROM pg_class WHERE oid='checklist.events'::regclass
           AND pg_get_userbyid(relowner)<>current_user",
    )
    .fetch_optional(db)
    .await?)
}

async fn project_event(
    tx: &mut Transaction<'_, Postgres>,
    row: &Line,
    months: &mut BTreeMap<(i32, time::Month), ()>,
    roles: Option<&(String, String)>,
) -> Result<()> {
    use super::bundle::{integer, text_key, timestamp};
    let at = timestamp(text_key(&row.body["occurred_at"])?)?;
    let month = (at.year(), at.month());
    if let std::collections::btree_map::Entry::Vacant(entry) = months.entry(month) {
        create_month(tx, month, roles).await?;
        entry.insert(());
    }
    let seq = integer(&row.key[0])?;
    let id = pg_text(&row.key[1])?;
    let project = opt_pg_text(&row.body["project_id"])?;
    let entity = opt_pg_text(&row.body["entity_id"])?;
    let actor = pg_text(&row.body["actor"])?;
    let kind = pg_text(&row.body["kind"])?;
    let mut payload = row.body["data"].clone();
    let data = payload
        .as_object_mut()
        .ok_or(Error::Invalid("event payload object"))?;
    // Swift can scope an event to a project without an entity, as
    // with backup history. Conversations need a participant check.
    let known = row.known_event()?;
    if data.get("origin").and_then(|v| v.as_str()) == Some("owner_verified") {
        data.insert("origin".into(), "legacy_human".into());
    }
    sqlx::query(
                    "WITH reserve AS (
                         INSERT INTO checklist.event_ids (id,seq,occurred_at) VALUES ($1,$2,$3) RETURNING id
                     ), scope AS (
                        SELECT CASE
                          WHEN NOT $8 OR $4::text IS NULL THEN 'owner'
                          WHEN $5::text IS NULL THEN 'project'
                          WHEN EXISTS (SELECT FROM checklist.conversations WHERE project_id=$4 AND id=$5)
                            THEN 'conversation'
                          WHEN $5=$4
                            OR EXISTS (SELECT FROM checklist.tickets WHERE project_id=$4 AND id=$5)
                            OR EXISTS (SELECT FROM checklist.triages WHERE project_id=$4 AND id=$5)
                            OR EXISTS (SELECT FROM checklist.epics WHERE project_id=$4 AND id=$5)
                            THEN 'project'
                          ELSE 'owner' END AS visibility
                     ) INSERT INTO checklist.events
                           (id,seq,occurred_at,project_id,entity_id,actor,kind,visibility,visibility_key,payload)
                     SELECT reserve.id,$2,$3,$4,$5,$6,$7,scope.visibility,
                            CASE WHEN scope.visibility='conversation' THEN $5 END,$9 FROM reserve,scope",
                ).bind(id).bind(seq).bind(at).bind(project).bind(entity).bind(actor).bind(kind)
                    .bind(known).bind(&payload).execute(&mut **tx).await?;
    epic_proof(tx, "event", id, project, row, &payload).await?;
    Ok(())
}

async fn create_month(
    db: &mut PgConnection,
    (year, month): (i32, time::Month),
    roles: Option<&(String, String)>,
) -> Result<()> {
    use time::{Date, Month};
    if !(1..=9998).contains(&year) {
        return Err(Error::Invalid("event partition year"));
    }
    let first = Date::from_calendar_date(year, month, 1)
        .map_err(|_| Error::Invalid("event partition date"))?;
    let next =
        Date::from_calendar_date(year + i32::from(month == Month::December), month.next(), 1)
            .map_err(|_| Error::Invalid("event partition date"))?;
    let table = format!("events_{year:04}_{:02}", u8::from(month));
    // All interpolated pieces derive from a validated UTC month, never input text.
    let ddl = format!(
        "CREATE TABLE IF NOT EXISTS checklist.{table} PARTITION OF checklist.events
            FOR VALUES FROM ('{first} 00:00:00+00') TO ('{next} 00:00:00+00')",
    );
    // PostgreSQL chooses the creation ACL from the effective role. Scope
    // the switch to the DDL and let transaction rollback undo it on failure.
    if let Some((owner, _)) = roles {
        set_partition_role(db, owner).await?;
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(ddl))
        .execute(&mut *db)
        .await?;
    if let Some((_, previous)) = roles {
        set_partition_role(db, previous).await?;
    }
    Ok(())
}

async fn set_partition_role(db: &mut PgConnection, role: &str) -> Result<()> {
    sqlx::query("SELECT set_config('role',$1,true)")
        .bind(role)
        .execute(db)
        .await?;
    Ok(())
}

/// Read one private source stream in stable order. Each query's memory is
/// bounded by the requested page size times the maximum input line size.
pub(super) struct Page {
    path: String,
    after: i64,
}

impl Page {
    pub(super) fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            after: 0,
        }
    }

    pub(super) async fn next(&mut self, db: &mut PgConnection) -> Result<Option<Vec<Line>>> {
        let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT ordinal,line FROM checklist.move_import_rows
             WHERE part=$1 AND ordinal>$2 ORDER BY ordinal LIMIT 8",
        )
        .bind(&self.path)
        .bind(self.after)
        .fetch_all(db)
        .await?;
        let Some((last, _)) = rows.last() else {
            return Ok(None);
        };
        self.after = *last;
        rows.into_iter()
            .map(|(_, line)| read_projected_line(&line))
            .collect::<Result<Vec<_>>>()
            .map(Some)
    }
}

fn read_projected_line(line: &[u8]) -> Result<Line> {
    observe(|stats| {
        stats.projection_rows += 1;
        stats.projection_read_bytes += line.len() as u64;
    });
    super::parse(line)
}

pub(super) fn pg_text(value: &serde_json::Value) -> Result<&str> {
    let value = super::bundle::text_key(value)?;
    if value.len() > 512 || value.contains('\0') {
        return Err(Error::Unproved(
            "source identity cannot be represented in PostgreSQL",
        ));
    }
    Ok(value)
}

pub(super) fn opt_pg_text(value: &serde_json::Value) -> Result<Option<&str>> {
    if value.is_null() {
        Ok(None)
    } else {
        pg_text(value).map(Some)
    }
}

pub(super) async fn split<'a>(
    db: &mut PgConnection,
    value: &'a serde_json::Value,
) -> Result<(Option<&'a serde_json::Value>, Option<uuid::Uuid>)> {
    let bytes = canonical(value)?;
    if bytes.len() <= 120 * 1024 {
        return Ok((Some(value), None));
    }
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(Error::Invalid("logical payload exceeds the target limit"));
    }
    let id = uuid::Uuid::new_v4();
    let parts = bytes.chunks(262_144);
    sqlx::query("INSERT INTO checklist.payloads (id,bytes,sha256,part_count) VALUES ($1,$2,$3,$4)")
        .bind(id)
        .bind(bytes.len() as i64)
        .bind(&digest(&bytes)[..])
        .bind(parts.len() as i32)
        .execute(&mut *db)
        .await?;
    for (ordinal, data) in parts.enumerate() {
        sqlx::query(
            "INSERT INTO checklist.payload_parts (payload_id,ordinal,data) VALUES ($1,$2,$3)",
        )
        .bind(id)
        .bind(ordinal as i32)
        .bind(data)
        .execute(&mut *db)
        .await?;
        observe(|stats| {
            stats.payload_bytes += data.len() as u64;
            stats.database_part(data.len());
        });
    }
    Ok((None, Some(id)))
}

async fn epic_proof(
    db: &mut PgConnection,
    kind: &str,
    id: &str,
    project: Option<&str>,
    row: &Line,
    payload: &serde_json::Value,
) -> Result<()> {
    let mut pending = vec![payload];
    let mut candidates = Vec::new();
    while let Some(part) = pending.pop() {
        match part {
            serde_json::Value::Array(items) => pending.extend(items),
            serde_json::Value::Object(fields) => {
                pending.extend(fields.values());
                candidates.extend(
                    fields
                        .keys()
                        .map(String::as_str)
                        .filter(|s| literal_reference(s)),
                );
            }
            serde_json::Value::String(text) if literal_reference(text) => candidates.push(text),
            _ => {}
        }
    }
    let reason = if payload["status_only"] == true {
        Some("invalid_payload")
    } else {
        row.source_epic_payload
            .as_str()
            .filter(|state| *state != "valid")
    };
    if let Some(reason) = reason {
        sqlx::query(
            "INSERT INTO checklist.epic_unproven_sources (source_kind,source_id,source_project_id,reason)
             VALUES ($1,$2,$3,$4)
             ON CONFLICT (source_project_id,source_kind,source_id) DO UPDATE SET reason=EXCLUDED.reason",
        ).bind(kind).bind(id).bind(project).bind(reason).execute(&mut *db).await?;
    }
    if !candidates.is_empty() {
        sqlx::query(
            "INSERT INTO checklist.epic_incoming_refs (source_kind,source_id,source_project_id,target)
             SELECT DISTINCT $1,$2,$3,e.id FROM checklist.epics e WHERE e.id::text=ANY($4::text[])
             ON CONFLICT DO NOTHING",
        ).bind(kind).bind(id).bind(project).bind(&candidates).execute(db).await?;
    }
    Ok(())
}

fn literal_reference(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.contains('\0')
}
