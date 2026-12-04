use super::{
    Result, canonical,
    capture::{Capture, is_digest},
    hex,
    journals::{self, MediaGate, Metadata},
    paths::{Directory, c_name},
    projection::{self, Projection},
    public_error, refusal, scoped,
    sqlite::Database,
};
use ring::digest::{Context, SHA256};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Write},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[cfg(test)]
mod tests;

const RECORDS: &str = "
    attachment attempt batch batch_claim batch_disposition checkpoint cleanup_job cleanup_preview
    conversation delegation delivery direction_disposition finding finding_resolution group handoff
    import_receipt import_record manifest media_bulk_chunk media_bulk_operation media_candidate
    media_context_attention media_context_reconciliation media_intake media_intake_chunk media_intake_plan
    media_intake_row media_item media_item_target media_owner_decision media_review_context media_review_type
    media_review_type_revision media_rework_link media_round media_round_manifest media_suggestion message
    native_closure ordinary_mention_plan policy_proposal policy_revision profile project
    project_context_revision recipient_target relation request review review_request session source_capture
    source_execution status storage_hold storage_job tag task task_alias task_session taxonomy_revision
    triage_membership_exit triage_membership_interval
";

#[derive(Serialize)]
struct Line {
    key: Vec<Value>,
    revision: Value,
    disposition: &'static str,
    source_ordinal: Option<String>,
    source_epic_payload: Option<&'static str>,
    body: Value,
}

impl Line {
    fn new(key: Vec<Value>, disposition: &'static str, body: Value) -> Self {
        Self {
            key,
            revision: Value::Null,
            disposition,
            source_ordinal: None,
            source_epic_payload: None,
            body,
        }
    }
}

struct Stream {
    table: &'static str,
    label: String,
    file: Option<(String, BufWriter<File>)>,
    bytes: u64,
    logical: Context,
    counts: BTreeMap<&'static str, u64>,
    count: u64,
}

impl Stream {
    fn new(table: &'static str, label: &str) -> Self {
        Self {
            table,
            label: label.into(),
            file: None,
            bytes: 0,
            logical: Context::new(&SHA256),
            counts: BTreeMap::new(),
            count: 0,
        }
    }

    fn write(&mut self, directory: &Directory, line: &Line) -> Result<()> {
        if self.file.is_none() {
            let label = self.label.trim_end_matches(':');
            let file = format!("{}--{}.ndjson", self.table, label);
            self.file = Some((
                format!("records/{file}"),
                BufWriter::new(directory.create(&c_name(file)?)?),
            ));
        }
        let (_, file) = self.file.as_mut().expect("the first row opens the stream");
        let mut bytes = canonical(line)?;
        bytes.push(b'\n');
        file.write_all(&bytes)?;
        self.logical.update(&bytes);
        self.bytes += bytes.len() as u64;
        self.count += 1;
        *self.counts.entry(line.disposition).or_default() += 1;
        Ok(())
    }

    fn excluded_count(&mut self, count: u64) {
        if count != 0 {
            self.counts.insert("excluded", count);
        }
    }

    fn finish(self, report: &mut ExportRows) -> Result<()> {
        let sha256 = hex(self.logical.finish().as_ref());
        let path = if let Some((path, mut file)) = self.file {
            file.flush()?;
            file.get_ref().sync_all()?;
            report.files.insert(path.clone(), json!({
                "path":path, "bytes":self.bytes.to_string(), "sha256":sha256, "record_count":self.count,
            }));
            Some(path)
        } else {
            None
        };
        report.families.push(json!({
            "table":self.table, "label":self.label, "counts":self.counts,
            "sha256":sha256, "path":path,
        }));
        Ok(())
    }
}

pub(super) struct ExportRows {
    pub(super) files: BTreeMap<String, Value>,
    pub(super) families: Vec<Value>,
    pub(super) event_head: String,
    pub(super) high_water: String,
}

