use super::wire::{entity, text};
use checklist_domain::media_authoring::{MAX_INLINE_TEXT_BYTES, sha256};
use checklist_domain::media_intake::{INVALID, MAX_ROWS, MAX_TEXT_BYTES, MAX_TSV_BYTES, Rule};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Input {
    SelectedFiles,
    Tsv,
    ExplicitMetadata,
}

impl Input {
    pub(super) fn of(args: &Value) -> Result<Self, Rule> {
        match (args.get("sources"), args.get("tsv"), args.get("text")) {
            (Some(sources), None, None)
                if sources
                    .as_array()
                    .is_some_and(|rows| (1..=MAX_ROWS).contains(&rows.len())) =>
            {
                Ok(Self::SelectedFiles)
            }
            (None, Some(tsv), None) => text(tsv, MAX_TSV_BYTES).map(|_| Self::Tsv),
            (None, None, Some(lines)) => lines
                .as_str()
                .filter(|s| (1..=MAX_TEXT_BYTES).contains(&s.len()))
                .map(|_| Self::ExplicitMetadata)
                .ok_or(INVALID),
            _ => Err(INVALID),
        }
    }

    pub(super) fn default_mapping(self) -> Value {
        json!({"input":match self {
            Self::SelectedFiles => "selected_files",
            Self::Tsv => "tsv",
            Self::ExplicitMetadata => "explicit_metadata",
        }})
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mapping {
    pub input: Input,
    #[serde(default)]
    assignments: Vec<Assignment>,
    candidate_grouping: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assignment {
    field_id: String,
    source: Source,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    Column {
        column_id: String,
    },
    Stem,
    #[serde(rename = "source_index")]
    Index,
    StemToken {
        delimiter: String,
        index: usize,
    },
}

impl Mapping {
    pub(super) fn parse(raw: &Value, input: Input, schema: &Value) -> Result<Self, Rule> {
        let plan: Self = serde_json::from_value(raw.clone()).map_err(|_| INVALID)?;
        if plan.input != input
            || plan.assignments.len() > 20
            || plan
                .candidate_grouping
                .as_deref()
                .is_some_and(|s| s != "explicit_preview_only")
        {
            return Err(INVALID);
        }
        let fields = fields(schema, "fields");
        let mut unique = BTreeSet::new();
        for assignment in &plan.assignments {
            if !unique.insert(&assignment.field_id)
                || !fields.iter().any(|f| f["id"] == assignment.field_id)
            {
                return Err(INVALID);
            }
            match &assignment.source {
                Source::Column { column_id } if !valid_key(column_id) => return Err(INVALID),
                Source::Stem | Source::StemToken { .. } if input != Input::SelectedFiles => {
                    return Err(INVALID);
                }
                Source::StemToken { delimiter, index }
                    if !valid_key(delimiter) || delimiter.len() > 32 || *index > 63 =>
                {
                    return Err(INVALID);
                }
                _ => {}
            }
        }
        Ok(plan)
    }

    fn map(&self, row: &Value, schema: &Value) -> (Map<String, Value>, Vec<Value>) {
        let fields = fields(schema, "fields");
        let mut metadata = Map::new();
        let mut errors = Vec::new();
        for a in &self.assignments {
            let Some(field) = fields.iter().find(|field| field["id"] == a.field_id) else {
                continue;
            };
            let kind = field["kind"].as_str().unwrap_or_default();
            let raw = match &a.source {
                Source::Column { column_id } => row["columns"][column_id].clone(),
                Source::Stem => row["stem"].clone(),
                Source::Index if matches!(kind, "short_text" | "long_text") => {
                    json!(row["source_index"].to_string())
                }
                Source::Index => row["source_index"].clone(),
                Source::StemToken { delimiter, index } => {
                    json!(
                        row["stem"]
                            .as_str()
                            .and_then(|stem| stem.split(delimiter).nth(*index))
                    )
                }
            };
            if raw.is_null() || raw.as_str() == Some("") {
                errors.push(json!({"field_id":a.field_id,"reason":"missingValue"}));
            } else if let Some(value) = metadata_value(raw, field, schema) {
                metadata.insert(a.field_id.clone(), value);
            } else {
                errors.push(json!({"field_id":a.field_id,"reason":"invalidValue"}));
            }
        }
        for field in fields {
            if let Some(id) = field["id"].as_str()
                && field["required"] == true
                && !metadata.contains_key(id)
                && !errors.iter().any(|error| error["field_id"] == id)
            {
                errors.push(json!({"field_id":id,"reason":"missingValue"}));
            }
        }
        (metadata, errors)
    }
}

fn metadata_value(mut raw: Value, field: &Value, schema: &Value) -> Option<Value> {
    let valid = match field["kind"].as_str()? {
        kind @ ("short_text" | "long_text") => {
            raw.as_str()?.len() <= if kind == "short_text" { 1024 } else { 65_536 }
                && (field["required"] != true || !raw.as_str()?.trim().is_empty())
        }
        "number" => {
            if let Some(value) = raw.as_str() {
                raw = json!(value.parse::<f64>().ok()?);
            }
            let n = raw.as_f64()?;
            if schema["layout"]["frame_rate_field_id"] == field["id"] {
                (1.0..=240.0).contains(&n)
            } else {
                n.abs() <= 1_000_000_000_000.0
            }
        }
        "boolean" => {
            if let Some(value) = raw.as_str() {
                raw = match value {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    _ => return None,
                };
            }
            raw.is_boolean()
        }
        "choice" => field["choices"].as_array()?.contains(&raw),
        _ => false,
    };
    valid.then_some(raw)
}

fn fields<'a>(schema: &'a Value, key: &str) -> &'a [Value] {
    schema[key]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn valid_key(s: &str) -> bool {
    s.len() <= 256 && !s.trim().is_empty() && !s.chars().any(char::is_control)
}

pub(super) fn literal_rows(args: &Value, input: Input) -> Result<Vec<Value>, Rule> {
    let rows = match input {
        Input::ExplicitMetadata => explicit_rows(args)?,
        Input::Tsv => tsv_rows(args)?,
        Input::SelectedFiles => return Err(INVALID),
    };
    if !(1..=MAX_ROWS).contains(&rows.len()) {
        return Err(INVALID);
    }
    Ok(rows)
}

fn cells(line: &str) -> impl Iterator<Item = &str> {
    line.strip_suffix('\r').unwrap_or(line).split('\t')
}

fn literal_row(
    index: usize,
    label: &str,
    content: &str,
    columns: Map<String, Value>,
) -> Result<Value, Rule> {
    if !(1..=MAX_INLINE_TEXT_BYTES).contains(&content.len()) {
        return Err(INVALID);
    }
    let stem: String = content.chars().take(200).collect();
    Ok(
        json!({"source_index":index,"name":format!("{label} {}",index+1),
        "stem":columns.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&stem),
        "text":content,"size":content.len(),"sha256":sha256(content.as_bytes()),"media_kind":"text",
        "status":"valid","columns":columns}),
    )
}

/// Selected names use a numeric sort and original position breaks exact ties.
/// Duplicate bytes keep their own row identities and need an explicit resolution.
pub(super) fn order_sources(rows: &mut [Value], input: Input) {
    if input == Input::SelectedFiles {
        rows.sort_by(|a, b| {
            let left = a["name"].as_str().unwrap_or_default();
            let right = b["name"].as_str().unwrap_or_default();
            natural(left, right)
                .then_with(|| left.cmp(right))
                .then_with(|| a["source_index"].as_u64().cmp(&b["source_index"].as_u64()))
        });
    }
    let mut seen = BTreeMap::new();
    for row in rows {
        if let Some(digest) = row["sha256"].as_str() {
            match seen.entry(digest.to_owned()) {
                std::collections::btree_map::Entry::Occupied(first) => {
                    row["status"] = json!("duplicate");
                    row["duplicate_source_index"] = json!(first.get());
                }
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(row["source_index"].clone());
                }
            }
        }
    }
}

