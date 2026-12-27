//! File, check, measure, and playtest extraction helpers for `SubmissionDetail` (CL-921).

use crate::format::{
    MAX_CHECKS, MAX_FILES, MAX_MEASURES, clean_digest, clean_file_role, clean_id, clean_revision,
    opt_non_empty,
};
use checklist_domain::protocol::dto::{Check, FilePointer, Measure, Playtest};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(sqlx::FromRow)]
pub(crate) struct SubmissionFileRow {
    pub id: String,
    pub name: String,
    pub unlinked: bool,
    pub availability: String,
    pub att_sha256: Option<String>,
    pub object_version: Option<i64>,
    pub object_sha256: Option<String>,
}

pub(crate) fn collect_file_ids(evidence: &Value) -> Vec<String> {
    let mut ids = BTreeSet::new();
    for entry in evidence["artifact_refs"].as_array().into_iter().flatten() {
        insert_ref_id(&mut ids, entry);
    }
    if let Some(bundle) = evidence["playtest_bundle"].as_object() {
        for (entry, _) in collect_playtest_entries(bundle) {
            insert_ref_id(&mut ids, entry);
        }
    }
    if let Some(cap) = evidence["source_capture"]["archive_attachment_id"].as_str()
        && !cap.is_empty()
    {
        ids.insert(cap.to_owned());
    }
    ids.into_iter().take(MAX_FILES * 2).collect()
}

fn insert_ref_id(ids: &mut BTreeSet<String>, entry: &Value) {
    if let Some(id) = ref_id(entry) {
        ids.insert(id.to_owned());
    }
}

fn ref_id(entry: &Value) -> Option<&str> {
    entry["attachment_id"]
        .as_str()
        .or_else(|| entry["artifact_id"].as_str())
        .filter(|id| !id.is_empty())
}

fn collect_playtest_entries(bundle: &Map<String, Value>) -> Vec<(&Value, Option<&'static str>)> {
    let mut out = Vec::new();
    for (key, role) in [
        ("build", Some("build")),
        ("log", Some("log")),
        ("scenario", None),
    ] {
        if let Some(entry) = bundle.get(key).filter(|v| v.is_object()) {
            out.push((entry, role));
        }
    }
    for (key, role) in [("state_files", "state"), ("screenshots", "screenshot")] {
        let items = bundle
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        out.extend(items.map(|entry| (entry, Some(role))));
    }
    out
}

pub(crate) fn build_submission_files(
    evidence: &Value,
    snapshots: &Value,
    by_id: &BTreeMap<String, SubmissionFileRow>,
    notes: &mut Vec<String>,
) -> Vec<FilePointer> {
    let snap_map = index_snapshots(snapshots);
    let playtest_roles = playtest_role_map(evidence);
    let refs = evidence["artifact_refs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if refs.len() > MAX_FILES {
        notes.push(format!("{} files omitted", refs.len() - MAX_FILES));
    }
    refs.iter()
        .take(MAX_FILES)
        .map(|entry| {
            let role = clean_file_role(entry["role"].as_str())
                .or_else(|| ref_id(entry).and_then(|id| playtest_roles.get(id).cloned()));
            resolve_pointer(entry, role, &snap_map, by_id)
        })
        .collect()
}

pub(crate) fn build_playtest(
    evidence: &Value,
    snapshots: &Value,
    by_id: &BTreeMap<String, SubmissionFileRow>,
    notes: &mut Vec<String>,
) -> Option<Playtest> {
    let bundle = evidence["playtest_bundle"].as_object()?;
    let snap_map = index_snapshots(snapshots);
    let raw_files = collect_playtest_entries(bundle);
    if raw_files.len() > MAX_FILES {
        notes.push(format!(
            "{} playtest files omitted",
            raw_files.len() - MAX_FILES
        ));
    }
    let files = raw_files
        .into_iter()
        .take(MAX_FILES)
        .map(|(entry, role)| resolve_pointer(entry, role.map(str::to_owned), &snap_map, by_id))
        .collect();
    let scenario = bundle
        .get("scenario")
        .and_then(|s| {
            s.as_str()
                .or_else(|| s["name"].as_str())
                .or_else(|| ref_id(s).and_then(|id| by_id.get(id).map(|r| r.name.as_str())))
                .or_else(|| ref_id(s))
        })
        .and_then(|v| opt_non_empty(Some(v)));
    let build_obj = bundle.get("build").unwrap_or(&Value::Null);
    Some(Playtest {
        scenario,
        build: opt_non_empty(
            build_obj["build_id"]
                .as_str()
                .or_else(|| build_obj.as_str()),
        ),
        version: opt_non_empty(build_obj["version"].as_str()),
        platform: opt_non_empty(build_obj["platform"].as_str()),
        files,
    })
}

