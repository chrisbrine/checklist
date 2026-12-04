use super::{
    Error, Importer, Result,
    budget::stream_charge,
    bundle::{self, Blob, Family, Line},
    measurements::observe,
    objects::ObjectPhase,
};
use ring::digest::{Context, SHA256};
use sqlx::{Postgres, Transaction, postgres::PgCopyIn};
use std::{collections::BTreeMap, fs::File, io::BufReader, time::Instant};

impl Importer {
    pub(super) async fn pin(&self) -> Result<()> {
        self.fence.recheck()?;
        let (mut tx, mode) = self.begin().await?;
        let started: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM checklist.move_import)")
            .fetch_one(&mut *tx)
            .await?;
        if started {
            self.require_capture(&mut tx).await?;
            if !matches!(mode.as_str(), "importing" | "read_only") {
                return Err(Error::Fenced);
            }
            tx.commit().await?;
            return Ok(());
        }
        if mode != "importing" {
            return Err(Error::Fenced);
        }
        let pristine: bool = sqlx::query_scalar(
            "SELECT NOT (EXISTS (SELECT FROM checklist.promotion_boundary)
              OR EXISTS (SELECT FROM checklist.projects)
              OR EXISTS (SELECT FROM checklist.event_ids)
              OR EXISTS (SELECT FROM checklist.sessions)
              OR EXISTS (SELECT FROM checklist.commands)
              OR EXISTS (SELECT FROM checklist.issuer_bindings)
              OR EXISTS (SELECT FROM checklist.objects)
              OR EXISTS (SELECT FROM checklist.worker_jobs))
              AND (SELECT event_head=0 AND event_floor=0 FROM checklist.installation)",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !pristine {
            return Err(Error::Unproved("empty isolated destination"));
        }
        if self.first_pass_budget()? >= self.staging_budget {
            return Err(Error::StagingBudget);
        }
        sqlx::query(
            "INSERT INTO checklist.move_import (target_incarnation,source_incarnation,source_snapshot,
                source_fence,manifest_digest,target_build,bucket,source_fence_digest,source_capture_manifest,
                object_namespace,staging_budget,reserved_bytes,namespace_token)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
        )
            .bind(self.destination.incarnation).bind(self.bundle.incarnation).bind(&self.bundle.snapshot[..])
            .bind(self.bundle.fence).bind(&self.bundle.manifest[..]).bind(&self.destination.build[..])
            .bind(self.objects.exact.bucket()).bind(&self.fence.exact[..]).bind(&self.capture_manifest[..])
            .bind(&self.objects.namespace[..]).bind(self.staging_budget).bind(self.bundle.manifest_bytes)
            .bind(uuid::Uuid::new_v4())
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn stage_stream(&self, family: &Family, blob: &Blob) -> Result<()> {
        let started = Instant::now();
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        let mut source = self.bundle.root.file(&blob.path)?;
        if part_present(&mut tx, blob, None).await? {
            bundle::verify_file(&mut source, blob)?;
            tx.commit().await?;
            let bytes = blob.bytes()? as u64;
            observe(|stats| {
                stats.stage_recheck += started.elapsed();
                stats.staged_read_bytes += bytes;
            });
            return Ok(());
        }
        if mode != "importing" {
            return Err(Error::Fenced);
        }
        self.reserve(&mut tx, stream_charge(blob)?).await?;
        tx.commit().await?;
        self.copy_stream(family, blob, source, started).await
    }

    async fn copy_stream(
        &self,
        family: &Family,
        blob: &Blob,
        source: File,
        started: Instant,
    ) -> Result<()> {
        let mut tx = self.begin_importing().await?;
        save_part(&mut tx, blob, None).await?;
        let mut copy = tx.copy_in_raw(
            "COPY checklist.move_import_rows (part,ordinal,identity,source_order,line) FROM STDIN BINARY",
        ).await?;
        if let Err(error) = send_stream(&mut copy, source, family, blob, &self.bundle).await {
            copy.abort("move stream failed verification").await?;
            return Err(error);
        }
        let count = copy.finish().await?;
        if count != blob.record_count as u64 {
            return Err(Error::Conflict("COPY row count"));
        }
        tx.commit().await?;
        observe(|stats| {
            stats.initial_copy += started.elapsed();
            stats.copy_rows += count;
        });
        Ok(())
    }

    pub(super) async fn stage_object(&self, blob: &Blob) -> Result<()> {
        let key = bundle::blob_key(
            self.destination.incarnation,
            self.bundle.manifest,
            blob.digest()?,
        );
        self.ensure_object(blob, &key, ObjectPhase::Staging).await?;
        let started = Instant::now();
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        if !part_present(&mut tx, blob, Some(&key)).await? {
            if mode != "importing" {
                return Err(Error::Fenced);
            }
            save_part(&mut tx, blob, Some(&key)).await?;
        }
        tx.commit().await?;
        observe(|stats| stats.stage_recheck += started.elapsed());
        Ok(())
    }

    pub(super) async fn require_parts(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.move_import_parts")
            .fetch_one(&mut **tx)
            .await?;
        if usize::try_from(count).ok() != Some(self.bundle.files.len()) {
            return Err(Error::Unproved("complete family and object journal"));
        }
        let obsolete_order: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM checklist.move_import_rows
               WHERE part LIKE 'records/commands--%' AND source_order IS NOT NULL)",
        )
        .fetch_one(&mut **tx)
        .await?;
        if obsolete_order {
            return Err(Error::Conflict(
                "command ordinal occupies record order; discard the disposable target",
            ));
        }
        for blob in self.bundle.files.values() {
            let key = if blob.path.starts_with("managed/") {
                Some(bundle::blob_key(
                    self.destination.incarnation,
                    self.bundle.manifest,
                    blob.digest()?,
                ))
            } else {
                None
            };
            if !part_present(tx, blob, key.as_deref()).await? {
                return Err(Error::Unproved("complete family and object journal"));
            }
        }
        Ok(())
    }
}

