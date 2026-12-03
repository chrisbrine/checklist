use super::{Entry, MAX_RECORDS, string};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const CANONICAL_ARRAYS: &[&str] = &[
    "task",
    "events",
    "group",
    "status",
    "tag",
    "attachment",
    "relation",
    "task_alias",
    "import_record",
    "import_receipt",
];

#[derive(Default)]
pub(super) struct Records {
    canonical: bool,
    pub(super) entries: Vec<Entry>,
    pub(super) diagnostics: Vec<Value>,
    pub(super) blockers: Vec<String>,
    seen: BTreeSet<(String, String)>,
}

pub(super) fn read_records(raw: &Value, canonical: bool) -> Result<Records, &'static str> {
    let mut records = Records {
        canonical,
        ..Records::default()
    };
    if canonical {
        canonical_records(raw, &mut records)?;
    } else {
        synthetic_records(raw, &mut records)?;
    }
    Ok(records)
}

impl Records {
    fn add(&mut self, family: &str, value: &Value, location: String) -> Result<(), &'static str> {
        if self.entries.len() == MAX_RECORDS
            || !value.is_object()
            || serde_json::to_vec(value)
                .map_err(|_| "IMPORT_SHAPE_INVALID")?
                .len()
                > 2_000_000
        {
            return Err("IMPORT_SHAPE_INVALID");
        }
        let explicit = string(&value["id"], 512).map(str::to_owned).or_else(|| {
            (family == "events")
                .then(|| value["event_seq"].as_i64())
                .flatten()
                .map(|n| n.to_string())
        });
        if !self.canonical && family == "task" && explicit.is_none() {
            return Err("IMPORT_SHAPE_INVALID");
        }
        let id = explicit.unwrap_or_else(|| {
            self.diagnostics
                .push(json!({"code":"source_identity_is_json_location","location":location}));
            location
        });
        if !self.seen.insert((family.to_owned(), id.clone())) {
            self.blockers
                .push(format!("duplicate_source_identity:{family}:{id}"));
        }
        self.entries.push(Entry {
            family: family.into(),
            id,
            payload: super::super::portable::record_history(family, value.clone()),
        });
        Ok(())
    }
}

fn canonical_records(raw: &Value, records: &mut Records) -> Result<(), &'static str> {
    let fields = raw.as_object().ok_or("IMPORT_SHAPE_INVALID")?;
    records.add("project", &raw["project"], "/project".into())?;
    for (family, value) in fields {
        add_canonical_rows(records, family, value)?;
    }
    for family in CANONICAL_ARRAYS {
        if fields.get(*family).is_some_and(|value| !value.is_array()) {
            return Err("IMPORT_SHAPE_INVALID");
        }
    }
    Ok(())
}

fn add_canonical_rows(
    records: &mut Records,
    family: &str,
    value: &Value,
) -> Result<(), &'static str> {
    // Unknown object-valued arrays still have row-level history.
    let Some(rows) = value.as_array() else {
        return Ok(());
    };
    if rows.iter().all(Value::is_object) && family != "file_manifest" {
        for (ordinal, row) in rows.iter().enumerate() {
            records.add(family, row, format!("/{family}/{ordinal}"))?;
        }
    } else if CANONICAL_ARRAYS.contains(&family) {
        return Err("IMPORT_SHAPE_INVALID");
    }
    Ok(())
}

fn synthetic_records(raw: &Value, records: &mut Records) -> Result<(), &'static str> {
    for family in [
        "items",
        "events",
        "work_packages",
        "verdicts",
        "completion_evidence",
        "completion_overrides",
        "takes",
        "sound_reviews",
        "story_reviews",
    ] {
        for (ordinal, row) in array(raw, family)?.iter().enumerate() {
            let mapped = if family == "items" { "task" } else { family };
            records.add(mapped, row, format!("/{family}/{ordinal}"))?;
        }
    }
    for (ordinal, item) in array(raw, "verdict_exports")?.iter().enumerate() {
        for (index, row) in verdicts(item)?.iter().enumerate() {
            records.add(
                "verdict_exports",
                row,
                format!("/verdict_exports/{ordinal}/{index}"),
            )?;
        }
    }
    Ok(())
}

fn array<'a>(doc: &'a Value, key: &str) -> Result<&'a [Value], &'static str> {
    match doc.get(key) {
        None => Ok(&[]),
        Some(value) => value
            .as_array()
            .filter(|rows| rows.len() <= 20_000)
            .map(Vec::as_slice)
            .ok_or("IMPORT_SHAPE_INVALID"),
    }
}

fn verdicts(export: &Value) -> Result<Vec<Value>, &'static str> {
    let invalid = "IMPORT_SHAPE_INVALID";
    if export["version"] != 1 {
        return Err(invalid);
    }
    let payload = &export["payload"];
    let fields =
        |row: &Value, first: &str, second: &str| row[first].is_string() && row[second].is_string();
    match export["format"].as_str().ok_or(invalid)? {
        "single-verdict" if fields(payload, "task", "verdict") => Ok(vec![payload.clone()]),
        "single-verdict" => Err(invalid),
        "verdict-list" => payload
            .as_array()
            .filter(|rows| {
                rows.iter()
                    .all(|row| fields(row, "task", "result") || fields(row, "task", "verdict"))
            })
            .cloned()
            .ok_or(invalid),
        "keyed-verdicts" => payload
            .as_object()
            .ok_or(invalid)?
            .iter()
            .map(|(task, row)| {
                row["review"]
                    .is_string()
                    .then(|| json!({"task":task,"raw":row}))
                    .ok_or(invalid)
            })
            .collect(),
        "round-envelope" => payload["rounds"]
            .as_array()
            .filter(|rows| {
                rows.iter().all(|row| {
                    row["round"].is_number()
                        && row["verdicts"]
                            .as_array()
                            .is_some_and(|items| items.iter().all(Value::is_object))
                })
            })
            .cloned()
            .ok_or(invalid),
        "direction-verdicts"
            if payload["take"].is_string()
                && payload["round"].is_number()
                && payload["directions"]
                    .as_object()
                    .is_some_and(|rows| rows.values().all(Value::is_object)) =>
        {
            Ok(vec![payload.clone()])
        }
        "direction-verdicts" => Err(invalid),
        _ => Err("IMPORT_FORMAT_UNSUPPORTED"),
    }
}
