use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Map, Value, json, value::RawValue};
use std::collections::{BTreeMap, BTreeSet};

mod html;
mod number;

const MESSAGE_BYTES: usize = 262_144;

pub struct Envelope<'a> {
    pub digest: Digest,
    pub media: Vec<Media<'a>>,
}

pub struct Media<'a> {
    pub block: &'a str,
    pub attachment: &'a str,
    pub digest: Digest,
}

struct Fields<'a> {
    path: String,
    map: &'a Map<String, Value>,
}

impl<'a> Fields<'a> {
    fn new(value: &'a Value, path: impl Into<String>) -> Result<Self, Fault> {
        let path = path.into();
        let map = value
            .as_object()
            .ok_or_else(|| invalid(&path, "must be an object"))?;
        Ok(Self { path, map })
    }

    fn error(&self, field: &str, reason: &str) -> Fault {
        invalid(&format!("{}.{field}", self.path), reason)
    }

    fn closed(&self, allowed: &[&str]) -> Result<(), Fault> {
        for field in self.map.keys() {
            if !allowed.contains(&field.as_str()) {
                return Err(self.error(field, "is not a v1 field"));
            }
        }
        Ok(())
    }

    fn get(&self, field: &str) -> &'a Value {
        self.map.get(field).unwrap_or(&Value::Null)
    }

    fn text(&self, field: &str, limit: usize) -> Result<&'a str, Fault> {
        self.get(field)
            .as_str()
            .filter(|text| text.len() <= limit)
            .ok_or_else(|| self.error(field, &format!("must be text of at most {limit} bytes")))
    }

    fn optional_text(&self, field: &str, limit: usize) -> Result<(), Fault> {
        if self.map.contains_key(field) {
            self.text(field, limit)?;
        }
        Ok(())
    }

    fn list(&self, field: &str) -> Result<&'a [Value], Fault> {
        self.get(field)
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| self.error(field, "must be an array"))
    }

    fn choice(&self, field: &str, choices: &[&str]) -> Result<&'a str, Fault> {
        self.get(field)
            .as_str()
            .filter(|value| choices.contains(value))
            .ok_or_else(|| self.error(field, "unsupported value"))
    }

    fn finite(&self, field: &str) -> Result<(), Fault> {
        self.get(field)
            .as_f64()
            .filter(|value| value.is_finite())
            .map(|_| ())
            .ok_or_else(|| self.error(field, "must be a finite number"))
    }
}

pub fn validate<'a>(source: &'a Value, canonical: &str, body: &str) -> Result<Envelope<'a>, Fault> {
    let envelope = Fields::new(source, "content")?;
    if envelope.map.is_empty() {
        return Err(invalid("content", "must be a non-empty object"));
    }
    envelope.closed(&["schema_version", "blocks"])?;
    if envelope.get("schema_version").as_f64() != Some(1.0) {
        return Err(Fault::Rule(
            "CONTENT_VERSION_UNSUPPORTED",
            json!({"path":"content.schema_version"}),
        ));
    }
    let blocks = envelope.list("blocks")?;
    if !(1..=32).contains(&blocks.len()) {
        return Err(envelope.error("blocks", "must contain 1–32 blocks"));
    }

    let mut ids = BTreeSet::new();
    let mut fallbacks = Vec::with_capacity(blocks.len());
    let mut media = Vec::new();
    let (mut rows, mut points, mut html_nodes, mut css_rules) = (0, 0, 0, 0);
    for (index, value) in blocks.iter().enumerate() {
        let block = Fields::new(value, format!("content.blocks[{index}]"))?;
        let id = block_id(&block, &mut ids)?;
        fallbacks.push(block.text("fallback", 65_536)?);
        match block.choice("type", &["markdown", "table", "chart", "html", "media"])? {
            "markdown" => block.closed(&["block_id", "type", "fallback"])?,
            "table" => table(&block, &mut rows)?,
            "chart" => chart(&block, &mut points)?,
            "html" => {
                html_block(&block, &mut html_nodes, &mut css_rules)?;
            }
            "media" => media.push(media_ref(&block, id)?),
            _ => unreachable!("closed block type"),
        }
    }
    if fallbacks.join("\n\n") != body {
        return Err(Fault::Rule(
            "CONTENT_FALLBACK_MISMATCH",
            json!({"path":"content.blocks"}),
        ));
    }
    if body.len() + canonical.len() > MESSAGE_BYTES {
        return Err(invalid(
            "content",
            "the text and content exceed 262,144 bytes",
        ));
    }
    let text = serde_json::to_string(body).expect("serializing a string is infallible");
    let pair = format!(r#"{{"content":{canonical},"text":{text}}}"#);
    Ok(Envelope {
        digest: Digest::hash(pair.as_bytes()),
        media,
    })
}