fn natural(mut a: &str, mut b: &str) -> Ordering {
    while let (Some(x), Some(y)) = (a.as_bytes().first(), b.as_bytes().first()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let i = a.bytes().take_while(u8::is_ascii_digit).count();
            let j = b.bytes().take_while(u8::is_ascii_digit).count();
            let left = a[..i].trim_start_matches('0');
            let right = b[..j].trim_start_matches('0');
            let order = left.len().cmp(&right.len()).then_with(|| left.cmp(right));
            if order != Ordering::Equal {
                return order;
            }
            a = &a[i..];
            b = &b[j..];
        } else {
            let left = a.chars().next().expect("nonempty UTF-8");
            let right = b.chars().next().expect("nonempty UTF-8");
            if left != right {
                return left.cmp(&right);
            }
            a = &a[left.len_utf8()..];
            b = &b[right.len_utf8()..];
        }
    }
    a.len().cmp(&b.len())
}

pub(super) fn resolve_rows(
    rows: &mut [Value],
    plan: &Mapping,
    schema: &Value,
    resolutions: &[Value],
) -> Result<(), Rule> {
    let editable: BTreeSet<_> = rows
        .iter()
        .filter(|r| r["capture_state"] != "committed")
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let mut by_id = BTreeMap::new();
    for resolution in resolutions {
        let fields = resolution.as_object().ok_or(INVALID)?;
        let id = entity(&resolution["row_id"])?;
        if !editable.contains(id)
            || by_id.insert(id, resolution).is_some()
            || fields.keys().any(|key| {
                !["row_id", "disposition", "slot_id", "group_id", "title"].contains(&key.as_str())
            })
            || !matches!(resolution["disposition"].as_str(), Some("include" | "skip"))
        {
            return Err(INVALID);
        }
        validate_resolution_text(resolution)?;
    }
    for row in rows
        .iter_mut()
        .filter(|r| r["capture_state"] != "committed")
    {
        resolve_row(row, plan, schema, &by_id)?;
    }

    Ok(())
}

