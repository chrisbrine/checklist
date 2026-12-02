use super::{HISTORICAL, is_digest, project_history, relative_file, sha256, string};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_DOCUMENT: usize = 16 * 1024 * 1024;
const MAX_FILES: usize = 1_000;
const MAX_RECORDS: usize = 30_000;

#[derive(Debug)]
pub struct Stage {
    pub document: Vec<u8>,
    /// Exact verified file metadata supplied by the stage reader, never from a
    /// command argument or inferred from a path in the source document.
    pub files: Vec<StagedFile>,
}

#[derive(Debug)]
pub struct StagedFile {
    pub path: String,
    pub sha256: String,
    pub size: usize,
}

#[derive(Debug)]
pub struct Entry {
    pub family: String,
    pub id: String,
    pub payload: Value,
}

#[derive(Debug)]
pub struct File {
    pub path: String,
    pub sha256: Option<String>,
    pub size: Option<usize>,
}

impl File {
    pub fn review(&self) -> Value {
        json!({
            "path":self.path, "sha256":self.sha256.as_deref().unwrap_or(""),
            "size":self.size,
            "availability":if self.sha256.is_some() {"available"} else {"unavailable_or_pruned"}
        })
    }
}

#[derive(Debug)]
pub struct Bundle {
    pub schema: String,
    pub source_hash: String,
    pub document: Value,
    pub entries: Vec<Entry>,
    pub files: Vec<File>,
    pub diagnostics: Vec<Value>,
    pub blockers: Vec<String>,
}

impl Bundle {
    pub fn read(stage: Stage, schema: &str) -> Result<Self, &'static str> {
        if !matches!(
            schema,
            "checklist-project/1"
                | "synthetic-board/1"
                | "synthetic-client/1"
                | "synthetic-media/5"
        ) {
            return Err("IMPORT_FORMAT_UNSUPPORTED");
        }
        if stage.document.len() > MAX_DOCUMENT || stage.files.len() > MAX_FILES {
            return Err("IMPORT_SHAPE_INVALID");
        }
        let raw: Value =
            serde_json::from_slice(&stage.document).map_err(|_| "IMPORT_SHAPE_INVALID")?;
        let fields = raw.as_object().ok_or("IMPORT_SHAPE_INVALID")?;
        let canonical = schema == "checklist-project/1";
        if canonical {
            if raw["format"] != "checklist-project"
                || raw["schema_version"] != 1
                || !raw["project"].is_object()
            {
                return Err("IMPORT_SHAPE_INVALID");
            }
        } else if raw["format"] != schema
            || schema != "synthetic-media/5" && !raw["items"].is_array()
        {
            return Err("IMPORT_SHAPE_INVALID");
        }