fn table(block: &Fields<'_>, total: &mut usize) -> Result<(), Fault> {
    block.closed(&["block_id", "type", "fallback", "columns", "rows", "caption"])?;
    let columns = block.list("columns")?;
    if !(1..=20).contains(&columns.len()) {
        return Err(block.error("columns", "must contain 1–20 columns"));
    }
    let mut ids = BTreeSet::new();
    for (index, item) in columns.iter().enumerate() {
        let column = Fields::new(item, format!("{}.columns[{index}]", block.path))?;
        column.closed(&["id", "label"])?;
        let id = column.text("id", 200)?;
        if id.is_empty() || !ids.insert(id) {
            return Err(column.error("id", "must be a distinct non-empty string"));
        }
        column.text("label", 2_000)?;
    }
    let rows = block.list("rows")?;
    *total += rows.len();
    if *total > 200 {
        return Err(block.error("rows", "the message exceeds 200 table rows"));
    }
    for (index, row) in rows.iter().enumerate() {
        let path = format!("rows[{index}]");
        let cells = row
            .as_array()
            .filter(|cells| cells.len() == columns.len())
            .ok_or_else(|| block.error(&path, "must have exactly one cell per column"))?;
        for (index, cell) in cells.iter().enumerate() {
            if cell.as_str().is_none_or(|text| text.len() > 2_000) {
                return Err(block.error(
                    &format!("{path}[{index}]"),
                    "must be text of at most 2,000 bytes",
                ));
            }
        }
    }
    block.optional_text("caption", 4_000)
}

fn chart(block: &Fields<'_>, total: &mut usize) -> Result<(), Fault> {
    block.closed(&[
        "block_id",
        "type",
        "fallback",
        "chart_kind",
        "x_label",
        "y_label",
        "series",
        "x_unit",
        "y_unit",
        "caption",
    ])?;
    let kind = block.choice("chart_kind", &["bar", "line", "scatter"])?;
    let series = block.list("series")?;
    if !(1..=20).contains(&series.len()) {
        return Err(block.error("series", "must contain 1–20 series"));
    }
    for (index, item) in series.iter().enumerate() {
        let series = Fields::new(item, format!("{}.series[{index}]", block.path))?;
        series.closed(&["label", "points"])?;
        let points = series.list("points")?;
        *total += points.len();
        if *total > 1_000 {
            return Err(series.error("points", "the message exceeds 1,000 chart points"));
        }
        for (index, item) in points.iter().enumerate() {
            let point = Fields::new(item, format!("{}.points[{index}]", series.path))?;
            point.closed(&["x", "y"])?;
            point.finite("y")?;
            if kind == "bar" {
                point.text("x", 2_000)?;
            } else {
                point.finite("x")?;
            }
        }
        series.text("label", 2_000)?;
    }
    block.text("x_label", 2_000)?;
    block.text("y_label", 2_000)?;
    block.optional_text("x_unit", 200)?;
    block.optional_text("y_unit", 200)?;
    block.optional_text("caption", 4_000)
}

