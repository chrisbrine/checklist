use ring::digest;
use serde_json::{Map, Value};
use std::io::{self, Write as _};

pub(super) struct HashWriter(pub(super) digest::Context);

impl io::Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn write_command_payload(
    w: &mut HashWriter,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> io::Result<()> {
    w.write_all(b"{\"args\":")?;
    write_jcs(w, args)?;
    w.write_all(b",\"method\":")?;
    serde_json::to_writer(&mut *w, method).map_err(io::Error::other)?;
    w.write_all(b",\"project_id\":")?;
    serde_json::to_writer(&mut *w, &project).map_err(io::Error::other)?;
    w.write_all(b"}")
}

fn write_jcs(w: &mut HashWriter, value: &Value) -> io::Result<()> {
    match value {
        Value::Null => w.write_all(b"null"),
        Value::Bool(b) => w.write_all(if *b { b"true" } else { b"false" }),
        Value::Number(n) => serde_jcs::to_writer(w, n).map_err(io::Error::other),
        Value::String(s) => serde_json::to_writer(w, s).map_err(io::Error::other),
        Value::Array(items) => write_array(w, items),
        Value::Object(map) => write_object(w, map),
    }
}

fn write_array(w: &mut HashWriter, items: &[Value]) -> io::Result<()> {
    w.write_all(b"[")?;
    for (i, item) in items.iter().enumerate() {
        w.write_all(if i == 0 { b"" } else { b"," })?;
        write_jcs(w, item)?;
    }
    w.write_all(b"]")
}

fn write_object(w: &mut HashWriter, map: &Map<String, Value>) -> io::Result<()> {
    w.write_all(b"{")?;
    // ASCII fast path relies on BTreeMap key order (serde_json/preserve_order off).
    if map.keys().all(|k| k.is_ascii()) {
        write_entries(w, map.iter())?;
    } else {
        let mut entries: Vec<_> = map.iter().collect();
        entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
        write_entries(w, entries.into_iter())?;
    }
    w.write_all(b"}")
}

fn write_entries<'a>(
    w: &mut HashWriter,
    entries: impl Iterator<Item = (&'a String, &'a Value)>,
) -> io::Result<()> {
    for (i, (key, val)) in entries.enumerate() {
        w.write_all(if i == 0 { b"" } else { b"," })?;
        serde_json::to_writer(&mut *w, key).map_err(io::Error::other)?;
        w.write_all(b":")?;
        write_jcs(w, val)?;
    }
    Ok(())
}
