use super::{
    Error, Importer, Result,
    bundle::{self, Blob, Family, Line},
    measurements::observe,
    objects::{ObjectBatch, ObjectPhase},
};
use checklist_move_json as wire;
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
        let pristine: bool = sqlx::query_scalar(include_str!("sql/pristine_destination.sql"))
            .fetch_one(&mut *tx)
            .await?;
        if !pristine {
            return Err(Error::Unproved("empty isolated destination"));
        }
        if self.first_pass_budget()? >= self.staging_budget {
            return Err(Error::StagingBudget);
        }
        sqlx::query(include_str!("sql/pin_move.sql"))
            .bind(self.destination.incarnation)
            .bind(self.bundle.incarnation)
            .bind(&self.bundle.snapshot[..])
            .bind(self.bundle.fence)
            .bind(&self.bundle.manifest[..])
            .bind(&self.destination.build[..])
            .bind(self.objects.exact.bucket())
            .bind(&self.fence.exact[..])
            .bind(&self.capture_manifest[..])
            .bind(&self.objects.namespace[..])
            .bind(self.staging_budget)
            .bind(self.bundle.manifest_bytes)
            .bind(uuid::Uuid::new_v4())
            .execute(&mut *tx)
            .await?;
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
        self.reserve(&mut tx, wire::budget::stream_charge(blob)?)
            .await?;
        tx.commit().await?;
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

    /// Stage every managed object, then journal its part in one transaction.
    pub(super) async fn stage_objects(&self) -> Result<()> {
        let managed = || {
            self.bundle
                .files
                .values()
                .filter(|blob| blob.path.starts_with("managed/"))
        };
        let mut batch = ObjectBatch::new(ObjectPhase::Staging);
        for blob in managed() {
            self.push_object(&mut batch, blob, self.staged_key(blob)?)
                .await?;
        }
        self.finish_objects(&mut batch).await?;
        let started = Instant::now();
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        for blob in managed() {
            let key = self.staged_key(blob)?;
            journal_part(&mut tx, blob, &key, mode == "importing").await?;
        }
        tx.commit().await?;
        observe(|stats| stats.stage_recheck += started.elapsed());
        Ok(())
    }

    fn staged_key(&self, blob: &Blob) -> Result<String> {
        Ok(bundle::blob_key(
            self.destination.incarnation,
            self.bundle.manifest,
            blob.digest()?,
        ))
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
                Some(self.staged_key(blob)?)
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

/// Journal one staged object part. Only an importing destination adds one.
async fn journal_part(
    tx: &mut Transaction<'_, Postgres>,
    blob: &Blob,
    key: &str,
    importing: bool,
) -> Result<()> {
    if part_present(tx, blob, Some(key)).await? {
        return Ok(());
    }
    if !importing {
        return Err(Error::Fenced);
    }
    save_part(tx, blob, Some(key)).await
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
    let mut output = wire::frame::COPY_HEADER.to_vec();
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
        let row = bundle::read_line(family, &raw)?;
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
        write_sealed_row(&mut output, blob, ordinal, &row, family, &raw)?;
        *counts.entry(row.disposition).or_default() += 1;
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

fn write_sealed_row(
    output: &mut Vec<u8>,
    blob: &Blob,
    ordinal: i64,
    row: &Line,
    family: &Family,
    raw: &[u8],
) -> Result<()> {
    let (identity, order) = check_sealed_row(row, family, raw)?;
    wire::frame::write_copy_row(
        output,
        &blob.path,
        ordinal,
        &identity,
        order,
        &raw[..raw.len() - 1],
    );
    Ok(())
}

pub(super) fn check_sealed_row(
    row: &Line,
    family: &Family,
    raw: &[u8],
) -> Result<(Vec<u8>, Option<i64>)> {
    wire::validate_sealed_strings(raw, &row.key, &row.body).map_err(Error::Invalid)?;
    Ok((
        bundle::identity(row, family)?,
        row.storage_order(&family.table).map_err(Error::Invalid)?,
    ))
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
    let order = row.order(&family.table).map_err(Error::Invalid)?;
    if previous.is_some_and(|last: &bundle::Order| !last.precedes(&order)) {
        return Err(Error::Invalid("family key order"));
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn sealed_stage_refuses_nul_without_rewriting_the_frame() {
        let (blob, family) = metadata_family();
        for (key, value, refused) in [
            ("k", json!("A\0B"), true),
            ("k", json!({"k\0": "body"}), true),
            ("k\0", json!("body"), true),
            ("k", json!({"k\\u0000": "A\\u0000B"}), false),
        ] {
            let (mut frame, row, sealed) = staged_fixture(key, value);
            let result = write_sealed_row(&mut frame, &blob, 1, &row, &family, &sealed);
            assert_eq!(result.is_err(), refused);
            assert_eq!(frame.is_empty(), refused);
            assert!(refused || frame.ends_with(&sealed[..sealed.len() - 1]));
        }
    }

    #[test]
    fn sealed_numeric_frame_reopens_with_identical_bytes() {
        let (blob, family) = metadata_family();
        let line = concat!(
            r#"{"body":{"value":[1796155200.1234566,1.2345678901234568,1.200E2,-0]},"disposition":"retained","#,
            r#""key":["fixture:decimals"],"revision":null,"source_epic_payload":null,"source_ordinal":null}"#,
            "\n"
        );
        let raw = line.as_bytes();
        let row = bundle::read_line(&family, raw).unwrap();
        let mut staged = Vec::new();
        write_sealed_row(&mut staged, &blob, 1, &row, &family, raw).unwrap();
        assert!(staged.ends_with(&raw[..raw.len() - 1]));
        assert!(bundle::read_line(&family, line.replace("E2,", "E2, ").as_bytes()).is_err());
    }

    fn metadata_family() -> (Blob, Family) {
        let digest = "0".repeat(64);
        let blob: Blob = serde_json::from_value(json!({
            "path":"records/metadata--fixture.ndjson","bytes":"512","record_count":1,"sha256":digest
        }))
        .unwrap();
        let family: Family = serde_json::from_value(json!({
            "table":"metadata","label":"fixture:","path":blob.path,"counts":{"retained":1},"sha256":digest
        }))
        .unwrap();
        (blob, family)
    }

    fn staged_fixture(key: &str, value: Value) -> (Vec<u8>, Line, Vec<u8>) {
        let row = Line {
            key: vec![format!("fixture:{key}").into()],
            revision: Value::Null,
            disposition: "retained".into(),
            source_ordinal: Value::Null,
            source_epic_payload: Value::Null,
            body: json!({"value":value}),
        };
        let mut sealed = wire::frame(&row).unwrap();
        sealed.push(b'\n');
        (Vec::new(), row, sealed)
    }
}
