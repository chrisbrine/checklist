use super::{HISTORICAL, is_digest, project_history, relative_file, sha256, string};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod records;
use records::{Records, read_records};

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
        let raw = read_document(&stage, schema)?;
        let Records {
            entries,
            mut diagnostics,
            mut blockers,
            ..
        } = read_records(&raw, schema == "checklist-project/1")?;
        if raw["exported_at"].is_null() && raw["meta"]["exported_at"].is_null() {
            diagnostics.push(json!({"code":"source_time_unavailable","location":"/"}));
        }
        if raw.get("events").is_none() {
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
        let files = staged_files(stage.files, paths, stage.document.len(), &mut diagnostics)?;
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

fn read_document(stage: &Stage, schema: &str) -> Result<Value, &'static str> {
    if !matches!(
        schema,
        "checklist-project/1" | "synthetic-board/1" | "synthetic-client/1" | "synthetic-media/5"
    ) {
        return Err("IMPORT_FORMAT_UNSUPPORTED");
    }
    if stage.document.len() > MAX_DOCUMENT || stage.files.len() > MAX_FILES {
        return Err("IMPORT_SHAPE_INVALID");
    }
    let raw: Value =
        crate::json_input::decode(&stage.document).map_err(|_| "IMPORT_SHAPE_INVALID")?;
    let canonical = schema == "checklist-project/1";
    if !raw.is_object() || !schema_matches(&raw, schema, canonical) {
        return Err("IMPORT_SHAPE_INVALID");
    }
    Ok(raw)
}

fn schema_matches(raw: &Value, schema: &str, canonical: bool) -> bool {
    if canonical {
        raw["format"] == "checklist-project"
            && raw["schema_version"] == 1
            && raw["project"].is_object()
    } else {
        raw["format"] == schema && (schema == "synthetic-media/5" || raw["items"].is_array())
    }
}

fn staged_files(
    staged_files: Vec<StagedFile>,
    paths: BTreeSet<String>,
    mut total_bytes: usize,
    diagnostics: &mut Vec<Value>,
) -> Result<Vec<File>, &'static str> {
    let mut verified = BTreeMap::new();
    for file in staged_files {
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
    Ok(paths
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
        .collect())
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
            inspect_path(key, child, &child_location, paths, diagnostics)?;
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

fn inspect_path(
    key: &str,
    value: &Value,
    location: &str,
    paths: &mut BTreeSet<String>,
    diagnostics: &mut Vec<Value>,
) -> Result<(), &'static str> {
    let Some(path) = string(value, 4_000).filter(|_| {
        matches!(
            key,
            "path" | "original" | "evidence" | "preview_path" | "icon_path"
        )
    }) else {
        return Ok(());
    };
    if !relative_file(path) {
        diagnostics.push(json!({"code":"missing_file","location":location}));
        return Ok(());
    }
    paths.insert(path.into());
    if paths.len() > MAX_FILES {
        return Err("IMPORT_SHAPE_INVALID");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
