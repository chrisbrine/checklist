//! Field-path checks for `work_submit.evidence_manifest`. Each refusal names
//! the input path and the expected form. These checks refuse only input that
//! the store also refuses.
use crate::validation::{Invalid, array_at, distinct, sha_at, text_at};
use serde_json::Value;

type Checked<T> = Result<T, Invalid>;

const BUNDLE: &str = "evidence_manifest.playtest_bundle";

pub fn object(args: &Value) -> Checked<Value> {
    args["evidence_manifest"]
        .as_object()
        .cloned()
        .map(Value::Object)
        .ok_or_else(|| Invalid::new("evidence_manifest", "object"))
}

/// The evidence kind after its field rules. A missing kind is `source` when
/// `source_capture` is present, otherwise `artifact`.
pub fn kind(evidence: &Value) -> Checked<&'static str> {
    let source = evidence.get("source_capture").is_some();
    match evidence["kind"].as_str() {
        Some("decision") => {
            let field = "evidence_manifest.artifact_refs";
            if !array_at(evidence, "artifact_refs", field, 1_000)?.is_empty() {
                return Err(Invalid::new(field, "empty array for kind decision"));
            }
            absent(evidence, &["source_capture"], "decision")?;
            text_at(
                &evidence["decision"]["text"],
                "evidence_manifest.decision.text",
                64_000,
            )?;
            Ok("decision")
        }
        Some("artifact") | None if !source => {
            absent(evidence, &["source_capture", "decision"], "artifact").map(|()| "artifact")
        }
        Some("source") | None => {
            absent(evidence, &["decision"], "source")?;
            let field = "evidence_manifest.source_capture.capture_id";
            text_at(&evidence["source_capture"]["capture_id"], field, 512).map(|_| "source")
        }
        Some("artifact") => absent(evidence, &["source_capture"], "artifact").map(|()| "artifact"),
        Some(_) => Err(Invalid::new(
            "evidence_manifest.kind",
            "one of artifact, source, decision",
        )),
    }
}

fn absent(evidence: &Value, keys: &[&str], kind: &str) -> Checked<()> {
    match keys.iter().find(|key| evidence.get(**key).is_some()) {
        Some(key) => Err(Invalid::new(
            format!("evidence_manifest.{key}"),
            format!("absent for kind {kind}"),
        )),
        None => Ok(()),
    }
}

/// Each `artifact_refs` entry is `{artifact_id, sha256}`.
pub fn artifact_refs(field: &str, rows: &[Value]) -> Checked<()> {
    for (index, row) in rows.iter().enumerate() {
        artifact_ref(&format!("{field}[{index}]"), row)?;
    }
    Ok(())
}

fn artifact_ref(field: &str, row: &Value) -> Checked<()> {
    if !row.is_object() {
        return Err(Invalid::new(field, "object with artifact_id and sha256"));
    }
    if row.get("artifact_id").is_none() && row.get("attachment_id").is_some() {
        return Err(Invalid::new(
            format!("{field}.artifact_id"),
            "non-empty string; artifact references name the attachment as artifact_id, not attachment_id",
        ));
    }
    text_at(&row["artifact_id"], &format!("{field}.artifact_id"), 512)?;
    sha_at(&row["sha256"], &format!("{field}.sha256"))?;
    Ok(())
}

pub fn measures<'a>(evidence: &'a Value, field: &str) -> Checked<&'a [Value]> {
    let rows = array_at(evidence, "measures", field, 100)?;
    for (index, row) in rows.iter().enumerate() {
        measure(&format!("{field}[{index}]"), row)?;
    }
    distinct(rows, "name").map_err(|_| Invalid::new(field, "entries with distinct name values"))?;
    Ok(rows)
}

fn measure(field: &str, row: &Value) -> Checked<()> {
    if row.as_object().is_none_or(|fields| fields.len() != 5) {
        return Err(Invalid::new(field, "object with name, unit, limit, before and after"));
    }
    for (key, limit) in [("name", 200), ("unit", 80)] {
        let path = format!("{field}.{key}");
        let value = text_at(&row[key], &path, limit)?;
        if row[key] != value || value.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
            return Err(Invalid::new(path, "single-line string"));
        }
    }
    match ["limit", "before", "after"]
        .into_iter()
        .find(|key| !bounded_number(&row[*key]))
    {
        Some(key) => Err(Invalid::new(
            format!("{field}.{key}"),
            "finite number whose integer value is exactly representable as a double",
        )),
        None => Ok(()),
    }
}

fn bounded_number(value: &Value) -> bool {
    value.as_f64().is_some_and(f64::is_finite)
        && value.as_u64().is_none_or(|v| (v as f64) as u128 == u128::from(v))
        && value.as_i64().is_none_or(|v| (v as f64) as i128 == i128::from(v))
}

/// The files of a playtest bundle: scenario, build, log, state files and screenshots.
pub fn playtest_files(bundle: &Value) -> Checked<Vec<Value>> {
    if bundle.get("id").is_some() {
        return Err(Invalid::new(
            format!("{BUNDLE}.id"),
            "absent; the service assigns it",
        ));
    }
    bundle_files(bundle)
}

pub fn bundle_files(bundle: &Value) -> Checked<Vec<Value>> {
    if !bundle.is_object() {
        return Err(Invalid::new(BUNDLE, "object"));
    }
    for key in ["build_id", "version", "platform"] {
        text_at(&bundle["build"][key], &format!("{BUNDLE}.build.{key}"), 512)?;
    }
    // The scenario is a file reference, as in contracts/playtest-bundle.schema.json.
    let mut files = Vec::new();
    for key in ["scenario", "build", "log"] {
        artifact_ref(&format!("{BUNDLE}.{key}"), &bundle[key])?;
        files.push(bundle[key].clone());
    }
    for key in ["state_files", "screenshots"] {
        let field = format!("{BUNDLE}.{key}");
        let rows = array_at(bundle, key, &field, 100)?;
        if rows.is_empty() {
            return Err(Invalid::new(field, "non-empty array"));
        }
        artifact_refs(&field, rows)?;
        files.extend(rows.iter().cloned());
    }
    if files.len() > 100 {
        return Err(Invalid::new(
            BUNDLE,
            "at most 100 files across scenario, build, log, state_files and screenshots",
        ));
    }
    distinct(&files, "artifact_id").map_err(|_| {
        Invalid::new(
            BUNDLE,
            "distinct artifact_id values across scenario, build, log, state_files and screenshots",
        )
    })?;
    Ok(files)
}

#[cfg(test)]
mod tests;
