use super::{
    Result, canonical,
    capture::Capture,
    hex,
    paths::{Directory, c_name},
    refusal, sha256,
    sqlite::Database,
    streams::ExportRows,
};
use checklist_move_json::{
    limits,
    manifest::{FILES_PATH, MANAGED_PATH},
};
use ring::digest::{Context, SHA256};
use serde::Serialize;
use serde_json::json;
use std::{
    fs::File,
    io::{BufWriter, Seek, Write},
};

pub(super) fn write(
    file: &File,
    index: Database<'_>,
    capture: &Capture,
    rows: &ExportRows,
    build: &str,
    output: &Directory,
) -> Result<()> {
    let inventory = output.subdir(c"inventory")?;
    index.execute(c"BEGIN")?;
    let files = write_files(&inventory, &index, rows)?;
    let managed = write_managed(&inventory, &index)?;
    inventory.sync()?;
    drop(index);

    let mut manifest = json!({
        "families": rows.families, "files": files, "managed_inventory": managed,
        "source_fence_id": capture.fence_id(), "source_incarnation": capture.incarnation(),
        "source_fingerprint": sha256(&canonical(&capture.scope())?),
    });
    let snapshot = sha256(&canonical(&manifest)?);
    manifest["captured_at"] = json!(capture.capture_time());
    manifest["event_head"] = json!(rows.event_head);
    manifest["exporter_build"] = json!(build);
    manifest["format"] = json!("checklist-move");
    manifest["schema_version"] = json!(capture.schema());
    manifest["source_snapshot_id"] = json!(snapshot);
    manifest["sqlite_event_high_water"] = json!(rows.high_water);
    manifest["version"] = json!(2);
    let bytes = canonical(&manifest)?;
    if bytes.len() >= limits::get("manifest_bytes") {
        return Err(refusal("sealed manifest exceeds its byte limit"));
    }
    file.set_len(0)?;
    let mut out = file;
    out.rewind()?;
    out.write_all(&bytes)?;
    out.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

fn write_files(
    inventory: &Directory,
    index: &Database<'_>,
    rows: &ExportRows,
) -> Result<Descriptor> {
    let mut out = Stream::new(inventory, FILES_PATH)?;
    let mut files = index.query(
        "SELECT item.digest,item.size FROM objects item
        INDEXED BY objects_digest WHERE item.path=(SELECT first.path FROM objects first
            WHERE first.digest=item.digest ORDER BY first.path LIMIT 1) ORDER BY item.digest",
    )?;
    while let Some(row) = files.next()? {
        let digest = row.text(0)?;
        out.row(&canonical(&json!({
            "path": format!("managed/{digest}"), "bytes": row.text(1)?,
            "sha256": digest, "record_count": 0,
        }))?)?;
    }
    for file in rows.files.values() {
        out.row(&canonical(file)?)?;
    }
    out.finish()
}

fn write_managed(inventory: &Directory, index: &Database<'_>) -> Result<Descriptor> {
    let mut out = Stream::new(inventory, MANAGED_PATH)?;
    let mut rows = index.query("SELECT body FROM inventory ORDER BY identity")?;
    while let Some(row) = rows.next()? {
        out.row(row.text(0)?.as_bytes())?;
    }
    out.finish()
}

#[derive(Serialize)]
struct Descriptor {
    path: &'static str,
    bytes: String,
    sha256: String,
    record_count: u64,
}

struct Stream {
    out: BufWriter<File>,
    path: &'static str,
    hash: Context,
    bytes: usize,
    rows: u64,
}

impl Stream {
    fn new(directory: &Directory, path: &'static str) -> Result<Self> {
        let name = path
            .strip_prefix("inventory/")
            .expect("fixed inventory path");
        Ok(Self {
            out: BufWriter::new(directory.create(&c_name(name)?)?),
            path,
            hash: Context::new(&SHA256),
            bytes: 0,
            rows: 0,
        })
    }

    fn row(&mut self, row: &[u8]) -> Result<()> {
        if row.len() >= limits::get("sealed_line_bytes") {
            return Err(refusal("inventory row exceeds its byte limit"));
        }
        self.out.write_all(row)?;
        self.out.write_all(b"\n")?;
        self.hash.update(row);
        self.hash.update(b"\n");
        self.bytes += row.len() + 1;
        self.rows += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<Descriptor> {
        self.out.flush()?;
        self.out.get_ref().sync_all()?;
        Ok(Descriptor {
            path: self.path,
            bytes: self.bytes.to_string(),
            sha256: hex(self.hash.finish().as_ref()),
            record_count: self.rows,
        })
    }
}