        let mut diagnostics = Vec::new();
        let mut entries = Vec::new();
        let mut blockers = Vec::new();
        let mut seen = BTreeSet::new();
        let mut add = |family: &str, value: &Value, location: String| -> Result<(), &'static str> {
            if entries.len() == MAX_RECORDS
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
            if !canonical && family == "task" && explicit.is_none() {
                return Err("IMPORT_SHAPE_INVALID");
            }
            let id = explicit.unwrap_or_else(|| {
                diagnostics
                    .push(json!({"code":"source_identity_is_json_location","location":location}));
                location
            });
            if !seen.insert((family.to_owned(), id.clone())) {
                blockers.push(format!("duplicate_source_identity:{family}:{id}"));
            }
            entries.push(Entry {
                family: family.into(),
                id,
                payload: super::portable::record_history(family, value.clone()),
            });
            Ok(())
        };
        if canonical {
            add("project", &raw["project"], "/project".into())?;
            // Unknown object-valued arrays still have a row-level history and
            // never join the operational mapping.
            for (family, value) in fields {
                if let Some(rows) = value.as_array() {
                    if rows.iter().all(Value::is_object) && family != "file_manifest" {
                        for (ordinal, row) in rows.iter().enumerate() {
                            add(family, row, format!("/{family}/{ordinal}"))?;
                        }
                    } else if matches!(
                        family.as_str(),
                        "task"
                            | "events"
                            | "group"
                            | "status"
                            | "tag"
                            | "attachment"
                            | "relation"
                            | "task_alias"
                            | "import_record"
                            | "import_receipt"
                    ) {
                        return Err("IMPORT_SHAPE_INVALID");
                    }
                }
            }
            for family in [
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
            ] {
                if fields.get(family).is_some_and(|value| !value.is_array()) {
                    return Err("IMPORT_SHAPE_INVALID");
                }
            }
        } else {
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
                for (ordinal, row) in array(&raw, family)?.iter().enumerate() {
                    let mapped = if family == "items" { "task" } else { family };
                    add(mapped, row, format!("/{family}/{ordinal}"))?;
                }
            }
            for (ordinal, item) in array(&raw, "verdict_exports")?.iter().enumerate() {
                for (index, row) in verdicts(item)?.iter().enumerate() {
                    add(
                        "verdict_exports",
                        row,
                        format!("/verdict_exports/{ordinal}/{index}"),
                    )?;
                }
            }
        }
        if raw["exported_at"].is_null() && raw["meta"]["exported_at"].is_null() {
            diagnostics.push(json!({"code":"source_time_unavailable","location":"/"}));
        }
        if !fields.contains_key("events") {
            diagnostics.push(json!({"code":"event_history_unavailable","location":"/events"}));
        }
        inspect_entries(&entries, &mut blockers, &mut diagnostics);
        let mut paths = BTreeSet::new();
        let tasks = entries
            .iter()
            .filter(|entry| entry.family == "task")
            .map(|entry| entry.id.as_str())
            .collect();
        inspect(&raw, "", 0, &tasks, &mut paths, &mut diagnostics)?;
        let mut verified = BTreeMap::new();
        let mut total_bytes = stage.document.len();
        for file in stage.files {
            if !paths.contains(&file.path)
                || !relative_file(&file.path)
                || !is_digest(&file.sha256)
                || file.size > MAX_DOCUMENT
                || verified.contains_key(&file.path)
            {
                return Err("IMPORT_SHAPE_INVALID");
            }
            total_bytes += file.size;
            if total_bytes > 64 * 1024 * 1024 {
                return Err("IMPORT_SHAPE_INVALID");
            }
            verified.insert(file.path, (file.sha256, file.size));
        }
        let files: Vec<_> = paths
            .into_iter()
            .map(|path| {
                let (sha256, size) = match verified.remove(&path) {
                    Some((digest, size)) => (Some(digest), Some(size)),
                    None => {
                        diagnostics.push(json!({"code":"missing_file","location":path}));
                        (None, None)
                    }
                };
                File { path, sha256, size }
            })
            .collect();
        let identity: Vec<_> = files
            .iter()
            .map(|file| (&file.path, file.sha256.as_deref().unwrap_or("unavailable")))
            .collect();
        let source_hash = sha256(
            &serde_json::to_vec(&(sha256(&stage.document), identity))
                .map_err(|_| "IMPORT_SHAPE_INVALID")?,
        );
        Ok(Self {
            schema: schema.into(),
            source_hash,
            document: project_history(raw),
            entries,
            files,
            diagnostics,
            blockers,
        })
    }

    pub fn preview(
        &self,
        namespace: &str,
        revision: i64,
        digest: &str,
        blockers: &[String],
    ) -> Value {
        let mut counts = BTreeMap::new();
        for entry in &self.entries {
            *counts.entry(entry.family.as_str()).or_insert(0usize) += 1;
        }
        let tasks = || self.entries.iter().filter(|entry| entry.family == "task");
        let statuses: BTreeSet<_> = tasks()
            .map(|entry| status_signature(&entry.payload))
            .collect();
        let aliases: Vec<_> = tasks().map(|entry| json!({
            "source_id":entry.id, "alias":entry.payload["key"].as_str().unwrap_or(&entry.id),
            "aliases":strings(&entry.payload["aliases"]).collect::<Vec<_>>()
        })).collect();
        let tags: Vec<_> = tasks().map(|entry| json!({
            "source_id":entry.id, "tags":entry.payload.get("tags").or_else(|| entry.payload.get("tag_ids")),
        })).collect();
        let records: Vec<_> = self
            .entries
            .iter()
            .map(|entry| {
                json!({
                    "family":entry.family,"source_id":entry.id,"payload":entry.payload
                })
            })
            .collect();
        json!({
            "format":"checklist-intermediate/1", "source_schema":self.schema, "source_namespace":namespace,
            "source_sha256":self.source_hash, "source_time":self.document.get("exported_at").unwrap_or(&self.document["meta"]["exported_at"]),
            "destination_revision":revision, "preview_digest":digest, "counts":counts,
            "status_proposals":statuses,"alias_proposals":aliases, "tag_proposals":tags,
            "diagnostics":self.diagnostics, "blockers":blockers, "files":self.files.iter().map(File::review).collect::<Vec<_>>(),
            "authority":HISTORICAL, "canonical_bundle":{"format":"checklist-intermediate","version":1,
            "records":records,"source_envelope":self.document}
        })
    }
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