fn media_ref<'a>(block: &Fields<'a>, id: &'a str) -> Result<Media<'a>, Fault> {
    block.closed(&[
        "block_id",
        "type",
        "fallback",
        "attachment_ref",
        "media_kind",
        "caption",
    ])?;
    let reference = Fields::new(
        block.get("attachment_ref"),
        format!("{}.attachment_ref", block.path),
    )?;
    reference.closed(&["attachment_id", "sha256", "representation"])?;
    let attachment = reference.text("attachment_id", 200)?;
    let digest = serde_json::from_value(reference.get("sha256").clone()).ok();
    let digest = digest.filter(|_| !attachment.is_empty()).ok_or_else(|| {
        block.error(
            "attachment_ref",
            "needs an attachment ID and a lowercase SHA-256",
        )
    })?;
    reference.choice("representation", &["original", "preview"])?;
    block.choice(
        "media_kind",
        &["image", "video", "audio", "pdf", "text", "file"],
    )?;
    block.optional_text("caption", 4_000)?;
    Ok(Media {
        block: id,
        attachment,
        digest,
    })
}

fn invalid(path: &str, reason: &str) -> Fault {
    Fault::Rule("INVALID_CONTENT", json!({"path":path,"reason":reason}))
}

/// Canonicalize the companion without losing the original numeric tokens.
/// The command decoder checks unique keys before calling this function.
pub fn canonical_content(value: &RawValue) -> Result<String, Error> {
    let mut result = String::new();
    canonical(value, &mut result).ok_or(Error::InvalidInput)?;
    Ok(result)
}

fn canonical(value: &RawValue, out: &mut String) -> Option<()> {
    let raw = value.get();
    // All accepted v1 object fields have fixed ASCII names.
    match raw.as_bytes().first()? {
        b'{' => {
            let map: BTreeMap<String, &RawValue> = serde_json::from_str(raw).ok()?;
            out.push('{');
            for (index, (key, value)) in map.into_iter().enumerate() {
                if index != 0 {
                    out.push(',');
                }
                out.push_str(
                    &serde_json::to_string(&key).expect("serializing a string is infallible"),
                );
                out.push(':');
                canonical(value, out)?;
            }
            out.push('}');
        }
        b'[' => {
            let values: Vec<&RawValue> = serde_json::from_str(raw).ok()?;
            out.push('[');
            for (index, value) in values.into_iter().enumerate() {
                if index != 0 {
                    out.push(',');
                }
                canonical(value, out)?;
            }
            out.push(']');
        }
        b'-' | b'0'..=b'9' => out.push_str(&number::canonical(raw)?),
        b'"' => {
            let string: String = serde_json::from_str(raw).ok()?;
            out.push_str(
                &serde_json::to_string(&string).expect("serializing a string is infallible"),
            );
        }
        _ => out.push_str(raw),
    }
    Some(())
}

fn html_block(
    block: &Fields<'_>,
    html_nodes: &mut usize,
    css_rules: &mut usize,
) -> Result<(), Fault> {
    block.closed(&["block_id", "type", "fallback", "html", "css"])?;
    let markup = block.text("html", 65_536)?;
    let css = block.text("css", 16_384)?;
    *html_nodes += html::markup(markup).map_err(|reason| block.error("html", reason))?;
    *css_rules += html::css(css).map_err(|reason| block.error("css", reason))?;
    if *html_nodes > 2_000 {
        return Err(block.error("html", "the message exceeds 2,000 parsed HTML nodes"));
    }
    if *css_rules > 128 {
        return Err(block.error("css", "the message exceeds 128 CSS rules"));
    }
    Ok(())
}

fn block_id<'a>(block: &Fields<'a>, ids: &mut BTreeSet<&'a str>) -> Result<&'a str, Fault> {
    let id = block.text("block_id", 64)?;
    if !id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(block.error("block_id", "must be an ASCII identifier"));
    }
    if !ids.insert(id) {
        return Err(block.error("block_id", "duplicates another block"));
    }
    Ok(id)
}