pub(crate) fn build_checks(evidence: &Value, notes: &mut Vec<String>) -> Vec<Check> {
    let raw = evidence["checks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if raw.len() > MAX_CHECKS {
        notes.push(format!("{} checks omitted", raw.len() - MAX_CHECKS));
    }
    raw.iter().take(MAX_CHECKS).filter_map(map_check).collect()
}

pub(crate) fn build_measures(evidence: &Value, notes: &mut Vec<String>) -> Vec<Measure> {
    let raw = evidence["measures"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if raw.len() > MAX_MEASURES {
        notes.push(format!("{} measures omitted", raw.len() - MAX_MEASURES));
    }
    raw.iter()
        .take(MAX_MEASURES)
        .filter_map(map_measure)
        .collect()
}

fn map_check(entry: &Value) -> Option<Check> {
    if let Some(name) = opt_non_empty(entry.as_str()) {
        return Some(Check {
            name,
            result: "recorded".to_owned(),
            detail: None,
        });
    }
    let name = opt_non_empty(
        entry["name"]
            .as_str()
            .or_else(|| entry["check"].as_str())
            .or_else(|| entry["id"].as_str()),
    )?;
    let result = opt_non_empty(
        entry["result"]
            .as_str()
            .or_else(|| entry["status"].as_str())
            .or_else(|| entry["outcome"].as_str()),
    )
    .unwrap_or_else(|| "recorded".to_owned());
    let detail = opt_non_empty(
        entry["detail"]
            .as_str()
            .or_else(|| entry["summary"].as_str())
            .or_else(|| entry["message"].as_str()),
    );
    Some(Check {
        name,
        result,
        detail,
    })
}

fn map_measure(entry: &Value) -> Option<Measure> {
    let name = opt_non_empty(entry["name"].as_str())?;
    Some(Measure {
        name,
        unit: opt_non_empty(entry["unit"].as_str()),
        before: scalar_text(&entry["before"]),
        after: scalar_text(&entry["after"]),
        limit: scalar_text(&entry["limit"]),
    })
}

fn scalar_text(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => opt_non_empty(Some(s)),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn index_snapshots(snapshots: &Value) -> BTreeMap<&str, &Value> {
    snapshots
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((ref_id(entry)?, entry)))
        .collect()
}

fn playtest_role_map(evidence: &Value) -> BTreeMap<String, String> {
    let Some(bundle) = evidence["playtest_bundle"].as_object() else {
        return BTreeMap::new();
    };
    collect_playtest_entries(bundle)
        .into_iter()
        .filter_map(|(entry, role)| Some((ref_id(entry)?.to_owned(), role?.to_owned())))
        .collect()
}

fn resolve_pointer(
    entry: &Value,
    role: Option<String>,
    snap_map: &BTreeMap<&str, &Value>,
    by_id: &BTreeMap<String, SubmissionFileRow>,
) -> FilePointer {
    let id = ref_id(entry);
    let fallback_sha = clean_digest(entry["sha256"].as_str());
    let snap = id.and_then(|key| snap_map.get(key).copied());
    let fallback_name = snap
        .and_then(|s| opt_non_empty(s["name"].as_str()))
        .or_else(|| opt_non_empty(entry["name"].as_str()))
        .or_else(|| id.map(str::to_owned))
        .unwrap_or_else(|| "Recorded file".to_owned());
    let Some(row) = id.and_then(|key| by_id.get(key)) else {
        return FilePointer {
            attachment_id: None,
            name: fallback_name,
            version: None,
            sha256: fallback_sha.or_else(|| snap.and_then(|s| clean_digest(s["sha256"].as_str()))),
            availability: "not_retained".to_owned(),
            role,
        };
    };
    if row.unlinked {
        return FilePointer {
            attachment_id: None,
            name: row.name.clone(),
            version: None,
            sha256: fallback_sha,
            availability: "unlinked".to_owned(),
            role,
        };
    }
    FilePointer {
        attachment_id: Some(row.id.clone()),
        name: row.name.clone(),
        version: clean_revision(row.object_version),
        sha256: clean_digest(row.object_sha256.as_deref())
            .or_else(|| clean_digest(row.att_sha256.as_deref()))
            .or(fallback_sha),
        availability: clean_id(Some(&row.availability), "available"),
        role,
    }
}