pub(super) fn export(
    capture: &Capture,
    db: &Database<'_>,
    output: &Directory,
) -> Result<ExportRows> {
    let directory = output.subdir(c"records")?;
    let mut records = record_streams(db, &directory)?;
    let mut metadata = metadata_streams(db, capture, &directory)?;
    let mut commands = command_streams(db, &directory)?;
    let (events, event_head) = events(db, &directory)?;
    let (sequence, high_water) = sequence(db, &directory)?;
    let cursor_count = cursors(db)?;
    let mut cursors = Stream::new("cursors", "excluded");
    cursors.excluded_count(cursor_count);
    let tables = BTreeMap::from([
        ("metadata", metadata.values().map(|s| s.count).sum()),
        ("records", records.values().map(|s| s.count).sum()),
        ("commands", commands.values().map(|s| s.count).sum()),
        ("events", events.count),
        ("cursors", cursor_count),
    ]);
    if let Some(counts) = capture.table_counts()
        && tables
            .iter()
            .any(|(name, count)| counts.get(*name) != Some(count))
    {
        return Err(refusal("SQLite table counts disagree with the capture"));
    }
    if let Some(counts) = capture.family_counts()
        && (records
            .iter()
            .any(|(label, stream)| counts.get(*label).copied().unwrap_or(0) != stream.count)
            || counts
                .iter()
                .any(|(label, count)| *count != 0 && !records.contains_key(label.as_str())))
    {
        return Err(refusal(
            "SQLite record family counts disagree with the capture",
        ));
    }
    let mut result = ExportRows {
        files: BTreeMap::new(),
        families: Vec::new(),
        event_head: event_head.to_string(),
        high_water: high_water.to_string(),
    };
    for stream in std::mem::take(&mut commands)
        .into_values()
        .chain([cursors, events])
        .chain(std::mem::take(&mut metadata).into_values())
        .chain(std::mem::take(&mut records).into_values())
        .chain([sequence])
    {
        stream.finish(&mut result)?;
    }
    directory.sync()?;
    Ok(result)
}

fn metadata_streams(
    db: &Database<'_>,
    capture: &Capture,
    output: &Directory,
) -> Result<BTreeMap<String, Stream>> {
    let mut rows = db.query(
        "SELECT key, CASE WHEN key='cursor_seal_key' THEN NULL ELSE value END
        FROM metadata ORDER BY key",
    )?;
    let mut streams = BTreeMap::new();
    let mut previous = None::<String>;
    while let Some(row) = rows.next()? {
        let key = row.text(0)?;
        assert_sorted(&mut previous, key)?;
        let (label, classification) = journals::metadata_family(key)?;
        let metadata = || {
            journals::metadata_value(
                if matches!(classification, Metadata::Excluded | Metadata::Presence) {
                    None
                } else {
                    Some(row.text(1)?)
                },
                classification,
            )
        };
        let mut value = check_scope(metadata(), "metadata", key)?;
        if label == journals::KEPT {
            check_scope(MediaGate::kept(db, key, &value), "metadata", key)?;
        }
        let proof = if label == "command-operation:" {
            check_scope(
                journals::operation_evidence(db, key, &value, capture.incarnation()),
                "metadata",
                key,
            )?
        } else {
            journals::OperationEvidence::default()
        };
        check_scope(projection::verify_immutable_bases(&value), "metadata", key)?;
        let changed = projection::project(&mut value, Projection::Metadata);
        let disposition = if matches!(classification, Metadata::Excluded) {
            "excluded"
        } else if changed {
            "redacted"
        } else {
            "retained"
        };
        let mut body = json!({"value":value});
        if let Some(evidence) = proof.backup_commit_proof {
            body["backup_commit_proof"] = evidence;
        }
        if let Some(anchor) = proof.command_anchor {
            body["command_anchor"] = anchor;
        }
        streams
            .entry(label.to_owned())
            .or_insert_with(|| Stream::new("metadata", label))
            .write(output, &Line::new(vec![key.into()], disposition, body))?;
    }
    Ok(streams)
}