pub fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| string(item, 4_000))
}

pub fn status_signature(payload: &Value) -> String {
    let state = string(&payload["state"], 100).unwrap_or("queued");
    let subtype = string(&payload["parked_subtype"], 100)
        .or_else(|| string(&payload["area"], 100))
        .unwrap_or("");
    format!("{state}:{subtype}")
}

fn inspect_entries(entries: &[Entry], blockers: &mut Vec<String>, diagnostics: &mut Vec<Value>) {
    let mut aliases = BTreeMap::new();
    let tasks = entries.iter().filter(|entry| entry.family == "task");
    let ids: BTreeSet<_> = tasks.clone().map(|entry| entry.id.as_str()).collect();
    for entry in tasks {
        let key = string(&entry.payload["key"], 4_000).unwrap_or(&entry.id);
        for alias in std::iter::once(key).chain(strings(&entry.payload["aliases"])) {
            if aliases
                .insert(alias.to_lowercase(), &entry.id)
                .is_some_and(|existing| existing != &entry.id)
            {
                diagnostics.push(json!({"code":"duplicate_alias","location":alias}));
                blockers.push(format!("duplicate_alias:{alias}"));
            }
        }
        let raw = &entry.payload;
        let state = raw["state"].as_str().unwrap_or("");
        let mut note = String::new();
        if let Some(body) = raw["note"].as_str() {
            if body.len() > 4_000 {
                diagnostics.push(json!({"code":"long_note_preserved","location":entry.id}));
            }
            note = body.to_lowercase();
        }
        for (condition, code) in [
            (
                matches!(state, "active" | "doing" | "running" | "review")
                    || !raw["active_attempt_id"].is_null(),
                "historical_work_requires_reconciliation",
            ),
            (state == "you", "unverified_owner_intent"),
        ] {
            if condition {
                diagnostics.push(json!({"code":code,"location":entry.id}));
            }
        }
        for hint in [
            "ready for integration:",
            "paused",
            "hold",
            "split into",
            "waits for",
            "round ",
            "p1/p2",
        ] {
            if note.contains(hint) {
                diagnostics.push(
                    json!({"code":format!("unverified_note_hint:{hint}"),"location":entry.id}),
                );
            }
        }
        for target in strings(&raw["depends_on"]).filter(|target| !ids.contains(target)) {
            diagnostics.push(json!({"code":"unresolved_relation","location":target}));
        }
    }
}