fn explicit_rows(args: &Value) -> Result<Vec<Value>, Rule> {
    let mut rows = Vec::new();
    for (index, line) in args["text"]
        .as_str()
        .ok_or(INVALID)?
        .split('\n')
        .enumerate()
    {
        if !line.trim().is_empty() {
            if rows.len() == MAX_ROWS {
                return Err(INVALID);
            }
            rows.push(literal_row(index, "Pasted line", line, Map::new())?);
        }
    }
    Ok(rows)
}
fn tsv_rows(args: &Value) -> Result<Vec<Value>, Rule> {
    let mut rows = Vec::new();
    let tsv = args["tsv"].as_str().ok_or(INVALID)?;
    let mut lines = tsv.strip_suffix('\n').unwrap_or(tsv).split('\n');
    let header: Vec<_> = cells(lines.next().ok_or(INVALID)?).collect();
    if header.len() > 64
        || header.iter().any(|s| !valid_key(s))
        || header.iter().collect::<BTreeSet<_>>().len() != header.len()
        || !header.contains(&"text")
    {
        return Err(INVALID);
    }
    for (index, line) in lines.enumerate() {
        if index == MAX_ROWS {
            return Err(INVALID);
        }
        let columns = tsv_columns(&header, line)?;
        let content = columns["text"].as_str().ok_or(INVALID)?.to_owned();
        rows.push(literal_row(index, "TSV row", &content, columns)?);
    }
    Ok(rows)
}
fn resolve_row(
    row: &mut Value,
    plan: &Mapping,
    schema: &Value,
    by_id: &BTreeMap<&str, &Value>,
) -> Result<(), Rule> {
    let (metadata, errors) = plan.map(row, schema);
    if plan.input != Input::SelectedFiles && !errors.is_empty() {
        return Err(INVALID);
    }
    let slots: Vec<_> = fields(schema, "slots")
        .iter()
        .filter(|slot| slot["kind"] == row["media_kind"])
        .collect();
    if row["slot_id"].is_null() && slots.len() == 1 {
        row["slot_id"] = slots[0]["id"].clone();
    }
    if let Some(resolution) = by_id.get(row["id"].as_str().ok_or(INVALID)?) {
        for key in ["disposition", "slot_id", "group_id", "title"] {
            if let Some(value) = resolution.get(key) {
                row[key] = value.clone();
            }
        }
    }
    let row_map = row.as_object_mut().ok_or(INVALID)?;
    row_map.remove("resolution_error");
    if row_map["disposition"] == "include"
        && (!matches!(row_map["status"].as_str(), Some("valid" | "duplicate"))
            || !errors.is_empty()
            || !slots
                .iter()
                .any(|slot| Some(&slot["id"]) == row_map.get("slot_id")))
    {
        row_map.insert("disposition".into(), json!("unresolved"));
        row_map.insert("resolution_error".into(), json!("MEDIA_MAPPING_REQUIRED"));
    }
    row_map.insert("metadata".into(), Value::Object(metadata));
    row_map.insert("mapping_errors".into(), json!(errors));
    Ok(())
}

fn tsv_columns(header: &[&str], line: &str) -> Result<Map<String, Value>, Rule> {
    let values: Vec<_> = cells(line).collect();
    if values.len() > header.len() {
        return Err(INVALID);
    }
    let columns: Map<_, _> = header
        .iter()
        .enumerate()
        .map(|(i, key)| {
            (
                (*key).into(),
                json!(values.get(i).copied().unwrap_or_default()),
            )
        })
        .collect();
    if columns
        .values()
        .any(|v| v.as_str().is_some_and(|s| s.len() > 65_536))
    {
        return Err(INVALID);
    }
    for key in ["title", "slot", "group"] {
        if let Some(value) = columns.get(key).filter(|v| v.as_str() != Some("")) {
            text(value, if key == "title" { 2000 } else { 256 })?;
        }
    }
    Ok(columns)
}

fn validate_resolution_text(resolution: &Value) -> Result<(), Rule> {
    for key in ["slot_id", "group_id", "title"] {
        if let Some(value) = resolution.get(key) {
            text(value, if key == "title" { 2000 } else { 256 })?;
        }
    }
    Ok(())
}