fn record_streams<'a>(db: &Database<'_>, output: &Directory) -> Result<BTreeMap<&'a str, Stream>> {
    let mut streams: BTreeMap<_, _> = RECORDS
        .split_ascii_whitespace()
        .map(|family| (family, Stream::new("records", family)))
        .collect();
    // The verified schema has an ordinary ROWID table with the text PK index.
    // SQLite itself enforces rowid uniqueness across the whole table.
    let mut rows = db.query(
        "SELECT id, type, project_id, revision, data, rowid FROM records
        INDEXED BY sqlite_autoindex_records_1 ORDER BY id",
    )?;
    let mut previous = None::<String>;
    while let Some(row) = rows.next()? {
        let id = row.text(0)?;
        assert_sorted(&mut previous, id)?;
        let family = row.text(1)?;
        let stream = streams
            .get_mut(family)
            .ok_or_else(|| scoped(family, id, "unknown record family"))?;
        let project = check_scope(row.maybe_text(2), family, id)?;
        let revision = check_scope(row.integer(3), family, id)?;
        let raw = check_scope(row.text(4), family, id)?;
        let mut data = check_scope(
            projection::envelope(raw, id, project, family, revision),
            family,
            id,
        )?;
        let order = matches!(
            family,
            "project" | "status" | "tag" | "group" | "task" | "message" | "request" | "delivery"
        ) || (family == "storage_job" && data["cause"] == "media_round_delete");
        let ordinal = if order {
            Some(check_scope(row.integer(5), family, id)?.to_string())
        } else {
            None
        };
        if family == "storage_job" {
            check_scope(
                MediaGate::record(db, id, project.unwrap_or_default(), &data),
                family,
                id,
            )?;
        }
        if family == "media_item_target" {
            check_scope(
                projection::verify_ready_media_fields(db, &data, project),
                family,
                id,
            )?;
        }
        let changed = check_scope(projection::record(&mut data, family), family, id)?;
        let disposition = if changed { "redacted" } else { "retained" };
        let mut line = Line::new(
            vec![id.into()],
            disposition,
            json!({"project_id":project, "data":data}),
        );
        line.revision = integer(revision);
        line.source_ordinal = ordinal;
        line.source_epic_payload = Some(projection::epic_status(raw));
        stream.write(output, &line)?;
    }
    Ok(streams)
}

fn command_streams<'a>(db: &Database<'_>, output: &Directory) -> Result<BTreeMap<&'a str, Stream>> {
    let mut streams = BTreeMap::new();
    let mut rows = db.query(
        "SELECT principal, command_id, digest, result, rowid
         FROM commands ORDER BY principal, command_id",
    )?;
    let mut previous = None::<(String, String)>;
    while let Some(row) = rows.next()? {
        let principal = row.text(0)?;
        let id = row.text(1)?;
        if principal.is_empty()
            || Uuid::parse_str(id).is_err()
            || previous
                .as_ref()
                .is_some_and(|(p, i)| (p.as_str(), i.as_str()) >= (principal, id))
        {
            return Err(scoped(
                "commands",
                id,
                "invalid or unsorted command identity",
            ));
        }
        previous = Some((principal.into(), id.into()));
        let digest = check_scope(row.text(2), "commands", id)?;
        if !is_digest(digest) {
            return Err(scoped("commands", id, "invalid legacy command digest"));
        }
        let value = check_scope(projection::parse(row.text(3)?), "commands", id)?;
        let (class, projection) = check_scope(projection::command_shape(&value), "commands", id)?;
        let (value, changed) = check_scope(
            projection::command_body(value, projection, class),
            "commands",
            id,
        )?;
        let disposition = if changed && !matches!(projection, Projection::Backup) {
            "redacted"
        } else {
            class
        };
        let mut line = Line::new(
            vec![principal.into(), id.into()],
            disposition,
            json!({"legacy_digest":digest, "result":value}),
        );
        line.source_ordinal = Some(row.integer(4)?.to_string());
        streams
            .entry(disposition)
            .or_insert_with(|| Stream::new("commands", disposition))
            .write(output, &line)?;
    }
    Ok(streams)
}

