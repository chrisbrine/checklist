use super::{
    Result, canonical, capture::Capture, hex, sha256, sqlite::Database, streams::ExportRows,
};
use ring::digest::{Context, SHA256};
use serde::Serialize;
use std::{
    fs::File,
    io::{self, BufWriter, Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
};

pub(super) fn write(
    file: &File,
    index: Database<'_>,
    capture: &Capture,
    rows: &ExportRows,
    build: &str,
) -> Result<()> {
    index.execute(c"BEGIN")?;
    let source_fingerprint = sha256(&canonical(&capture.scope())?);
    let bundle = Bundle {
        rows,
        index: &index,
    };

    let mut hash = DigestWriter(Context::new(&SHA256));
    let mut seal = ObjectWriter::new(&mut hash)?;
    bundle.families(&mut seal)?;
    bundle.files(&mut seal)?;
    bundle.managed(&mut seal)?;
    seal.field("source_fence_id", &capture.fence_id())?;
    seal.field("source_fingerprint", &source_fingerprint)?;
    seal.field("source_incarnation", &capture.incarnation())?;
    seal.finish()?;
    let snapshot_id = hex(hash.0.finish().as_ref());

    // The pending file first holds a disposable SQLite index. Append the
    // manifest while reading that index, then reuse the file for publication.
    // Both operations stay within the same pinned, private staging descriptor.
    let mut end = file;
    let offset = end.seek(SeekFrom::End(0))?;
    let mut out = BufWriter::new(end);
    let mut manifest = ObjectWriter::new(&mut out)?;
    manifest.field("captured_at", &capture.capture_time())?;
    manifest.field("event_head", &rows.event_head)?;
    manifest.field("exporter_build", &build)?;
    bundle.families(&mut manifest)?;
    bundle.files(&mut manifest)?;
    manifest.field("format", &"checklist-move")?;
    bundle.managed(&mut manifest)?;
    manifest.field("schema_version", &capture.schema())?;
    manifest.field("source_fence_id", &capture.fence_id())?;
    manifest.field("source_fingerprint", &source_fingerprint)?;
    manifest.field("source_incarnation", &capture.incarnation())?;
    manifest.field("source_snapshot_id", &snapshot_id)?;
    manifest.field("sqlite_event_high_water", &rows.high_water)?;
    manifest.field("version", &1_u32)?;
    manifest.finish()?;
    out.write_all(b"\n")?;
    out.flush()?;
    let manifest_end = out.get_mut().stream_position()?;
    drop(index);
    reuse_pending_file(file, offset, manifest_end - offset)?;
    file.sync_all()?;
    Ok(())
}

struct Bundle<'a> {
    rows: &'a ExportRows,
    index: &'a Database<'a>,
}

impl Bundle<'_> {
    fn families(&self, out: &mut ObjectWriter<impl Write>) -> Result<()> {
        out.field("families", &self.rows.families)
    }

    fn files(&self, out: &mut ObjectWriter<impl Write>) -> Result<()> {
        let mut array = out.array("files")?;
        let mut files = self.index.query(
            "SELECT item.digest,item.size FROM objects item
            INDEXED BY objects_digest WHERE item.path=(SELECT first.path FROM objects first
                WHERE first.digest=item.digest ORDER BY first.path LIMIT 1) ORDER BY item.digest",
        )?;
        while let Some(row) = files.next()? {
            let digest = row.text(0)?;
            array.item(&ManagedFile {
                path: &format!("managed/{digest}"),
                bytes: row.text(1)?,
                sha256: digest,
                record_count: 0,
            })?;
        }
        for file in self.rows.files.values() {
            array.item(file)?;
        }
        array.finish()
    }

    fn managed(&self, out: &mut ObjectWriter<impl Write>) -> Result<()> {
        let mut array = out.array("managed_inventory")?;
        let mut rows = self.index.query("SELECT body FROM inventory ORDER BY id")?;
        // Each row was encoded canonically from a typed projection.
        while let Some(row) = rows.next()? {
            array.raw_item(row.text(0)?.as_bytes())?;
        }
        array.finish()
    }
}

#[derive(Serialize)]
struct ManagedFile<'a> {
    path: &'a str,
    bytes: &'a str,
    sha256: &'a str,
    record_count: u64,
}

// All object keys below are fixed ASCII names emitted in RFC 8785 order.
// Serialize individual values normally without buffering the disk-backed arrays.
struct ObjectWriter<W> {
    out: W,
    last: Option<&'static str>,
}

impl<W: Write> ObjectWriter<W> {
    fn new(mut out: W) -> Result<Self> {
        out.write_all(b"{")?;
        Ok(Self { out, last: None })
    }

    fn key(&mut self, key: &'static str) -> Result<()> {
        if let Some(previous) = self.last.replace(key) {
            debug_assert!(previous < key);
            self.out.write_all(b",")?;
        }
        serde_jcs::to_writer(&mut self.out, &key)?;
        self.out.write_all(b":")?;
        Ok(())
    }

    fn field(&mut self, key: &'static str, value: &impl Serialize) -> Result<()> {
        self.key(key)?;
        Ok(serde_jcs::to_writer(&mut self.out, value)?)
    }

    fn array(&mut self, key: &'static str) -> Result<ArrayWriter<'_, W>> {
        self.key(key)?;
        self.out.write_all(b"[")?;
        Ok(ArrayWriter {
            out: &mut self.out,
            first: true,
        })
    }

    fn finish(mut self) -> Result<()> {
        Ok(self.out.write_all(b"}")?)
    }
}

struct ArrayWriter<'a, W> {
    out: &'a mut W,
    first: bool,
}

impl<W: Write> ArrayWriter<'_, W> {
    fn separator(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.first) {
            Ok(())
        } else {
            self.out.write_all(b",")
        }
    }

    fn item(&mut self, value: &impl Serialize) -> Result<()> {
        self.separator()?;
        Ok(serde_jcs::to_writer(&mut self.out, value)?)
    }

    fn raw_item(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.separator()?;
        self.out.write_all(bytes)
    }

    fn finish(self) -> Result<()> {
        Ok(self.out.write_all(b"]")?)
    }
}

struct DigestWriter(Context);

impl Write for DigestWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn reuse_pending_file(file: &File, offset: u64, bytes: u64) -> io::Result<()> {
    let mut buffer = vec![0; 128 * 1024];
    let mut copied = 0;
    while copied < bytes {
        let count = (bytes - copied).min(buffer.len() as u64) as usize;
        let chunk = &mut buffer[..count];
        file.read_exact_at(chunk, offset + copied)?;
        file.write_all_at(chunk, copied)?;
        copied += count as u64;
    }
    file.set_len(bytes)
}