fn inspect(
    value: &Value,
    location: &str,
    depth: usize,
    tasks: &BTreeSet<&str>,
    paths: &mut BTreeSet<String>,
    diagnostics: &mut Vec<Value>,
) -> Result<(), &'static str> {
    if depth > 64
        || diagnostics.len() > MAX_RECORDS
        || value.as_str().is_some_and(|text| text.contains('\0'))
    {
        return Err("IMPORT_SHAPE_INVALID");
    }
    if let Some(object) = value.as_object() {
        for (key, child) in object {
            if key.contains('\0') {
                return Err("IMPORT_SHAPE_INVALID");
            }
            let child_location = format!("{location}/{key}");
            if let Some(path) = string(child, 4_000).filter(|_| {
                matches!(
                    key.as_str(),
                    "path" | "original" | "evidence" | "preview_path" | "icon_path"
                )
            }) {
                if relative_file(path) {
                    paths.insert(path.into());
                    if paths.len() > MAX_FILES {
                        return Err("IMPORT_SHAPE_INVALID");
                    }
                } else {
                    diagnostics.push(json!({"code":"missing_file","location":child_location}));
                }
            }
            if matches!(
                key.as_str(),
                "task" | "task_ref" | "target_task_id" | "source_task_id"
            ) && child.as_str().is_some_and(|id| !tasks.contains(id))
            {
                diagnostics.push(json!({"code":"unresolved_relation","location":child_location}));
            }
            if key == "algorithm"
                && child
                    .as_str()
                    .is_some_and(|algorithm| algorithm != "sha256")
            {
                diagnostics.push(json!({"code":"unknown_signature_algorithm","location":location}));
            }
            if matches!(key.as_str(), "signature" | "content_signature") && child.is_null() {
                diagnostics.push(json!({"code":"signature_unavailable","location":location}));
            }
            inspect(child, &child_location, depth + 1, tasks, paths, diagnostics)?;
        }
    } else if let Some(array) = value.as_array() {
        for (ordinal, child) in array.iter().enumerate() {
            inspect(
                child,
                &format!("{location}/{ordinal}"),
                depth + 1,
                tasks,
                paths,
                diagnostics,
            )?;
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(doc: Value, files: Vec<StagedFile>) -> Stage {
        Stage {
            document: serde_json::to_vec(&doc).unwrap(),
            files,
        }
    }

    #[test]
    fn selected_source_layout_and_file_proof_affect_review() {
        let doc = json!({
            "format":"synthetic-board/1",
            "items":[{"id":"task-1","key":"S-1","aliases":["Legacy"],"original":"files/original.txt"},
                     {"id":"task-2","key":"s-1","state":"review","depends_on":["absent"]}],
            "verdict_exports":[{"format":"keyed-verdicts","version":1,"payload":{"task-1":{"review":"pass"}}}],
        });
        let missing = Bundle::read(stage(doc.clone(), Vec::new()), "synthetic-board/1").unwrap();
        assert!(
            missing
                .blockers
                .iter()
                .any(|reason| reason == "duplicate_alias:s-1")
        );
        assert!(
            missing
                .diagnostics
                .iter()
                .any(|entry| entry["code"] == "unresolved_relation")
        );
        assert_eq!(
            missing
                .entries
                .iter()
                .filter(|row| row.family == "verdict_exports")
                .count(),
            1
        );
        assert_eq!(
            missing.files[0].review()["availability"],
            "unavailable_or_pruned"
        );
        let verified = Bundle::read(
            stage(
                doc,
                vec![StagedFile {
                    path: "files/original.txt".into(),
                    sha256: sha256(b"fixture"),
                    size: 7,
                }],
            ),
            "synthetic-board/1",
        )
        .unwrap();
        assert_ne!(verified.source_hash, missing.source_hash);
        assert_eq!(verified.files[0].review()["availability"], "available");
    }

    #[test]
    fn unsafe_paths_and_unexpected_stage_entries_cannot_select_bytes() {
        let doc =
            json!({"format":"synthetic-client/1","items":[{"id":"source","path":"../unsafe"}]});
        let bundle = Bundle::read(stage(doc.clone(), Vec::new()), "synthetic-client/1").unwrap();
        assert!(bundle.files.is_empty());
        assert!(bundle.document["items"][0].get("path").is_none());
        let result = Bundle::read(
            stage(
                doc,
                vec![StagedFile {
                    path: "../unsafe".into(),
                    sha256: sha256(b"fixture"),
                    size: 7,
                }],
            ),
            "synthetic-client/1",
        );
        assert_eq!(result.unwrap_err(), "IMPORT_SHAPE_INVALID");
        let nul = stage(
            json!({"format":"synthetic-client/1","items":[{"id":"source","detail":"a\0b"}]}),
            Vec::new(),
        );
        assert_eq!(
            Bundle::read(nul, "synthetic-client/1").unwrap_err(),
            "IMPORT_SHAPE_INVALID"
        );
    }
}