fn events(db: &Database<'_>, output: &Directory) -> Result<(Stream, i64)> {
    let mut events = Stream::new("events", "events");
    let mut rows = db.query("SELECT seq, id, project_id, entity_id, actor, kind, occurred_at, data FROM events ORDER BY seq")?;
    let mut last = 0;
    while let Some(row) = rows.next()? {
        let id = row.text(1)?;
        let seq = check_scope(row.integer(0), "events", id)?;
        if seq <= last || id.is_empty() {
            return Err(scoped("events", id, "invalid or unsorted event identity"));
        }
        last = seq;
        let raw = check_scope(row.text(7), "events", id)?;
        let mut data = check_scope(projection::parse(raw), "events", id)?;
        let actor = row.text(4)?;
        let kind = row.text(5)?;
        let occurred_at = row.text(6)?;
        if actor.is_empty()
            || kind.is_empty()
            || !OffsetDateTime::parse(occurred_at, &Rfc3339).is_ok_and(|t| t.offset().is_utc())
        {
            return Err(scoped(
                "events",
                id,
                "invalid event actor, kind or UTC time",
            ));
        }
        let changed = check_scope(projection::event(kind, &mut data), "events", id)?;
        let mut line = Line::new(
            vec![integer(seq), id.into()],
            if changed { "redacted" } else { "retained" },
            json!({"project_id":row.maybe_text(2)?, "entity_id":row.maybe_text(3)?, "actor":actor,
                "kind":kind, "occurred_at":occurred_at, "data":data}),
        );
        line.source_epic_payload = Some(projection::epic_status(raw));
        events.write(output, &line)?;
    }
    Ok((events, last))
}

fn sequence(db: &Database<'_>, output: &Directory) -> Result<(Stream, i64)> {
    let mut rows = db.query("SELECT name,seq FROM sqlite_sequence ORDER BY name")?;
    let mut stream = Stream::new("sqlite_sequence", "events");
    let mut high_water = 0;
    if let Some(row) = rows.next()? {
        if row.text(0)? != "events" {
            return Err(refusal("unknown SQLite allocator family"));
        }
        high_water = row.integer(1)?;
        if high_water < 0 || rows.next()?.is_some() {
            return Err(refusal("invalid SQLite event allocation high-water"));
        }
        stream.write(
            output,
            &Line::new(
                vec!["events".into()],
                "retained",
                json!({"seq":high_water.to_string()}),
            ),
        )?;
    }
    Ok((stream, high_water))
}

fn cursors(db: &Database<'_>) -> Result<u64> {
    // Never read a legacy cursor token, even to generate an excluded row.
    let mut rows = db.query("SELECT count(*) FROM cursors")?;
    let row = rows
        .next()?
        .ok_or_else(|| refusal("missing cursor table count"))?;
    Ok(u64::try_from(row.integer(0)?)?)
}

fn check_scope<T>(result: Result<T>, family: &str, id: &str) -> Result<T> {
    result.map_err(|error| scoped(family, id, &public_error(error.as_ref())))
}

fn assert_sorted(previous: &mut Option<String>, key: &str) -> Result<()> {
    if key.is_empty() || previous.as_deref().is_some_and(|old| old >= key) {
        return Err(refusal("invalid or unsorted byte-exact SQLite key"));
    }
    *previous = Some(key.into());
    Ok(())
}

fn integer(value: i64) -> Value {
    if value.unsigned_abs() > 9_007_199_254_740_991 {
        value.to_string().into()
    } else {
        value.into()
    }
}
