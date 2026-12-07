use super::measurements::observe;
use super::{Digest, Error, Importer, Result, bundle::Line, canonical, digest};
use checklist_move_json::{self as wire, frame::literal_reference};
use sqlx::{PgConnection, Postgres, Transaction, types::Json};
use std::collections::BTreeMap;
use std::time::Instant;

mod metadata;
pub(super) mod preflight;
mod receipts;
mod records;
mod target;

use target::{Target, WriteQuery as _};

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
            "checklist-move-projection-v9",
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
        let mut months = BTreeMap::new();
        let roles = partition_roles(tx).await?;
        Page::new("records/events--events.ndjson")
            .each(tx, async |db, row| {
                project_event(db, &row, &mut months, roles.as_ref()).await
            })
            .await
    }
}

async fn partition_roles(db: &mut PgConnection) -> Result<Option<(String, String)>> {
    Ok(sqlx::query_as(include_str!(
        "statements/partition_roles_select_pg_class.sql"
    ))
    .fetch_optional(db)
    .await?)
}

async fn project_event(
    tx: &mut PgConnection,
    row: &Line,
    months: &mut BTreeMap<(i32, time::Month), ()>,
    roles: Option<&(String, String)>,
) -> Result<()> {
    let at = event_time(row)?;
    let month = (at.year(), at.month());
    if let std::collections::btree_map::Entry::Vacant(entry) = months.entry(month) {
        create_month(tx, month, roles).await?;
        entry.insert(());
    }
    project_event_row(&mut Target::Live(tx), row, at).await
}

async fn project_event_row(
    target: &mut Target<'_>,
    row: &Line,
    at: time::OffsetDateTime,
) -> Result<()> {
    use super::bundle::integer;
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
    let known = super::bundle::event::known_event(row)?;
    if data.get("origin").and_then(|v| v.as_str()) == Some("owner_verified") {
        data.insert("origin".into(), "legacy_human".into());
    }
    sqlx::query(include_str!("project/sql/event.sql"))
        .bind(id)
        .bind(seq)
        .bind(at)
        .bind(project)
        .bind(entity)
        .bind(actor)
        .bind(kind)
        .bind(known)
        .bind(sql_json(&payload))
        .write(target)
        .await?;
    epic_proof(target, "event", id, project, row, &payload).await?;
    Ok(())
}

fn event_time(row: &Line) -> Result<time::OffsetDateTime> {
    use super::bundle::{text_key, timestamp};
    let at = timestamp(text_key(&row.body["occurred_at"])?)?;
    if !(1..=9998).contains(&at.year()) {
        return Err(Error::Invalid("event partition year"));
    }
    Ok(at)
}

async fn create_month(
    db: &mut PgConnection,
    (year, month): (i32, time::Month),
    roles: Option<&(String, String)>,
) -> Result<()> {
    use time::{Date, Month};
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

    async fn each(
        mut self,
        db: &mut PgConnection,
        mut project: impl for<'a> AsyncFnMut(&'a mut PgConnection, Line) -> Result<()>,
    ) -> Result<()> {
        while let Some(lines) = self.next(db).await? {
            for row in lines {
                project(db, row).await?;
            }
        }
        Ok(())
    }

    async fn next(&mut self, db: &mut PgConnection) -> Result<Option<Vec<Line>>> {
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

async fn source_row(
    db: &mut Target<'_>,
    table: &str,
    family: &str,
    id: &str,
) -> Result<Option<Line>> {
    use target::ReadScalar as _;
    let namespaced = id
        .strip_prefix(family)
        .is_some_and(|suffix| suffix.starts_with(':'));
    let label = if table == "metadata" && namespaced {
        &id[..=family.len()]
    } else {
        family
    };
    if let Some(source) = db.source() {
        return source.find(label, id);
    }
    let raw: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT line FROM checklist.move_import_rows WHERE part IN ($1,$2) AND identity=$3",
    )
    .bind(checklist_move_json::inventory::stream_path(table, label))
    .bind(checklist_move_json::inventory::historical_stream_path(
        table, label,
    ))
    .bind(canonical(&(table, [id]))?)
    .read(db)
    .await?;
    raw.as_deref().map(read_projected_line).transpose()
}

fn read_projected_line(line: &[u8]) -> Result<Line> {
    observe(|stats| {
        stats.projection_rows += 1;
        stats.projection_read_bytes += line.len() as u64;
    });
    super::parse(line)
}

pub(super) fn pg_text(value: &serde_json::Value) -> Result<&str> {
    wire::frame::postgres_text(value).map_err(Error::from)
}

pub(super) fn opt_pg_text(value: &serde_json::Value) -> Result<Option<&str>> {
    (!value.is_null()).then(|| pg_text(value)).transpose()
}

fn sql_json(value: &serde_json::Value) -> Json<wire::WireValue<'_>> {
    Json(wire::exact(value))
}

async fn split<'a>(
    db: &mut Target<'_>,
    value: &'a serde_json::Value,
) -> Result<(Option<Json<wire::WireValue<'a>>>, Option<uuid::Uuid>)> {
    let bytes = wire::payload(value).map_err(Error::Invalid)?;
    if bytes.len() <= wire::limits::get("inline_payload_bytes") {
        return Ok((Some(sql_json(value)), None));
    }
    if bytes.len() > wire::limits::get("logical_payload_bytes") {
        return Err(Error::Invalid("logical payload exceeds the target limit"));
    }
    let id = uuid::Uuid::new_v4();
    let parts = bytes.chunks(wire::limits::get("payload_part_bytes"));
    sqlx::query("INSERT INTO checklist.payloads (id,bytes,sha256,part_count) VALUES ($1,$2,$3,$4)")
        .bind(id)
        .bind(bytes.len() as i64)
        .bind(&digest(&bytes)[..])
        .bind(parts.len() as i32)
        .write(db)
        .await?;
    for (ordinal, data) in parts.enumerate() {
        sqlx::query(
            "INSERT INTO checklist.payload_parts (payload_id,ordinal,data) VALUES ($1,$2,$3)",
        )
        .bind(id)
        .bind(ordinal as i32)
        .bind(data)
        .write(db)
        .await?;
        observe(|stats| {
            stats.payload_bytes += data.len() as u64;
            stats.database_part(data.len());
        });
    }
    Ok((None, Some(id)))
}

async fn epic_proof(
    db: &mut Target<'_>,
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
        sqlx::query(include_str!(
            "statements/epic_proof_insert_epic_unproven_sources.sql"
        ))
        .bind(kind)
        .bind(id)
        .bind(project)
        .bind(reason)
        .write(db)
        .await?;
    }
    if !candidates.is_empty() {
        sqlx::query(include_str!(
            "statements/epic_proof_insert_epic_incoming_refs.sql"
        ))
        .bind(kind)
        .bind(id)
        .bind(project)
        .bind(&candidates)
        .write(db)
        .await?;
    }
    Ok(())
}