async fn part_present(
    tx: &mut Transaction<'_, Postgres>,
    blob: &Blob,
    key: Option<&str>,
) -> Result<bool> {
    let found: Option<bool> = sqlx::query_scalar(
        "SELECT digest=$2 AND bytes=$3 AND row_count=$4 AND object_key IS NOT DISTINCT FROM $5
         FROM checklist.move_import_parts WHERE path=$1",
    )
    .bind(&blob.path)
    .bind(&blob.digest()?[..])
    .bind(blob.bytes()?)
    .bind(blob.record_count)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?;
    match found {
        None => Ok(false),
        Some(true) => Ok(true),
        Some(false) => Err(Error::Conflict("family or object journal entry")),
    }
}

async fn save_part(
    tx: &mut Transaction<'_, Postgres>,
    blob: &Blob,
    key: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO checklist.move_import_parts (path,digest,bytes,row_count,object_key)
                 VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(&blob.path)
    .bind(&blob.digest()?[..])
    .bind(blob.bytes()?)
    .bind(blob.record_count)
    .bind(key)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn send_stream(
    copy: &mut PgCopyIn<&mut sqlx::PgConnection>,
    source: File,
    family: &Family,
    blob: &Blob,
    capture: &bundle::Bundle,
) -> Result<()> {
    const FRAME: usize = 256 * 1024;
    let mut output = b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0".to_vec();
    let mut input = BufReader::with_capacity(FRAME, source);
    let mut bytes = 0i64;
    let mut ordinal = 0i64;
    let mut hash = Context::new(&SHA256);
    let mut counts = BTreeMap::<String, i64>::new();
    let mut previous = None;
    let mut last_event = 0;
    let mut raw = Vec::new();
    let expected_bytes = blob.bytes()?;
    while bundle::next(&mut input, &mut raw)? {
        ordinal += 1;
        bytes += raw.len() as i64;
        if ordinal > blob.record_count || bytes > expected_bytes {
            return Err(Error::Conflict("family size or record count"));
        }
        hash.update(&raw);
        let row = Line::read(family, &raw)?;
        let order = stream_order(&row, family, previous.as_ref())?;
        if let bundle::Order::Event(number) = order {
            last_event = number;
        }
        previous = Some(order);
        if family.table == "sqlite_sequence"
            && (ordinal != 1
                || bundle::decimal(bundle::text_key(&row.body["seq"])?)? != capture.high_water)
        {
            return Err(Error::Conflict("event allocation high-water"));
        }
        let source_order = row.storage_order(family)?;
        let identity = row.identity(family)?;
        *counts.entry(row.disposition).or_default() += 1;
        write_row(
            &mut output,
            &blob.path,
            ordinal,
            &identity,
            source_order,
            &raw,
        );
        if output.len() >= FRAME {
            send_frame(copy, &output).await?;
            output.clear();
        }
    }
    if bytes != expected_bytes
        || ordinal != blob.record_count
        || family.counts != counts
        || super::finish(hash) != blob.digest()?
        || (family.table == "events" && last_event != capture.event_head)
    {
        return Err(Error::Conflict("family digest, count or event head"));
    }
    output.extend_from_slice(&(-1i16).to_be_bytes());
    send_frame(copy, &output).await?;
    Ok(())
}

async fn send_frame(copy: &mut PgCopyIn<&mut sqlx::PgConnection>, frame: &[u8]) -> Result<()> {
    copy.send(frame).await?;
    observe(|stats| {
        stats.copy_bytes += frame.len() as u64;
        stats.database_part(frame.len());
    });
    Ok(())
}

fn stream_order(
    row: &Line,
    family: &Family,
    previous: Option<&bundle::Order>,
) -> Result<bundle::Order> {
    let order = row.order(family)?;
    if previous.is_some_and(|last: &bundle::Order| !last.precedes(&order)) {
        return Err(Error::Invalid("family key order"));
    }
    Ok(order)
}

fn write_row(
    output: &mut Vec<u8>,
    path: &str,
    ordinal: i64,
    identity: &[u8],
    source_order: Option<i64>,
    raw: &[u8],
) {
    output.extend_from_slice(&5i16.to_be_bytes());
    field(output, path.as_bytes());
    field(output, &ordinal.to_be_bytes());
    field(output, identity);
    if let Some(value) = source_order {
        field(output, &value.to_be_bytes());
    } else {
        output.extend_from_slice(&(-1i32).to_be_bytes());
    }
    field(output, raw);
}

fn field(output: &mut Vec<u8>, data: &[u8]) {
    output.extend_from_slice(&(data.len() as i32).to_be_bytes());
    output.extend_from_slice(data);
}
